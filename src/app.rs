use rodio::Source;
use crate::panel::{self, Panel};
use crate::db::{PlayerState, TrackDatabase};
use crate::i18n::{self, Lang};
use crate::library::LibraryController;
use crate::mpris::{MprisControls, MprisTrackInfo};
use crate::player::{Held, Output};
use crate::selector::{self, Devices, Fault};
use crate::state::{RepeatMode, WaveformResult, POLL_INTERVAL_MS, SAVE_INTERVAL_TICKS};
use crate::track_list::TrackListController;
use crate::utils::{format_duration_secs, meta_to_track_entry, tech_labels};
use crate::{waveform, AppWindow, DeviceState, I18n, LibraryState, NowPlaying, PlayState, TrackListState, TrackEntry};
use anyhow::Result;
use slint::{ComponentHandle, SharedString};
use souvlaki::{MediaPlayback, MediaPosition};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

/// Decode encoded cover art bytes into raw RGBA plus dimensions.
fn decode_cover_rgba(bytes: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    image::load_from_memory(bytes).ok().map(|img| {
        let rgba = img.to_rgba8();
        let (w, h) = rgba.dimensions();
        (rgba.into_raw(), w, h)
    })
}

/// Load (or compute and cache) a track's waveform peaks and cover art. This is
/// the blocking part, run on a worker thread; the result is rendered back on
/// the UI thread. Returns None if the track could not be decoded.
fn compute_waveform_result(db: &TrackDatabase, path: String) -> Option<WaveformResult> {
    let mut duration_secs = None;
    let track_peaks = match db.get_track_peaks(&path) {
        Ok(Some(p)) => p,
        Ok(None) => match crate::audio::compute_peaks(std::path::Path::new(&path)) {
            Ok((peaks, dur)) => {
                if let Err(e) = db.put_peaks(&path, &peaks) {
                    eprintln!("Failed to cache peaks for {path}: {e}");
                }
                // Correct the stored duration if the cheap scan could not
                // determine it from container metadata.
                if let Ok(Some(mut meta)) = db.get_track_meta(&path) {
                    if (meta.total_duration_secs - dur).abs() > 0.5 {
                        meta.total_duration_secs = dur;
                        let _ = db.put_meta(&meta);
                    }
                }
                duration_secs = Some(dur);
                peaks
            }
            Err(e) => {
                eprintln!("Failed to compute peaks for {path}: {e}");
                return None;
            }
        },
        Err(e) => {
            eprintln!("Failed to load peaks for {path}: {e}");
            return None;
        }
    };

    let cover_art_bytes = db.get_cover_art(&path).ok().flatten();
    let cover_art_rgba = cover_art_bytes.as_deref().and_then(decode_cover_rgba);

    Some(WaveformResult {
        peaks: track_peaks.peaks,
        peaks_max: track_peaks.peaks_max,
        cover_art_rgba,
        cover_art_bytes,
        duration_secs,
    })
}

pub struct App {
    pub weak: slint::Weak<AppWindow>,
    pub track_list: Rc<TrackListController>,
    pub sink: Output,
    pub output_rate: u32,
    pub db: Arc<TrackDatabase>,
    media_controls: RefCell<MprisControls>,
    // Rust-only internal state (no Slint-side equivalent)
    current_peaks: RefCell<Vec<f32>>,
    current_peaks_max: RefCell<Vec<f32>>,
    last_waveform_width: RefCell<u32>,
    last_poll_progress: RefCell<f32>,
    last_poll_time: RefCell<String>,
    last_poll_playing: RefCell<bool>,
    last_folder: RefCell<PathBuf>,
    pending_scroll: RefCell<i32>,
    main_timer: RefCell<Option<slint::Timer>>,
    repeat: Cell<RepeatMode>,
    library: Rc<LibraryController>,
    // Hay un escaneo cuyo final todavía no recargó la Biblioteca.
    scan_pending: Cell<bool>,
    // Evita abrir dos diálogos de raíz a la vez.
    picking_root: Cell<bool>,
    // Último veredicto puesto en pantalla y si decía "dispositivo tomado".
    last_panel: RefCell<(panel::View, Held, bool, bool)>,
    // Lo que muestra el selector: el clic se resuelve contra esta misma lista.
    shown_devices: RefCell<(selector::View, Devices)>,
    // La elección no se pudo guardar: se muestra hasta que se guarde o se
    // vuelva a abrir Configuración.
    choice_error: RefCell<Option<String>>,
}

impl App {
    pub fn build(
        window: &AppWindow,
        track_list: Rc<TrackListController>,
        sink: Output,
        db: Arc<TrackDatabase>,
        last_folder: PathBuf,
        output_rate: u32,
        library: Rc<LibraryController>,
    ) -> Result<Rc<Self>> {
        let media_controls = MprisControls::init(window.as_weak())?;
        let repeat = RepeatMode::from_u8(db.get_repeat_mode().unwrap_or(0));

        Ok(Rc::new(Self {
            weak: window.as_weak(),
            track_list,
            sink,
            output_rate,
            db,
            media_controls: RefCell::new(media_controls),
            current_peaks: RefCell::new(Vec::new()),
            current_peaks_max: RefCell::new(Vec::new()),
            last_waveform_width: RefCell::new(0),
            last_poll_progress: RefCell::new(-1.0),
            last_poll_time: RefCell::new(String::new()),
            last_poll_playing: RefCell::new(false),
            last_folder: RefCell::new(last_folder),
            pending_scroll: RefCell::new(-1),
            main_timer: RefCell::new(None),
            repeat: Cell::new(repeat),
            library,
            scan_pending: Cell::new(false),
            picking_root: Cell::new(false),
            last_panel: RefCell::default(),
            shown_devices: RefCell::default(),
            choice_error: RefCell::default(),
        }))
    }

    fn window(&self) -> AppWindow {
        self.weak.upgrade().expect("window already closed")
    }

    /// Read NowPlaying.path from the global.
    fn now_playing_path(&self) -> String {
        self.window().global::<NowPlaying>().get_path().to_string()
    }

