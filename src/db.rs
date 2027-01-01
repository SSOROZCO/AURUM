use anyhow::Result;
use fjall::{Database, KeyspaceCreateOptions, PersistMode};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TrackMeta {
    pub path: PathBuf,
    pub artist: String,
    pub title: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub total_duration_secs: f64,
    pub mtime_secs: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TrackPeaks {
    pub peaks: Vec<f32>,
    pub peaks_max: Vec<f32>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlayerState {
    pub current_track: Option<String>,
    pub seek_secs: f64,
    pub volume: f32,
    pub last_folder: Option<PathBuf>,
    #[serde(default)]
    pub shuffle: bool,
    #[serde(default)]
    pub sort_column: i32,
    #[serde(default = "default_true")]
    pub sort_ascending: bool,
}

fn default_true() -> bool {
    true
}

impl Default for PlayerState {
    fn default() -> Self {
        Self {
            current_track: None,
            seek_secs: 0.0,
            volume: 1.0,
            last_folder: None,
            shuffle: false,
            sort_column: 0,
            sort_ascending: true,
        }
    }
}

const BINCODE_CONFIG: bincode::config::Configuration<
    bincode::config::LittleEndian,
    bincode::config::Varint,
> = bincode::config::standard();

pub struct TrackDatabase {
    db: Database,
    tracks: fjall::Keyspace,
    peaks: fjall::Keyspace,
    covers: fjall::Keyspace,
    thumbs: fjall::Keyspace,
    // Año del álbum por ruta; 0 = revisado y sin año. Va aparte de `tracks`
    // para no cambiar el formato bincode de TrackMeta.
    years: fjall::Keyspace,
    albums: fjall::Keyspace,
    state: fjall::Keyspace,
}

impl TrackDatabase {
    pub fn open<P: AsRef<Path>>(db_path: P) -> Result<Self> {
        let db = Database::builder(db_path).open()?;
        let tracks = db.keyspace("tracks", KeyspaceCreateOptions::default)?;
        let peaks = db.keyspace("peaks", KeyspaceCreateOptions::default)?;
        let covers = db.keyspace("covers", KeyspaceCreateOptions::default)?;
        let thumbs = db.keyspace("thumbs", KeyspaceCreateOptions::default)?;
        let years = db.keyspace("years", KeyspaceCreateOptions::default)?;
        let state = db.keyspace("state", KeyspaceCreateOptions::default)?;
        let albums = db.keyspace("albums", KeyspaceCreateOptions::default)?;
        Ok(Self {
            db,
            tracks,
            peaks,
            covers,
            thumbs,
            years,
            albums,
            state,
        })
    }

    /// Flush all pending writes to disk.
    pub fn persist(&self) -> Result<()> {
        self.db.persist(PersistMode::SyncAll)?;
        Ok(())
    }

    /// Flush memtables to segments and compact, so the write-ahead journals do
    /// not linger on disk between runs. Called on a clean exit.
    pub fn flush_and_compact(&self) -> Result<()> {
        for ks in [
            &self.tracks,
            &self.peaks,
            &self.covers,
            &self.thumbs,
            &self.years,
            &self.albums,
            &self.state,
        ] {
            ks.rotate_memtable_and_wait()?;
            ks.major_compact()?;
        }
        self.db.persist(PersistMode::SyncAll)?;
        Ok(())
    }

    /// Store track metadata (cheap; written during a scan).
    pub fn put_meta(&self, meta: &TrackMeta) -> Result<()> {
        let key = meta.path.to_string_lossy().to_string();
        let meta_bytes = bincode::serde::encode_to_vec(meta, BINCODE_CONFIG)?;
        self.tracks.insert(key.as_bytes(), meta_bytes)?;
        Ok(())
    }

    /// Store cover art bytes for a track (cheap; written during a scan).
    pub fn put_cover<P: AsRef<Path>>(&self, path: P, cover_art: &[u8]) -> Result<()> {
        let key = path.as_ref().to_string_lossy().to_string();
        self.covers.insert(key.as_bytes(), cover_art)?;
        Ok(())
    }

    /// Store the waveform peaks for a track (computed on demand on first play).
    pub fn put_peaks<P: AsRef<Path>>(&self, path: P, track_peaks: &TrackPeaks) -> Result<()> {
        let key = path.as_ref().to_string_lossy().to_string();
        let peaks_bytes = bincode::serde::encode_to_vec(track_peaks, BINCODE_CONFIG)?;
        self.peaks.insert(key.as_bytes(), peaks_bytes)?;
        Ok(())
    }

    pub fn get_track_meta<P: AsRef<Path>>(&self, path: P) -> Result<Option<TrackMeta>> {
        let key = path.as_ref().to_string_lossy().to_string();
        if let Some(value) = self.tracks.get(key.as_bytes())? {
            let (meta, _) =
                bincode::serde::decode_from_slice::<TrackMeta, _>(&value, BINCODE_CONFIG)?;
            return Ok(Some(meta));
        }
        Ok(None)
    }

    pub fn get_track_peaks<P: AsRef<Path>>(&self, path: P) -> Result<Option<TrackPeaks>> {
        let key = path.as_ref().to_string_lossy().to_string();
        if let Some(value) = self.peaks.get(key.as_bytes())? {
            let (peaks, _) =
                bincode::serde::decode_from_slice::<TrackPeaks, _>(&value, BINCODE_CONFIG)?;
            return Ok(Some(peaks));
        }
        Ok(None)
    }

    pub fn get_cover_art<P: AsRef<Path>>(&self, path: P) -> Result<Option<Vec<u8>>> {
        let key = path.as_ref().to_string_lossy().to_string();
        if let Some(value) = self.covers.get(key.as_bytes())? {
            return Ok(Some(value.to_vec()));
        }
        Ok(None)
    }

    /// Guarda el resultado de buscar el año; 0 si el archivo no lo tiene.
    pub fn put_year<P: AsRef<Path>>(&self, path: P, year: u16) -> Result<()> {
        let key = path.as_ref().to_string_lossy().to_string();
        self.years
            .insert(key.as_bytes(), year.to_le_bytes().to_vec())?;
        Ok(())
    }

    /// None: el archivo todavía no se revisó. Some(0): no tiene año.
    pub fn get_year<P: AsRef<Path>>(&self, path: P) -> Result<Option<u16>> {
        let key = path.as_ref().to_string_lossy().to_string();
        let value = self.years.get(key.as_bytes())?;
        Ok(value.and_then(|v| v.get(..2).map(|b| u16::from_le_bytes([b[0], b[1]]))))
    }

    pub fn put_album<P: AsRef<Path>>(&self, path: P, album: &str) -> Result<()> {
        let key = path.as_ref().to_string_lossy().to_string();
        self.albums
            .insert(key.as_bytes(), album.as_bytes().to_vec())?;
        Ok(())
    }

    pub fn get_album<P: AsRef<Path>>(&self, path: P) -> Result<Option<String>> {
        let key = path.as_ref().to_string_lossy().to_string();
        let value = self.albums.get(key.as_bytes())?;
        Ok(value.map(|v| String::from_utf8_lossy(&v).into_owned()))
    }

    /// Miniatura JPEG de un álbum; la clave es la ruta de la carpeta.
    pub fn put_thumb<P: AsRef<Path>>(&self, folder: P, jpeg: &[u8]) -> Result<()> {
        let key = folder.as_ref().to_string_lossy().to_string();
        self.thumbs.insert(key.as_bytes(), jpeg)?;
        Ok(())
    }

    pub fn get_thumb<P: AsRef<Path>>(&self, folder: P) -> Result<Option<Vec<u8>>> {
        let key = folder.as_ref().to_string_lossy().to_string();
        if let Some(value) = self.thumbs.get(key.as_bytes())? {
            return Ok(Some(value.to_vec()));
        }
        Ok(None)
    }

    /// Raíces de la Biblioteca, en una clave propia del keyspace de estado.
    pub fn get_library_roots(&self) -> Result<Vec<PathBuf>> {
        let Some(value) = self.state.get(b"library_roots")? else {
            return Ok(Vec::new());
        };
        let (roots, _) =
            bincode::serde::decode_from_slice::<Vec<PathBuf>, _>(&value, BINCODE_CONFIG)?;
        Ok(roots)
    }

    pub fn put_library_roots(&self, roots: &[PathBuf]) -> Result<()> {
        let bytes = bincode::serde::encode_to_vec(roots, BINCODE_CONFIG)?;
        self.state.insert(b"library_roots", bytes)?;
        self.persist()
    }

    /// Borra del índice los temas y lo guardado por su ruta. No toca archivos.
    pub fn remove_tracks(&self, paths: &[PathBuf]) -> Result<()> {
        for path in paths {
            let key = path.to_string_lossy();
            self.tracks.remove(key.as_bytes())?;
            self.peaks.remove(key.as_bytes())?;
            self.covers.remove(key.as_bytes())?;
            self.years.remove(key.as_bytes())?;
            self.albums.remove(key.as_bytes())?;
        }
        Ok(())
    }

    /// Vacía el índice y olvida las raíces y sus dispositivos. Los ajustes
    /// del keyspace de estado quedan; los archivos de música no se tocan.
    pub fn clear_library(&self) -> Result<()> {
        // Primero los temas: si algo falla, las raíces siguen y se reintenta.
        for ks in [
            &self.tracks,
            &self.peaks,
            &self.covers,
            &self.thumbs,
            &self.years,
            &self.albums,
        ] {
            ks.clear()?;
        }
        self.state.remove(b"library_roots")?;
        self.state.remove(b"library_root_devs")?;
        self.persist()
    }

    pub fn remove_thumb<P: AsRef<Path>>(&self, folder: P) -> Result<()> {
        let key = folder.as_ref().to_string_lossy().to_string();
        self.thumbs.remove(key.as_bytes())?;
        Ok(())
    }

    /// Dispositivo donde estaba cada raíz. Va en una clave aparte para no
    /// cambiar el formato de `library_roots`: una raíz sin par es None.
    pub fn get_root_devs(&self) -> Result<Vec<(PathBuf, u64)>> {
        let Some(value) = self.state.get(b"library_root_devs")? else {
            return Ok(Vec::new());
        };
        let (devs, _) =
            bincode::serde::decode_from_slice::<Vec<(PathBuf, u64)>, _>(&value, BINCODE_CONFIG)?;
        Ok(devs)
    }

    pub fn put_root_devs(&self, devs: &[(PathBuf, u64)]) -> Result<()> {
        let bytes = bincode::serde::encode_to_vec(devs, BINCODE_CONFIG)?;
        self.state.insert(b"library_root_devs", bytes)?;
        self.persist()
    }

    pub fn has_tracks(&self) -> bool {
        self.tracks.iter().next().is_some()
    }

    pub fn list_all_track_metas(&self) -> Result<Vec<TrackMeta>> {
        let mut metas = Vec::new();
        for guard in self.tracks.iter() {
            let (_key, value) = guard.into_inner()?;
            match bincode::serde::decode_from_slice::<TrackMeta, _>(&value, BINCODE_CONFIG) {
                Ok((meta, _)) => metas.push(meta),
                Err(e) => {
                    eprintln!("Failed to deserialize track meta: {e}");
                }
            }
        }
        Ok(metas)
    }

    pub fn get_player_state(&self) -> Result<Option<PlayerState>> {
        if let Some(value) = self.state.get(b"player")? {
            let (state, _) =
                bincode::serde::decode_from_slice::<PlayerState, _>(&value, BINCODE_CONFIG)?;
            Ok(Some(state))
        } else {
            Ok(None)
        }
    }

    pub fn put_player_state(&self, state: &PlayerState) -> Result<()> {
        let value = bincode::serde::encode_to_vec(state, BINCODE_CONFIG)?;
        self.state.insert(b"player", value)?;
        Ok(())
    }

    /// Repeat mode lives under its own key so the bincode layout of
    /// `PlayerState` (and any state saved by older versions) stays valid.
    pub fn get_repeat_mode(&self) -> Result<u8> {
        Ok(self
            .state
            .get(b"repeat")?
            .and_then(|v| v.first().copied())
            .unwrap_or(0))
    }

    pub fn put_repeat_mode(&self, mode: u8) -> Result<()> {
        self.state.insert(b"repeat", vec![mode])?;
        Ok(())
    }

    /// Custom background image path, own key like repeat mode.
    /// Empty value means the built-in background.
    pub fn get_background(&self) -> Option<String> {
        self.state
            .get(b"background")
            .ok()
            .flatten()
            .and_then(|v| String::from_utf8(v.to_vec()).ok())
            .filter(|s| !s.is_empty())
    }

    pub fn put_background(&self, path: Option<&str>) -> Result<()> {
        self.state
            .insert(b"background", path.unwrap_or("").as_bytes())?;
        Ok(())
    }

    /// 0 = off, 1 = 【entity-Dream¦canonical_name=Dream】, 2 = Clear. Old bool value 1 reads as 【entity-Dream¦canonical_name=Dream】.
    pub fn get_glass_level(&self) -> u8 {
        self.state
            .get(b"glass")
            .ok()
            .flatten()
            .and_then(|v| v.first().copied())
            .unwrap_or(0)
            .min(2)
    }

    pub fn put_glass_level(&self, level: u8) -> Result<()> {
        self.state.insert(b"glass", vec![level.min(2)])?;
        Ok(())
    }

    pub fn get_dim_level(&self) -> u8 {
        self.state
            .get(b"dim")
            .ok()
            .flatten()
            .and_then(|v| v.first().copied())
            .unwrap_or(1)
            .min(2)
    }

    pub fn put_dim_level(&self, level: u8) -> Result<()> {
        self.state.insert(b"dim", vec![level.min(2)])?;
        Ok(())
    }

    /// Idioma de la interfaz. Sin clave: 0, English (London).
    pub fn get_language(&self) -> u8 {
        self.state
            .get(b"language")
            .ok()
            .flatten()
            .and_then(|v| v.first().copied())
            .unwrap_or(0)
    }

    pub fn put_language(&self, lang: u8) -> Result<()> {
        self.state.insert(b"language", vec![lang])?;
        self.persist()
    }

    pub fn get_pure_dark(&self) -> bool {
        self.state
            .get(b"pure")
            .ok()
            .flatten()
            .and_then(|v| v.first().copied())
            .unwrap_or(0)
            == 1
    }

    pub fn put_pure_dark(&self, on: bool) -> Result<()> {
        self.state.insert(b"pure", vec![on as u8])?;
        Ok(())
    }

    /// La entrada elegida en el selector, como la codifica `selector::Choice`.
    pub fn get_output_device(&self) -> Option<String> {
        let value = self.state.get(b"output_device").ok().flatten()?;
        String::from_utf8(value.to_vec()).ok()
    }

    pub fn put_output_device(&self, choice: &str) -> Result<()> {
        self.state
            .insert(b"output_device", choice.as_bytes().to_vec())?;
        Ok(())
    }

    /// Frecuencia de salida elegida en ajustes (Hz). Solo valores de la lista.
    pub fn get_output_rate(&self) -> u32 {
        let rate = self
            .state
            .get(b"rate")
            .ok()
            .flatten()
            .and_then(|v| {
                v.get(..4)
                    .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
            })
            .unwrap_or(48000);
        if [48000, 88200, 96000, 176400, 192000, 352800, 384000].contains(&rate) {
            rate
        } else {
            48000
        }
    }

    pub fn put_output_rate(&self, rate: u32) -> Result<()> {
        self.state.insert(b"rate", rate.to_le_bytes().to_vec())?;
        Ok(())
    }
}