    /// Read NowPlaying.duration-secs from the global.
    fn now_playing_duration(&self) -> f64 {
        self.window().global::<NowPlaying>().get_duration_secs() as f64
    }

    // ── App-level operations ──────────────────────────────────────────

    /// Save current player state to the database.
    pub fn save_state(&self) {
        let path = self.now_playing_path();
        let dur = self.now_playing_duration();
        let folder = self.last_folder.borrow().clone();
        let _ = self.db.put_player_state(&PlayerState {
            current_track: if path.is_empty() { None } else { Some(path) },
            seek_secs: self.sink.get_pos().as_secs_f64().min(dur),
            // Save the level rather than the sink volume, so a mute isn't
            // persisted as volume 0.
            volume: self.window().global::<PlayState>().get_volume(),
            last_folder: if folder.as_os_str().is_empty() {
                None
            } else {
                Some(folder)
            },
            shuffle: self.track_list.is_shuffle(),
            sort_column: self.track_list.sort_column(),
            sort_ascending: self.track_list.sort_ascending(),
        });
    }

    /// Load a track into the audio player and update NowPlaying globals.
    fn load_track(&self, entry: &TrackEntry) -> bool {
        // AURUM AISLAMIENTO v1.0.1: Slix original y DSD aislados.
        // Al cambiar de tema, DSD se apaga por completo.
        // FLAC/MP3 no heredan sample rate, FIR, ni estado del DSD anterior.
        // Motor nuevo: el tema queda armado hasta `play`; el anterior sigue.
        if let Some(engine) = self.sink.engine() {
            engine.load(std::path::Path::new(entry.path.as_str()));
            return self.show_track(entry);
        }
        self.sink.stop();
        self.sink.clear();
        let path_str = entry.path.as_str();
        // AURUM DSD streaming como VLC: no convierte todo antes, decodifica mientras suena.
        let lower = path_str.to_lowercase();
        if lower.ends_with(".dsf") || lower.ends_with(".dff") {
            match crate::dsd::DsdStream::open(std::path::Path::new(path_str), self.output_rate) {
                Ok(stream) => {
                    // AURUM: DSD ya sale a 48kHz desde dsd.rs, el mixer nunca ve 176.4kHz
                    if self.output_rate == 48000 || self.output_rate == 88200 {
                        self.sink.append(stream);
                    } else {
                        // BRUGV sube el DSD (48 o 88.2 kHz de CRIBA) a la tasa del DAC
                        self.sink.append(crate::brugv::BrugvSource::new(stream, self.output_rate));
                    }
                }
                Err(e) => {
                    eprintln!("Failed DSD stream {path_str}: {e}");
                    return false;
                }
            }
            // Saltar el Decoder normal, ir directo a actualizar NowPlaying abajo
            // Usamos un truco: marcamos que ya cargamos y seguimos después del match
            // Para no duplicar código, hacemos return temprano con el tail duplicado abajo
            // En realidad seguimos: ponemos un flag y salteamos el match con if/else
            // Simplificado: retornamos true después de actualizar NowPlaying en el bloque de abajo
            // -- este camino usa el mismo tail que el resto, ver abajo --
            // Para lograrlo, envolvemos el resto en un bloque: lo hacemos con goto simulado
            // Aquí simplemente seguimos al tail común usando una etiqueta manual:
            // (Rust no tiene goto, así que duplicamos el tail mínimo)
            self.current_peaks.borrow_mut().clear();
            self.current_peaks_max.borrow_mut().clear();
            *self.last_waveform_width.borrow_mut() = 0;
            let window = self.window();
            let np = window.global::<NowPlaying>();
            np.set_path(entry.path.clone());
            np.set_artist(entry.artist.clone());
            np.set_title(entry.title.clone());
            np.set_duration_secs(entry.duration_secs);
            np.set_total_time_text(SharedString::from(format_duration_secs(entry.duration_secs as f64)));
            let meta = self.db.get_track_meta(path_str).ok().flatten();
            let (format, _rate, channels) = tech_labels(path_str, meta.as_ref(), self.lang());
            // Badge DSD: tasa real de salida del dispositivo, no la guardada en la base
            let rate = if self.output_rate % 1000 == 0 {
                format!("{} kHz", self.output_rate / 1000)
            } else {
                format!("{:.1} kHz", self.output_rate as f64 / 1000.0)
            };
            np.set_format_text(SharedString::from(format));
            np.set_sample_rate_text(SharedString::from(rate));
            np.set_channels_text(SharedString::from(channels));
            np.set_year_text(self.year_text(path_str));
            // DSD termina acá; FLAC/MP3 siguen por el camino original.
            return true;
        }
        // Camino original slix: FLAC/MP3/M4A - DSD APAGADO, sin FIR, sin 176.4kHz
        match std::fs::File::open(path_str) {
            Ok(file) => match rodio::Decoder::try_from(file) {
                Ok(source) => {
                    // AURUM v1.0.2 FIX FLAC 96kHz despues de DSF: forzar todo PCM a 48kHz
                    // antes de entrar al sink. Si no, rodio deja el sink enganchado en 48kHz
                    // del DSF anterior y el FLAC 96kHz suena lerdo y grave.
                    let ch = source.channels();
                    let fin = source.sample_rate().get();
                    if fin == self.output_rate || ch.get() > 8
                        || crate::brugv::table_size(fin, self.output_rate) > 262144 {
                        let uniform = rodio::source::UniformSourceIterator::new(source, ch, std::num::NonZero::new(self.output_rate).unwrap());
                        self.sink.append(uniform);
                    } else {
                        self.sink.append(crate::brugv::BrugvSource::new(source, self.output_rate));
                    }
                }
                Err(e) => {
                    eprintln!("Failed to decode {path_str}: {e}");
                    return false;
                }
            },
            Err(e) => {
                eprintln!("Failed to open {path_str}: {e}");
                return false;
            }
        }

        self.show_track(entry)
    }

    /// Los datos del tema en pantalla.
    fn show_track(&self, entry: &TrackEntry) -> bool {
        let path_str = entry.path.as_str();
        self.current_peaks.borrow_mut().clear();
        self.current_peaks_max.borrow_mut().clear();
        *self.last_waveform_width.borrow_mut() = 0;

        let window = self.window();
        let np = window.global::<NowPlaying>();
        np.set_path(entry.path.clone());
        np.set_artist(entry.artist.clone());
        np.set_title(entry.title.clone());
        np.set_duration_secs(entry.duration_secs);
        np.set_total_time_text(SharedString::from(format_duration_secs(
            entry.duration_secs as f64,
        )));
        let meta = self.db.get_track_meta(path_str).ok().flatten();
        let (format, rate, channels) = tech_labels(path_str, meta.as_ref(), self.lang());
        np.set_format_text(SharedString::from(format));
        // DSD con motor nuevo: sin tasa hasta saber por dónde va.
        let rate = if self.sink.engine().is_some() && is_dsd(path_str) {
            String::new()
        } else {
            rate
        };
        np.set_sample_rate_text(SharedString::from(rate));
        np.set_channels_text(SharedString::from(channels));
        np.set_year_text(self.year_text(path_str));

        true
    }

    /// Año para el badge; vacío si no hay.
    fn year_text(&self, path: &str) -> SharedString {
        match self.db.get_year(path) {
            Ok(Some(year)) if year > 0 => year.to_string().into(),
            _ => SharedString::default(),
        }
    }

    /// Compute (or load) this track's waveform on a worker thread, then render
    /// it on the UI thread when ready. Uses `spawn_local` so the continuation
    /// can touch `Rc<App>` state directly instead of routing through a poll.
    /// Used for tracks whose peaks are not cached yet.
    fn spawn_waveform_compute(self: &Rc<Self>, path: String) {
        let app = self.clone();
        let db = self.db.clone();
        let (tx, rx) = async_channel::bounded::<Option<WaveformResult>>(1);
        let requested = path.clone();

        std::thread::spawn(move || {
            let _ = tx.send_blocking(compute_waveform_result(&db, path));
        });

        let _ = slint::spawn_local(async move {
            let result = rx.recv().await;
            // The user may have selected another track while we computed.
            if requested != app.now_playing_path() {
                return;
            }
            match result {
                Ok(Some(result)) => app.apply_waveform_result(result),
                // Decoding failed: stop showing the loading placeholder.
                _ => app
                    .window()
                    .global::<NowPlaying>()
                    .set_waveform_loading(false),
            }
        });
    }

    /// Display the waveform and cover art for the now-playing track. Cached
    /// peaks are applied synchronously here so selecting an already-analyzed
    /// track does not flash blank. Peaks that are not cached yet are computed
    /// on a worker thread and rendered when ready.
    fn load_waveform(self: &Rc<Self>, path: String) {
        let cached = self.db.get_track_peaks(&path).ok().flatten();
        let cover_bytes = self.db.get_cover_art(&path).ok().flatten();

        match cached {
            Some(track_peaks) => {
                let cover_art_rgba = cover_bytes.as_deref().and_then(decode_cover_rgba);
                self.apply_waveform_result(WaveformResult {
                    peaks: track_peaks.peaks,
                    peaks_max: track_peaks.peaks_max,
                    cover_art_rgba,
                    cover_art_bytes: cover_bytes,
                    duration_secs: None,
                });
            }
            None => {
                // Show the cover right away if present; the waveform appears
                // once peaks finish computing in the background.
                let window = self.window();
                let np = window.global::<NowPlaying>();
                np.set_waveform_image(slint::Image::default());
                np.set_waveform_loading(true);
                match cover_bytes.as_deref().and_then(decode_cover_rgba) {
                    Some((rgba, w, h)) => np.set_cover_art(waveform::image_from_rgba(&rgba, w, h)),
                    None => np.set_cover_art(slint::Image::default()),
                }
                self.spawn_waveform_compute(path);
            }
        }
    }

    /// Render a loaded/computed waveform result into the NowPlaying globals and
    /// refresh MPRIS metadata. Assumes `result.path` is the current track.
    fn apply_waveform_result(&self, result: WaveformResult) {
        let window = self.window();
        let np = window.global::<NowPlaying>();
        np.set_waveform_loading(false);

        // A freshly computed waveform carries the exact duration, which the
        // cheap metadata scan may have left at 0 for some formats.
        if let Some(dur) = result.duration_secs {
            np.set_duration_secs(dur as f32);
            np.set_total_time_text(SharedString::from(format_duration_secs(dur)));
        }

        let scale = window.window().scale_factor();

        let w = window.get_waveform_area_width();
        if w > 0.0 {
            np.set_waveform_image(waveform::render_waveform(
                &result.peaks,
                &result.peaks_max,
                w,
                waveform::WAVEFORM_HEIGHT,
                scale,
            ));
            *self.last_waveform_width.borrow_mut() = waveform::physical_width(w, scale);
        }

        match result.cover_art_rgba {
            Some((rgba, cw, ch)) => {
                np.set_cover_art(waveform::image_from_rgba(&rgba, cw, ch));
            }
            None => {
                np.set_cover_art(waveform::render_cover_art(
                    &result.peaks,
                    &result.peaks_max,
                    scale,
                ));
            }
        }

        *self.current_peaks.borrow_mut() = result.peaks;
        *self.current_peaks_max.borrow_mut() = result.peaks_max;

        // Update MPRIS metadata from NowPlaying globals
        let artist = np.get_artist().to_string();
        let title = np.get_title().to_string();
        let path = np.get_path().to_string();
        let duration_secs = np.get_duration_secs() as f64;
        let artist = i18n::artist(self.lang(), &artist);
        self.media_controls.borrow_mut().set_metadata(
            &MprisTrackInfo {
                artist: &artist,
                title: &title,
                duration_secs,
                path: &path,
            },
            result.cover_art_bytes.as_deref(),
        );
    }

    // ── State restoration ─────────────────────────────────────────────

    /// Restore previously saved state (tracks, shuffle, track position) on startup.
    pub fn restore_state(self: &Rc<Self>, saved_state: &PlayerState) {
        let last_folder = self.last_folder.borrow().clone();

        let metas = match self.db.list_all_track_metas() {
            Ok(t) => t,
            Err(e) => {
                eprintln!("Failed to load cached tracks: {e}");
                return;
            }
        };

        let mut saved_entry: Option<TrackEntry> = None;
        for m in &metas {
            if !last_folder.as_os_str().is_empty() && !m.path.starts_with(&last_folder) {
                continue;
            }
            let entry = meta_to_track_entry(m);
            if saved_entry.is_none() {
                if let Some(ref saved_path) = saved_state.current_track {
                    if entry.path.as_str() == saved_path.as_str() {
                        saved_entry = Some(entry.clone());
                    }
                }
            }
            self.track_list.push_track(entry);
        }

        // Restore sort before the rebuild: the reset below sorts the model, and
        // changing the sort state afterwards doesn't re-sort it.
        self.track_list.restore_sort(saved_state.sort_column, saved_state.sort_ascending);

        // Force a full model rebuild after the bulk load so column widths
        // are calculated correctly from the start.
        self.track_list.resync(true);

        if saved_state.shuffle {
            let current_path = saved_state.current_track.as_deref().unwrap_or("");
            self.track_list.restore_shuffle(current_path);
        }

        if let Some(ref entry) = saved_entry {
            if self.load_track(entry) {
                self.load_waveform(entry.path.to_string());
                if saved_state.seek_secs > 0.0 {
                    let _ = self
                        .sink
                        .try_seek(Duration::from_secs_f64(saved_state.seek_secs));
                }
                self.sink.pause();
            }
            let idx = self.track_list.find_index_by_path(entry.path.as_str());
            *self.pending_scroll.borrow_mut() = idx;
        }

        let last_folder = self.last_folder.borrow().clone();
        if !last_folder.as_os_str().is_empty() && last_folder.is_dir() {
            self.scan_folder(last_folder);
        }
    }

    // ── Load folder helpers ───────────────────────────────────────────

    /// Reset player state when switching to a different folder.
    fn clear_for_new_folder(&self) {
        self.sink.stop();
        self.sink.pause();

        self.current_peaks.borrow_mut().clear();
        self.current_peaks_max.borrow_mut().clear();

        self.track_list.clear();

        let window = self.window();
        let np = window.global::<NowPlaying>();
        np.set_path(SharedString::default());
        np.set_artist(SharedString::default());
        np.set_title(SharedString::default());
        np.set_duration_secs(0.0);
        np.set_total_time_text(SharedString::from("0:00"));
        np.set_format_text(SharedString::default());
        np.set_sample_rate_text(SharedString::default());
        np.set_channels_text(SharedString::default());
        np.set_year_text(SharedString::default());
        np.set_waveform_image(slint::Image::default());
        np.set_cover_art(slint::Image::default());
        np.set_progress(0.0);
        np.set_current_time_text(SharedString::from("0:00"));
    }

    /// Start a background scan of the given folder for new/changed tracks.
    fn scan_folder(self: &Rc<Self>, folder: PathBuf) {
        let existing = self.track_list.existing_paths();
        self.track_list.start_scan(folder, self.db.clone(), existing);
        self.scan_pending.set(true);
    }

    // ── Poll timer helpers ────────────────────────────────────────────

    /// Update playback progress bar and time display.
    fn poll_playback_progress(&self) {
        let dur = self.now_playing_duration();
        let pos = self.sink.get_pos();
        let progress = if dur > 0.0 {
            pos.as_secs_f64() / dur
        } else {
            0.0
        };
        let progress_f = progress.min(1.0) as f32;
        let time_txt = format_duration_secs(pos.as_secs_f64());
        let is_playing = !self.sink.is_paused() && !self.sink.empty();
        // Solo repintar si cambió algo visible: progreso >=0.001, segundo, o play/pause
        if (progress_f - *self.last_poll_progress.borrow()).abs() < 0.001
            && *self.last_poll_time.borrow() == time_txt
            && *self.last_poll_playing.borrow() == is_playing
        {
            return;
        }
        *self.last_poll_progress.borrow_mut() = progress_f;
        *self.last_poll_time.borrow_mut() = time_txt.clone();
        *self.last_poll_playing.borrow_mut() = is_playing;
        let window = self.window();
        let np = window.global::<NowPlaying>();
        np.set_progress(progress_f);
        np.set_current_time_text(SharedString::from(time_txt));
        window.global::<PlayState>().set_is_playing(is_playing);
    }

    /// Advance when the current track finishes naturally, honouring the
    /// repeat mode: Off stops after the last track, All wraps to the first,
    /// One replays the same track from the start.
    fn poll_auto_advance(self: &Rc<Self>) {
        let dur = self.now_playing_duration();
        if self.sink.is_paused() || !self.sink.empty() || dur <= 0.0 {
            return;
        }
        let path = self.now_playing_path();
        let mode = self.repeat.get();
        let idx = self.track_list.find_index_by_path(&path);
        let count = self.track_list.track_count() as i32;
        let target = if mode == RepeatMode::One {
            if idx >= 0 {
                self.track_list.get_track_at(idx as usize)
            } else {
                self.db.get_track_meta(&path).ok().flatten().map(|m| meta_to_track_entry(&m))
            }
        } else if idx >= 0 && idx < count - 1 {
            self.track_list.get_track_at((idx + 1) as usize)
        } else if mode == RepeatMode::All && count > 0 {
            self.track_list.get_track_at(0)
        } else {
            None
        };
        match target {
            Some(entry) => {
                self.play_track_entry(&entry, mode != RepeatMode::One);
                if self.sink.empty() {
                    self.window().global::<NowPlaying>().set_duration_secs(0.0);
                }
            }
            None => {
                self.window().global::<NowPlaying>().set_duration_secs(0.0);
                // Fin de la cola: stop de verdad, libera.
                if let Some(engine) = self.sink.engine() {
                    engine.stop();
                }
            }
        }
    }

    /// Execute deferred scroll-to-track once layout is ready after startup.
    /// Con el motor nuevo, la etiqueta de un tema DSD la dicta el camino que
    /// informa el motor. Va aparte de la memoria de `poll_verdict` porque
    /// `show_track` la vacía sin que el panel cambie.
    fn sync_dsd_rate(&self, panel: &Panel) {
        if self.sink.engine().is_none() || !is_dsd(&self.now_playing_path()) {
            return;
        }
        let window = self.window();
        let np = window.global::<NowPlaying>();
        let label = panel::rate_label(panel);
        if np.get_sample_rate_text().as_str() != label {
            np.set_sample_rate_text(label.into());
        }
    }

    /// Lleva el veredicto a la pantalla, en el idioma vigente.
    fn poll_verdict(&self) {
        let window = self.window();
        let lang = Lang::from_u8(window.global::<I18n>().get_lang() as u8);
        let panel = self.sink.panel();
        self.sync_dsd_rate(&panel);
        let now = (
            panel::view(&panel, lang),
            self.sink.held(),
            self.sink.holds_exclusive(),
            self.sink.volume_locked(),
        );
        if *self.last_panel.borrow() == now {
            return;
        }
        let np = window.global::<NowPlaying>();
        np.set_verdict_level(now.0.level);
        np.set_verdict_headline(now.0.headline.as_str().into());
        np.set_verdict_detail(now.0.detail.as_str().into());
        np.set_device_held(now.1 != Held::No);
        np.set_stream_only(now.1 == Held::Stream);
        np.set_exclusive_held(now.2);
        window.global::<PlayState>().set_volume_locked(now.3);
        *self.last_panel.borrow_mut() = now;
    }

    fn poll_deferred_scroll(&self) {
        let pending = *self.pending_scroll.borrow();
        if pending >= 0 {
            let window = self.window();
            if window.get_waveform_area_width() > 0.0 {
                window.invoke_scroll_to_track(pending);
                *self.pending_scroll.borrow_mut() = -1;
            }
        }
    }

    /// Re-render waveform if the container width changed, using cached peaks.
    fn poll_waveform_resize(&self) {
        let window = self.window();
        let w = window.get_waveform_area_width();
        let scale = window.window().scale_factor();
        // Compare physical widths, so a scale factor change also re-renders.
        let current_w = waveform::physical_width(w, scale);
        let last_w = *self.last_waveform_width.borrow();
        if current_w > 0 && current_w != last_w {
            let peaks = self.current_peaks.borrow();
            if peaks.is_empty() {
                return;
            }
            let peaks_max = self.current_peaks_max.borrow();
            let img = waveform::render_waveform(
                &peaks,
                &peaks_max,
                w,
                waveform::WAVEFORM_HEIGHT,
                scale,
            );
            drop(peaks);
            drop(peaks_max);
            window.global::<NowPlaying>().set_waveform_image(img);
            *self.last_waveform_width.borrow_mut() = current_w;
        }
    }

    fn register_devices(self: &Rc<Self>) {
        let window = self.window();
        let state = window.global::<DeviceState>();
        // Con rodio no se muestra: no cumpliría nada de lo que promete.
        state.set_visible(self.sink.engine().is_some());
        let app = self.clone();
        state.on_opened(move || {
            if let Some(engine) = app.sink.engine() {
                app.choice_error.take();
                engine.refresh_devices();
            }
        });
        let app = self.clone();
        state.on_select(move |index| {
            let Some(engine) = app.sink.engine() else { return };
            let shown = app.shown_devices.borrow();
            let index = index as usize;
            let Some(row) = shown.1.rows.get(index) else { return };
            let choice = row.choice.clone();
            let saved = app.db.put_output_device(&choice.encode()).and_then(|()| app.db.persist());
            *app.choice_error.borrow_mut() = saved.err().map(|e| {
                eprintln!("AURUM: no se pudo guardar el dispositivo: {e}");
                e.to_string()
            });
            // Solo cambiar de dispositivo suelta el actual.
            engine.select(choice, shown.1.current != Some(index));
        });
        let app = self.clone();
        state.on_set_exclusive(move |on| {
            let Some(engine) = app.sink.engine() else { return };
            let shown = app.shown_devices.borrow();
            let Some(row) = shown.1.current.and_then(|i| shown.1.rows.get(i)) else { return };
            // Dejar apagado lo que ya está apagado no corta nada.
            engine.set_exclusive(row.choice.clone(), on, on != shown.0.exclusive);
        });
    }

    fn poll_devices(&self) {
        let Some(engine) = self.sink.engine() else { return };
        let window = self.window();
        let lang = Lang::from_u8(window.global::<I18n>().get_lang() as u8);
        let mut devices = engine.devices();
        // El fallo del motor no se tapa: el de guardado entra si no hay otro.
        if devices.fault.is_none()
            && let Some(cause) = &*self.choice_error.borrow()
        {
            devices.fault = Some(Fault::Save(cause.clone()));
        }
        let view = selector::view(&devices, lang);
        let mut shown = self.shown_devices.borrow_mut();
        if shown.0 == view && shown.1 == devices {
            return;
        }
        let texts = |list: &[String]| {
            let list: Vec<SharedString> = list.iter().map(SharedString::from).collect();
            slint::ModelRc::new(slint::VecModel::from(list))
        };
        let state = window.global::<DeviceState>();
        state.set_labels(texts(&view.labels));
        state.set_current(view.current.map_or(-1, |i| i as i32));
        state.set_notes(texts(&view.notes));
        state.set_toggle(view.toggle);
        state.set_exclusive(view.exclusive);
        state.set_reconfirm(view.reconfirm);
        state.set_error(view.error.as_str().into());
        *shown = (view, devices);
    }

    /// Load and play a track from a TrackEntry (used by track-selected, next, prev).
    /// When `scroll` is true, the list scrolls to the track.
    fn play_track_entry(self: &Rc<Self>, entry: &TrackEntry, scroll: bool) {
        let window = self.window();
        let np = window.global::<NowPlaying>();
        np.set_progress(0.0);
        np.set_current_time_text(SharedString::from("0:00"));

        if self.load_track(entry) {
            self.load_waveform(entry.path.to_string());
            self.sink.play();
        }

        if scroll {
            // Resync resets the filtered model and scrolls to the current track.
            // Without this, Slint's ListView can render stale column widths
            // until the window is resized.
            self.track_list.resync(false);
        }

        self.save_state();
    }

    pub fn register_all(self: &Rc<Self>) {
        self.register_load_folder();
        self.register_album_clicked();
        self.register_add_root();
        self.register_manage_roots();
        self.register_open_url();
        self.register_language();
        self.register_background();
        self.register_track_selected();
        self.register_play_pause();
        self.register_release_device();
        self.register_volume_changed();
        self.register_seek();
        self.register_next();
        self.register_prev();
        self.register_repeat();
        self.register_devices();
        self.register_poll_timer();
    }

    fn register_load_folder(self: &Rc<Self>) {
        let app = self.clone();
        self.window().on_load_folder(move || {
            let app = app.clone();
            slint::spawn_local(async move {
                let Some(folder) = app.pick_folder(&i18n::texts(app.lang()).select_folder_title).await else {
                    return;
                };

                app.open_folder(folder);
            })
            .unwrap();
        });
    }

    /// Diálogo de carpeta compartido por Open Folder y las raíces.
    async fn pick_folder(&self, title: &str) -> Option<PathBuf> {
        let mut dialog = rfd::AsyncFileDialog::new().set_title(title);

        let lf = self.last_folder.borrow().clone();
        if !lf.as_os_str().is_empty() && lf.is_dir() {
            dialog = dialog.set_directory(&lf);
        }

        dialog.pick_folder().await.map(|f| f.path().to_path_buf())
    }

    fn register_add_root(self: &Rc<Self>) {
        let app = self.clone();
        self.window().global::<LibraryState>().on_add_root(move || {
            if app.picking_root.replace(true) {
                return;
            }
            let app = app.clone();
            slint::spawn_local(async move {
                let title = i18n::texts(app.lang()).add_folder_title;
                if let Some(folder) = app.pick_folder(&title).await {
                    app.library.add_root(folder);
                }
                app.picking_root.set(false);
            })
            .unwrap();
        });
    }

    fn register_manage_roots(self: &Rc<Self>) {
        let window = self.window();
        let state = window.global::<LibraryState>();
        let app = self.clone();
        state.on_rescan(move || app.library.rescan());
        let app = self.clone();
        state.on_clear_library(move || {
            // Un Open Folder a medio escanear volvería a llenar el índice.
            if app.window().global::<TrackListState>().get_loading() {
                return;
            }
            if app.library.clear() {
                // Si no se olvida, el arranque vuelve a escanearla.
                *app.last_folder.borrow_mut() = PathBuf::new();
                app.save_state();
            }
        });
        let app = self.clone();
        state.on_remove_root(move |index| {
            let Some(root) = app.library.remove_root(index) else {
                return;
            };
            // Si no se olvida, el arranque vuelve a escanear lo quitado.
            let under = crate::library::prefixes(&root)
                .iter()
                .any(|r| app.last_folder.borrow().starts_with(r));
            if under {
                *app.last_folder.borrow_mut() = PathBuf::new();
                app.save_state();
            }
        });
    }

    /// Camino común de Open Folder y del clic en un álbum.
    fn open_folder(self: &Rc<Self>, folder: PathBuf) {
        let same_folder = folder == *self.last_folder.borrow();
        *self.last_folder.borrow_mut() = folder.clone();

        if !same_folder {
            self.clear_for_new_folder();
        }

        self.save_state();
        self.scan_folder(folder);
    }

    fn register_album_clicked(self: &Rc<Self>) {
        let app = self.clone();
        self.window()
            .global::<LibraryState>()
            .on_album_clicked(move |id| {
                let Some(folder) = app.library.album_folder(id) else {
                    return;
                };
                // Sin carpeta (disco sin montar) no se corta lo que suena.
                if !folder.is_dir() {
                    eprintln!("AURUM biblioteca: no existe {}", folder.display());
                    return;
                }
                let window = app.window();
                // toggle-library vuelve a la vista actual y limpia el buscador.
                if window.get_show_library() {
                    window.invoke_toggle_library();
                }
                app.open_folder(folder);
            });
    }

    fn register_open_url(self: &Rc<Self>) {
        self.window()
            .set_app_version(env!("CARGO_PKG_VERSION").into());
        self.window().on_open_url(|url| {
            let url = url.to_string();
            std::thread::spawn(move || {
                let _ = std::process::Command::new("xdg-open")
                    .arg(&url)
                    .status();
            });
        });
    }

    fn apply_background(&self, path: Option<&str>) {
        let window = self.window();
        // Pure dark: do not decode what will not be seen. Old PCs thank us.
        // The name still updates so Settings shows the chosen image.
        if self.db.get_pure_dark() {
            window.set_use_custom_background(false);
            window.set_custom_background(slint::Image::default());
            let name = path
                .and_then(|p| std::path::Path::new(p).file_name())
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            window.set_background_name(name.into());
            return;
        }
        // Decode and shrink to at most 1920px wide: a huge photo would
        // otherwise live in RAM/GPU at full size (width*height*4 bytes)
        // and slow every redraw. The user's file is never touched.
        let load = |p: &str| {
            let img = image::open(p).ok()?;
            // Glass blur: shrink hard, blur the tiny version, GPU stretches it back.
            let glass = self.db.get_glass_level();
            let img = if glass > 0 {
                {
                    // macOS vibrancy: saturate and lift, never darken.
                    // Dream: tiny and washed. Clear: bigger, shapes survive.
                    let (size, sigma, sat_f, bright) = if glass == 2 {
                        (768, 2.0, 1.15, 1.03)
                    } else {
                        (320, 6.0, 1.4, 1.08)
                    };
                    let mut rgba = img.thumbnail(size, size).blur(sigma).to_rgba8();
                    for px in rgba.pixels_mut() {
                        let [r, g, b, a] = px.0;
                        let lum = 0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32;
                        let sat = |c: u8| {
                            ((lum + (c as f32 - lum) * sat_f) * bright).clamp(0.0, 255.0) as u8
                        };
                        px.0 = [sat(r), sat(g), sat(b), a];
                    }
                    image::DynamicImage::ImageRgba8(rgba)
                }
            } else if img.width() > 1920 {
                img.thumbnail(1920, 1920)
            } else {
                img
            };
            let rgba = img.to_rgba8();
            let (w, h) = rgba.dimensions();
            let buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
                rgba.as_raw(),
                w,
                h,
            );
            Some(slint::Image::from_rgba8(buffer))
        };
        match path.and_then(|p| load(p).map(|img| (p, img))) {
            Some((p, img)) => {
                window.set_custom_background(img);
                window.set_use_custom_background(true);
                let name = std::path::Path::new(p)
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| p.to_string());
                window.set_background_name(name.into());
            }
            None => {
                window.set_use_custom_background(false);
                window.set_background_name("".into());
            }
        }
    }

    fn lang(&self) -> Lang {
        Lang::from_u8(self.db.get_language())
    }

    fn apply_language(&self, lang: Lang) {
        let window = self.window();
        let tr = window.global::<I18n>();
        tr.set_t(i18n::texts(lang));
        tr.set_lang(lang.as_u8() as i32);
        // Lo dinámico se rehace acá.
        let status = self.output_status_text(lang, self.db.get_output_rate());
        window.set_output_status(status.into());
        self.library.retranslate();
        self.track_list.update_summary();
        self.retranslate_now_playing(lang);
    }

    /// Rehace lo que Rust armó para el tema cargado: canales y MPRIS.
    fn retranslate_now_playing(&self, lang: Lang) {
        let path = self.now_playing_path();
        if path.is_empty() {
            return;
        }
        let meta = self.db.get_track_meta(&path).ok().flatten();
        let window = self.window();
        let np = window.global::<NowPlaying>();
        // Sin ficha (Biblioteca vaciada) el badge queda como estaba.
        if meta.is_some() {
            let (_, _, channels) = tech_labels(&path, meta.as_ref(), lang);
            np.set_channels_text(SharedString::from(channels));
        }

        // MPRIS solo cambia de idioma si el artista es desconocido.
        let artist = np.get_artist().to_string();
        if artist != "Unknown Artist" {
            return;
        }
        let artist = i18n::artist(lang, &artist);
        let title = np.get_title().to_string();
        let cover = self.db.get_cover_art(&path).ok().flatten();
        self.media_controls.borrow_mut().set_metadata(
            &MprisTrackInfo {
                artist: &artist,
                title: &title,
                duration_secs: np.get_duration_secs() as f64,
                path: &path,
            },
            cover.as_deref(),
        );
    }

    fn register_language(self: &Rc<Self>) {
        self.apply_language(self.lang());
        let app = self.clone();
        self.window().global::<I18n>().on_set_language(move |value| {
            let lang = Lang::from_u8(value as u8);
            if let Err(e) = app.db.put_language(lang.as_u8()) {
                eprintln!("AURUM: no se pudo guardar el idioma: {e}");
            }
            app.apply_language(lang);
        });
    }

    // Texto de OUTPUT: tasa real del stream y, si la elegida no está en
    // clock.allowed-rates de PipeWire, aviso de que el servidor remuestrea.
    fn output_status_text(&self, lang: Lang, chosen: u32) -> String {
        let fmt = |r: u32| if r % 1000 == 0 { format!("{} kHz", r / 1000) }
            else { format!("{:.1} kHz", r as f32 / 1000.0) };
        let allowed = crate::utils::pipewire_allowed_rates();
        match allowed {
            // Con el motor nuevo una tasa recién elegida todavía no corre: el
            // aviso vale solo para la que se aplicó al arrancar.
            Some(list) if !list.contains(&chosen)
                && (self.sink.engine().is_none()
                    || crate::utils::effective_output_rate(chosen) == self.output_rate) =>
                i18n::output_capped(lang, &fmt(chosen),
                    &fmt(crate::utils::effective_output_rate(chosen))),
            _ => fmt(self.output_rate),
        }
    }

    fn register_background(self: &Rc<Self>) {
        // Restore the saved background, if any and still readable.
        let saved = self.db.get_background();
        self.window().set_glass_level(self.db.get_glass_level() as i32);
        self.window().set_dim_level(self.db.get_dim_level() as i32);
        self.window().set_pure_dark(self.db.get_pure_dark());
        self.window().set_output_rate(self.db.get_output_rate() as i32);
        self.apply_background(saved.as_deref());

        let app = self.clone();
        self.window().on_choose_background(move || {
            let app = app.clone();
            slint::spawn_local(async move {
                let texts = i18n::texts(app.lang());
                let dialog = rfd::AsyncFileDialog::new()
                    .set_title(texts.choose_image_title.as_str())
                    .add_filter(texts.images_filter.as_str(), &["jpg", "jpeg", "png", "webp", "bmp"]);
                let Some(file) = dialog.pick_file().await else {
                    return;
                };
                let path = file.path().to_string_lossy().to_string();
                if image::open(file.path()).is_ok() {
                    let _ = app.db.put_background(Some(&path));
                    app.apply_background(Some(&path));
                }
            })
            .unwrap();
        });

        let app = self.clone();
        self.window().on_set_glass(move |level| {
            let level = level.clamp(0, 2) as u8;
            let _ = app.db.put_glass_level(level);
            app.window().set_glass_level(level as i32);
            let saved = app.db.get_background();
            app.apply_background(saved.as_deref());
        });

        let app = self.clone();
        self.window().on_set_dim(move |level| {
            let level = level.clamp(0, 2) as u8;
            let _ = app.db.put_dim_level(level);
            app.window().set_dim_level(level as i32);
        });

        let app = self.clone();
        self.window().on_toggle_pure_dark(move || {
            let on = !app.db.get_pure_dark();
            let _ = app.db.put_pure_dark(on);
            app.window().set_pure_dark(on);
            // Re-apply either way: frees the texture when turning on,
            // decodes the image only now when turning off.
            let saved = app.db.get_background();
            app.apply_background(saved.as_deref());
        });

        let app = self.clone();
        self.window().on_set_output_rate(move |rate| {
            if [48000, 88200, 96000, 176400, 192000, 352800, 384000].contains(&rate) {
                let _ = app.db.put_output_rate(rate as u32);
                app.window().set_output_rate(rate);
                let status = app.output_status_text(app.lang(), rate as u32);
                app.window().set_output_status(status.into());
            }
        });

        let app = self.clone();
        self.window().on_reset_background(move || {
            let _ = app.db.put_background(None);
            app.apply_background(None);
        });
    }

    fn register_track_selected(self: &Rc<Self>) {
        let app = self.clone();
        self.window()
            .global::<TrackListState>()
            .on_track_selected(move |entry| {
                app.play_track_entry(&entry, false);
            });
    }

    fn register_play_pause(self: &Rc<Self>) {
        let app = self.clone();
        self.window()
            .global::<PlayState>()
            .on_play_pause(move || {
                if app.sink.is_paused() {
                    app.sink.play();
                } else {
                    app.sink.pause();
                }
            });
    }

    fn register_release_device(self: &Rc<Self>) {
        let app = self.clone();
        self.window()
            .global::<PlayState>()
            .on_release_device(move || app.sink.release_device());
    }

    fn register_volume_changed(self: &Rc<Self>) {
        let app = self.clone();
        self.window()
            .global::<PlayState>()
            .on_volume_changed(move |vol| {
                let muted = app.window().global::<PlayState>().get_muted();
                app.sink.set_volume(if muted { 0.0 } else { vol });
                app.save_state();
            });
    }

    fn register_seek(self: &Rc<Self>) {
        let app = self.clone();
        self.window().global::<PlayState>().on_seek(move |progress| {
            let dur = app.now_playing_duration();
            let target = Duration::from_secs_f64(progress as f64 * dur);
            if let Err(e) = app.sink.try_seek(target) {
                eprintln!("seek error: {e}");
            }
            let window = app.window();
            let np = window.global::<NowPlaying>();
            np.set_progress(progress);
            np.set_current_time_text(SharedString::from(format_duration_secs(
                progress as f64 * dur,
            )));
        });
    }

    fn register_next(self: &Rc<Self>) {
        let app = self.clone();
        self.window().global::<PlayState>().on_next(move || {
            let path = app.now_playing_path();
            let idx = app.track_list.find_index_by_path(&path);
            let count = app.track_list.track_count() as i32;
            // Manual Next siempre avanza (incluso en Repeat One); Repeat All
            // envuelve del último al primero.
            let target = if idx >= 0 && idx < count - 1 {
                Some((idx + 1) as usize)
            } else if idx >= 0 && app.repeat.get() == RepeatMode::All {
                Some(0)
            } else {
                None
            };
            if let Some(entry) = target.and_then(|i| app.track_list.get_track_at(i)) {
                app.play_track_entry(&entry, true);
            }
        });
    }

    fn register_prev(self: &Rc<Self>) {
        let app = self.clone();
        self.window().global::<PlayState>().on_prev(move || {
            let path = app.now_playing_path();
            let idx = app.track_list.find_index_by_path(&path);
            let count = app.track_list.track_count() as i32;
            let target = if idx > 0 {
                Some((idx - 1) as usize)
            } else if idx == 0 && count > 1 && app.repeat.get() == RepeatMode::All {
                Some((count - 1) as usize)
            } else {
                None
            };
            if let Some(entry) = target.and_then(|i| app.track_list.get_track_at(i)) {
                app.play_track_entry(&entry, true);
            }
        });
    }


    /// Repeat button / `R` key: cycle Off -> All -> One and persist the choice.
    fn register_repeat(self: &Rc<Self>) {
        let window = self.window();
        let ps = window.global::<PlayState>();
        ps.set_repeat_mode(self.repeat.get().as_u8() as i32);
        let app = self.clone();
        ps.on_repeat_cycled(move || {
            let next = app.repeat.get().next();
            app.repeat.set(next);
            app.window().global::<PlayState>().set_repeat_mode(next.as_u8() as i32);
            if let Err(e) = app.db.put_repeat_mode(next.as_u8()) {
                eprintln!("Failed to save repeat mode: {e}");
            }
        });
    }

    fn register_poll_timer(self: &Rc<Self>) {
        let timer = slint::Timer::default();
        let app = self.clone();
        let mut save_counter: u32 = 0;
        let mut last_mpris_state: Option<bool> = None;

        timer.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(POLL_INTERVAL_MS),
            move || {
                if app.weak.upgrade().is_none() {
                    return;
                }

                app.poll_playback_progress();
                app.poll_auto_advance();
                app.poll_verdict();
                app.poll_devices();
                app.poll_deferred_scroll();
                app.poll_waveform_resize();

                if app.scan_pending.get() && !app.window().global::<TrackListState>().get_loading() {
                    app.scan_pending.set(false);
                    app.library.reload();
                }

                // Only update MPRIS playback status when it changes.
                let is_paused = app.sink.is_paused();
                let is_empty = app.sink.empty();
                let mpris_state = if is_empty { None } else { Some(!is_paused) };
                if mpris_state != last_mpris_state {
                    last_mpris_state = mpris_state;
                    let progress_secs = app.sink.get_pos().as_secs_f64();
                    let playback = if is_empty {
                        MediaPlayback::Stopped
                    } else if !is_paused {
                        MediaPlayback::Playing {
                            progress: Some(MediaPosition(Duration::from_secs_f64(progress_secs))),
                        }
                    } else {
                        MediaPlayback::Paused {
                            progress: Some(MediaPosition(Duration::from_secs_f64(progress_secs))),
                        }
                    };
                    app.media_controls.borrow_mut().set_playback(playback);
                }

                save_counter += 1;
                if save_counter >= SAVE_INTERVAL_TICKS {
                    save_counter = 0;
                    if !app.now_playing_path().is_empty() {
                        app.save_state();
                    }
                }
            },
        );

        *self.main_timer.borrow_mut() = Some(timer);
    }
}

fn is_dsd(path: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("dsf") || e.eq_ignore_ascii_case("dff"))
}
