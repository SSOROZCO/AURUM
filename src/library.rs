// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (C) 2026 Orozco Sergio Sebastián — https://github.com/SSOROZCO/AURUM
// Parte de AURUM. Hecho en Mendoza, Argentina. Mate, los Andes y buen oído.
//! Vista Biblioteca: una carpeta de la base es un álbum.
use crate::db::{TrackDatabase, TrackMeta};
use crate::i18n::{self, Lang, Notice};
use crate::scan::{ScanMsg, ScanSummary, start_scan};
use crate::{AlbumItem, AlbumRow, AppWindow, LibraryState, RootItem};
use image::DynamicImage;
use rayon::prelude::*;
use slint::{ComponentHandle, ModelRc, Rgb8Pixel, SharedPixelBuffer, Timer, TimerMode, VecModel};
use std::cell::{Cell, RefCell};
use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::os::unix::fs::MetadataExt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const DEBOUNCE: Duration = Duration::from_millis(120);
const THUMB_SIDE: u32 = 224;
const THUMB_QUALITY: u8 = 82;
// Marca de álbum con varios formatos; el texto lo pone el idioma.
const MIXED: &str = "*";
const COVER_NAMES: [&str; 4] = ["cover", "folder", "front", "album"];

// A diferencia de slint::Image, el buffer puede cruzar de hilo.
type Pixels = SharedPixelBuffer<Rgb8Pixel>;

struct Album {
    name: String,
    search: String,
    order: Vec<u32>,
    letter: char,
    format: String,
    folder: PathBuf,
    // Tema de menor ruta, para buscar la portada embebida.
    track: PathBuf,
    cover: Option<Pixels>,
}

struct Library {
    albums: Vec<Album>,
    tracks: usize,
    bytes: u64,
}

pub struct LibraryController {
    window: slint::Weak<AppWindow>,
    db: Arc<TrackDatabase>,
    albums: RefCell<Vec<Album>>,
    // Alineadas por índice con `albums`.
    covers: RefCell<Vec<slint::Image>>,
    // Una carga a la vez: evita generar dos veces las mismas miniaturas.
    load_lock: Arc<Mutex<()>>,
    roots: RefCell<Vec<PathBuf>>,
    // El escaneo de una raíz terminó y falta aplicar la recarga.
    scan_finished: Cell<bool>,
    loaded: Cell<bool>,
    generation: Cell<u64>,
    filter: RefCell<String>,
    // Datos de lo que se ve, para rehacerlo al cambiar de idioma.
    totals: Cell<Option<(u64, u64, u64)>>,
    notices: RefCell<Vec<Notice>>,
    cols: Cell<usize>,
    rows: Rc<VecModel<AlbumRow>>,
    search_timer: Timer,
    resize_timer: Timer,
}

impl LibraryController {
    pub fn new(window: &AppWindow, db: Arc<TrackDatabase>) -> Rc<Self> {
        let rows = Rc::new(VecModel::<AlbumRow>::default());
        let state = window.global::<LibraryState>();
        state.set_rows(ModelRc::from(rows.clone()));
        state.set_stats(Default::default());

        let db_roots = db.get_library_roots().unwrap_or_else(|e| {
            eprintln!("AURUM biblioteca: no se pudieron leer las raíces: {e}");
            Vec::new()
        });

        let this = Rc::new(Self {
            window: window.as_weak(),
            db,
            albums: RefCell::default(),
            covers: RefCell::default(),
            load_lock: Arc::default(),
            roots: RefCell::new(db_roots),
            scan_finished: Cell::new(false),
            loaded: Cell::new(false),
            generation: Cell::new(0),
            filter: RefCell::default(),
            totals: Cell::new(None),
            notices: RefCell::default(),
            cols: Cell::new(5),
            rows,
            search_timer: Timer::default(),
            resize_timer: Timer::default(),
        });
        this.publish_roots();
        this.reload();

        let c = this.clone();
        state.on_filter_changed(move |text| {
            let inner = c.clone();
            let text = normalize(&text);
            c.search_timer
                .start(TimerMode::SingleShot, DEBOUNCE, move || {
                    if *inner.filter.borrow() == text {
                        return;
                    }
                    inner.filter.replace(text.clone());
                    inner.rebuild();
                    if let Some(w) = inner.window.upgrade() {
                        let s = w.global::<LibraryState>();
                        s.set_filter_serial(s.get_filter_serial().wrapping_add(1));
                    }
                });
        });

        let c = this.clone();
        state.on_resized(move |width| {
            // Ancho lógico: celda mínima 150, spacing 16, márgenes 28 + 28.
            if width < 300.0 {
                return;
            }
            let cols = (((width - 56.0 + 16.0) / 166.0).floor() as usize).max(1);
            let inner = c.clone();
            c.resize_timer
                .start(TimerMode::SingleShot, DEBOUNCE, move || {
                    if inner.cols.replace(cols) != cols {
                        inner.rebuild();
                    }
                });
        });

        this
    }

    /// Lee la base en un hilo. Gana la última carga lanzada, no la última que termina.
    pub fn reload(self: &Rc<Self>) {
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        let started = Instant::now();
        let db = self.db.clone();
        let (tx, rx) = async_channel::bounded(1);
        let lock = self.load_lock.clone();
        let roots = self.roots.borrow().clone();
        std::thread::spawn(move || {
            let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            let _ = tx.send_blocking(load(&db, &roots));
        });
        let this = self.clone();
        let task = slint::spawn_local(async move {
            let Ok(result) = rx.recv().await else { return };
            // Comprobación en el hilo de la UI, justo antes de aplicar.
            if generation != this.generation.get() {
                return;
            }
            if this.scan_finished.replace(false) {
                if let Some(w) = this.window.upgrade() {
                    w.global::<LibraryState>().set_scanning(false);
                }
            }
            match result {
                Ok(library) => {
                    this.apply(library);
                    eprintln!(
                        "AURUM biblioteca: carga completa en {} ms",
                        started.elapsed().as_millis()
                    );
                }
                Err(e) => eprintln!("AURUM biblioteca: no se pudo leer la base: {e}"),
            }
        });
        if let Err(e) = task {
            eprintln!("AURUM biblioteca: no se pudo programar la carga: {e}");
        }
    }

    fn apply(&self, library: Library) {
        let totals = (
            library.albums.len() as u64,
            library.tracks as u64,
            library.bytes,
        );
        self.totals.set(Some(totals));
        self.publish_stats();
        let mut albums = library.albums;
        let covers = albums
            .iter_mut()
            .map(|a| {
                a.cover
                    .take()
                    .map(slint::Image::from_rgb8)
                    .unwrap_or_default()
            })
            .collect();
        self.covers.replace(covers);
        self.albums.replace(albums);
        self.loaded.set(true);
        self.rebuild();
    }

    fn lang(&self) -> Lang {
        Lang::from_u8(self.db.get_language())
    }

    fn publish_stats(&self) {
        let (Some(w), Some((albums, tracks, bytes))) = (self.window.upgrade(), self.totals.get())
        else {
            return;
        };
        let stats = i18n::stats(self.lang(), albums, tracks, bytes);
        w.global::<LibraryState>().set_stats(stats.into());
    }

    /// Reemplaza los avisos del panel; una lista vacía los borra.
    fn set_notices(&self, notices: Vec<Notice>) {
        self.notices.replace(notices);
        self.publish_notices();
    }

    fn publish_notices(&self) {
        let Some(w) = self.window.upgrade() else {
            return;
        };
        let lang = self.lang();
        let lines: Vec<String> = self.notices.borrow().iter().map(|n| n.text(lang)).collect();
        w.global::<LibraryState>()
            .set_notice(lines.join("\n").into());
    }

    /// Rehace en el idioma actual todo lo que la Biblioteca arma en Rust.
    pub fn retranslate(&self) {
        let Some(w) = self.window.upgrade() else {
            return;
        };
        self.publish_stats();
        // La interfaz borra el aviso al cerrar el panel: uno viejo no vuelve.
        if !w.global::<LibraryState>().get_notice().is_empty() {
            self.publish_notices();
        }
        if self.loaded.get() {
            self.rebuild();
        }
    }

    /// Sin raíces ni temas: se arranca en la Biblioteca.
    pub fn is_first_run(&self) -> bool {
        self.roots.borrow().is_empty() && !self.db.has_tracks()
    }

    fn publish_roots(&self) {
        let Some(w) = self.window.upgrade() else {
            return;
        };
        let items: Vec<RootItem> = self
            .roots
            .borrow()
            .iter()
            .map(|root| RootItem {
                name: root_name(root).into(),
                path: root.to_string_lossy().as_ref().into(),
            })
            .collect();
        w.global::<LibraryState>()
            .set_roots(ModelRc::new(VecModel::from(items)));
    }

    /// Agrega una raíz y la escanea. No toca la carpeta actual ni la cola.
    pub fn add_root(self: &Rc<Self>, folder: PathBuf) {
        let Some(w) = self.window.upgrade() else {
            return;
        };
        let state = w.global::<LibraryState>();
        if state.get_scanning() {
            return;
        }
        let known: Vec<PathBuf> = self.roots.borrow().iter().map(|r| resolved(r)).collect();
        if let Some(found) = overlap(&known, &resolved(&folder)) {
            self.set_notices(vec![found.notice()]);
            return;
        }
        if std::fs::read_dir(&folder).is_err() {
            self.set_notices(vec![Notice::Unreadable]);
            return;
        }
        // La tarea se programa antes de guardar y corre después de salir de aquí.
        let this = self.clone();
        let root = folder.clone();
        let task = slint::spawn_local(async move {
            if !this.roots.borrow().contains(&root) {
                return;
            }
            let (summary, note) = check_root(this.db.clone(), &root).await;
            let notes = note.filter(|_| summary.failed);
            this.finish_scan(notes.into_iter().collect(), summary.skipped);
        });
        if let Err(e) = task {
            eprintln!("AURUM biblioteca: no se pudo seguir el escaneo: {e}");
            state.set_scanning(false);
            self.set_notices(vec![Notice::ScanNotStarted]);
            return;
        }

        let mut roots = self.roots.borrow().clone();
        roots.push(folder.clone());
        if let Err(e) = self.db.put_library_roots(&roots) {
            eprintln!("AURUM biblioteca: no se pudo guardar la raíz: {e}");
            self.set_notices(vec![Notice::NotSaved]);
            return;
        }
        self.roots.replace(roots);
        self.publish_roots();
        self.set_notices(Vec::new());
        state.set_scanning(true);
    }

    fn finish_scan(self: &Rc<Self>, mut notes: Vec<Notice>, skipped: usize) {
        if skipped > 0 {
            notes.push(Notice::Skipped(skipped));
        }
        self.set_notices(notes);
        self.scan_finished.set(true);
        self.reload();
    }

    /// Reescanea las raíces de a una y quita los temas cuyo archivo ya no existe.
    pub fn rescan(self: &Rc<Self>) {
        let Some(w) = self.window.upgrade() else {
            return;
        };
        let state = w.global::<LibraryState>();
        let roots = self.roots.borrow().clone();
        if state.get_scanning() || roots.is_empty() {
            return;
        }
        state.set_confirm_index(-1);
        self.set_notices(Vec::new());
        state.set_scanning(true);
        let this = self.clone();
        let task = slint::spawn_local(async move {
            let (mut notes, mut skipped) = (Vec::new(), 0);
            for root in roots {
                let name = root_name(&root);
                let (summary, note) = check_root(this.db.clone(), &root).await;
                skipped += summary.skipped;
                if let Some(note) = note {
                    notes.push(note);
                } else if let Err(e) = clean_ghosts(this.db.clone(), root).await {
                    eprintln!("AURUM biblioteca: no se pudo limpiar {name}: {e}");
                    notes.push(Notice::NotCleaned(name));
                }
            }
            this.finish_scan(notes, skipped);
        });
        if let Err(e) = task {
            eprintln!("AURUM biblioteca: no se pudo reescanear: {e}");
            state.set_scanning(false);
        }
    }

    /// Quita la raíz y sus temas del índice. Devuelve la raíz quitada.
    pub fn remove_root(self: &Rc<Self>, index: i32) -> Option<PathBuf> {
        let w = self.window.upgrade()?;
        let state = w.global::<LibraryState>();
        state.set_confirm_index(-1);
        if state.get_scanning() {
            return None;
        }
        let index = usize::try_from(index).ok()?;
        let mut roots = self.roots.borrow().clone();
        if index >= roots.len() {
            return None;
        }
        let root = roots.remove(index);
        let gone = prefixes(&root);
        // Primero los temas: si algo falla, la raíz sigue y se puede reintentar.
        let result = purge(&self.db, |p| gone.iter().any(|g| p.starts_with(g)))
            .and_then(|_| self.db.put_library_roots(&roots));
        if let Err(e) = result {
            eprintln!("AURUM biblioteca: no se pudo quitar la raíz: {e}");
            self.set_notices(vec![Notice::NotRemoved]);
            return None;
        }
        self.set_notices(Vec::new());
        forget_dev(&self.db, &root);
        self.roots.replace(roots);
        self.publish_roots();
        self.reload();
        Some(root)
    }

    /// Vacía la Biblioteca entera. Devuelve si se pudo.
    pub fn clear(self: &Rc<Self>) -> bool {
        let Some(w) = self.window.upgrade() else {
            return false;
        };
        let state = w.global::<LibraryState>();
        state.set_confirm_clear(false);
        if state.get_scanning() {
            return false;
        }
        let result = {
            // Espera a una carga en curso, que todavía puede guardar miniaturas.
            let _guard = self.load_lock.lock().unwrap_or_else(|e| e.into_inner());
            self.db.clear_library()
        };
        if let Err(e) = result {
            eprintln!("AURUM biblioteca: no se pudo vaciar: {e}");
            self.set_notices(vec![Notice::NotCleared]);
            self.reload();
            return false;
        }
        self.set_notices(Vec::new());
        self.roots.borrow_mut().clear();
        self.publish_roots();
        self.reload();
        true
    }

    /// Carpeta del álbum, o None si el id no existe.
    pub fn album_folder(&self, id: i32) -> Option<PathBuf> {
        let index = usize::try_from(id).ok()?;
        self.albums.borrow().get(index).map(|a| a.folder.clone())
    }

    fn rebuild(&self) {
        let cols = self.cols.get();
        let lang = self.lang();
        let filter = self.filter.borrow();
        let albums = self.albums.borrow();
        let covers = self.covers.borrow();
        // El índice se toma antes de filtrar: es el id del álbum.
        let found: Vec<(usize, &Album, &slint::Image)> = albums
            .iter()
            .zip(covers.iter())
            .enumerate()
            .filter(|(_, (a, _))| a.search.contains(filter.as_str()))
            .map(|(id, (a, cover))| (id, a, cover))
            .collect();

        let mut rows = Vec::new();
        for group in found.chunk_by(|a, b| a.1.letter == b.1.letter) {
            rows.push(row(0, group[0].1.letter.to_string(), Vec::new()));
            for chunk in group.chunks(cols) {
                let items = chunk
                    .iter()
                    .map(|&(id, a, cover)| AlbumItem {
                        id: id as i32,
                        name: a.name.as_str().into(),
                        format: match a.format.as_str() {
                            MIXED => i18n::mixed(lang).into(),
                            other => other.into(),
                        },
                        cover: cover.clone(),
                    })
                    .collect();
                rows.push(row(1, String::new(), items));
            }
        }
        rows.push(row(2, String::new(), Vec::new()));

        if let Some(w) = self.window.upgrade() {
            let s = w.global::<LibraryState>();
            s.set_columns(cols as i32);
            s.set_has_albums(!albums.is_empty());
            s.set_empty(self.loaded.get() && found.is_empty());
        }
        self.rows.set_vec(rows);
    }
}

/// Relación de la carpeta elegida con una raíz ya guardada.
#[derive(Debug, PartialEq)]
enum Overlap {
    Same,
    Inside,
    Contains,
}

impl Overlap {
    fn notice(&self) -> Notice {
        match self {
            Overlap::Same => Notice::AlreadyAdded,
            Overlap::Inside => Notice::InsideAnother,
            Overlap::Contains => Notice::ContainsAnother,
        }
    }
}

/// Compara por componentes: /Música2 no está dentro de /Música.
fn overlap(roots: &[PathBuf], candidate: &Path) -> Option<Overlap> {
    roots.iter().find_map(|root| {
        if candidate == root {
            Some(Overlap::Same)
        } else if candidate.starts_with(root) {
            Some(Overlap::Inside)
        } else if root.starts_with(candidate) {
            Some(Overlap::Contains)
        } else {
            None
        }
    })
}

/// Resuelve enlaces simbólicos; si la ruta no está disponible, queda igual.
fn resolved(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// La raíz tal como se guardó y con sus enlaces resueltos.
pub fn prefixes(root: &Path) -> [PathBuf; 2] {
    [root.to_path_buf(), resolved(root)]
}

/// Sin raíces se ve todo.
fn is_visible(path: &Path, roots: &[PathBuf]) -> bool {
    roots.is_empty() || roots.iter().any(|r| path.starts_with(r))
}

fn root_name(root: &Path) -> String {
    // "/" no tiene nombre: se muestra la ruta.
    root.file_name()
        .unwrap_or(root.as_os_str())
        .to_string_lossy()
        .into_owned()
}

/// Motivo para no borrar nada de una raíz, si lo hay. El dev solo no dice
/// nada: cuenta únicamente cuando además no se encontró música.
fn verdict(
    name: &str,
    summary: &ScanSummary,
    saved: Option<u64>,
    current: Option<u64>,
) -> Option<Notice> {
    let moved = matches!((saved, current), (Some(a), Some(b)) if a != b);
    if moved && (summary.failed || summary.found == 0) {
        Some(Notice::DiskMissing(name.to_string()))
    } else if summary.failed {
        Some(Notice::ReadFailed(name.to_string()))
    } else if summary.found == 0 {
        Some(Notice::NoMusic(name.to_string()))
    } else {
        None
    }
}

fn is_missing(path: &Path) -> bool {
    std::fs::metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

/// Fantasma: el archivo no existe y su carpeta existente más cercana, dentro
/// de la raíz, tiene contenido. Vacía puede ser un punto de montaje sin disco.
fn is_ghost(path: &Path, root: &Path) -> bool {
    if !path.starts_with(root) || !is_missing(path) {
        return false;
    }
    let nearest = path
        .ancestors()
        .skip(1)
        .take_while(|dir| dir.starts_with(root))
        .find(|dir| !is_missing(dir));
    nearest.is_some_and(|dir| {
        std::fs::read_dir(dir).is_ok_and(|mut entries| matches!(entries.next(), Some(Ok(_))))
    })
}

/// Borra del índice los temas elegidos y las miniaturas de carpetas sin temas.
fn purge(db: &TrackDatabase, gone: impl Fn(&Path) -> bool) -> anyhow::Result<()> {
    let (removed, kept): (Vec<PathBuf>, Vec<PathBuf>) = db
        .list_all_track_metas()?
        .into_iter()
        .map(|m| m.path)
        .partition(|p| gone(p));
    let alive: HashSet<&Path> = kept.iter().filter_map(|p| p.parent()).collect();
    let empty: HashSet<&Path> = removed
        .iter()
        .filter_map(|p| p.parent())
        .filter(|f| !alive.contains(f))
        .collect();
    db.remove_tracks(&removed)?;
    for folder in empty {
        db.remove_thumb(folder)?;
    }
    db.persist()
}

async fn scan_root(db: Arc<TrackDatabase>, folder: PathBuf) -> ScanSummary {
    // Sin límite: scan usa try_send y no puede perderse el Done.
    let (tx, rx) = async_channel::unbounded();
    start_scan(folder, db, HashSet::new(), tx);
    while let Ok(msg) = rx.recv().await {
        if let ScanMsg::Done(summary) = msg {
            return summary;
        }
    }
    ScanSummary {
        failed: true,
        ..Default::default()
    }
}

fn saved_dev(db: &TrackDatabase, root: &Path) -> Option<u64> {
    let devs = db.get_root_devs().unwrap_or_else(|e| {
        eprintln!("AURUM biblioteca: no se pudieron leer los dispositivos: {e}");
        Vec::new()
    });
    devs.into_iter()
        .find(|(r, _)| r == root)
        .map(|(_, dev)| dev)
}

/// Reemplaza el dev guardado de una raíz; con None lo olvida.
fn store_dev(db: &TrackDatabase, root: &Path, dev: Option<u64>) {
    let result = db.get_root_devs().and_then(|mut devs| {
        devs.retain(|(r, _)| r != root);
        devs.extend(dev.map(|d| (root.to_path_buf(), d)));
        db.put_root_devs(&devs)
    });
    if let Err(e) = result {
        eprintln!("AURUM biblioteca: no se pudo guardar el dispositivo: {e}");
    }
}

fn forget_dev(db: &TrackDatabase, root: &Path) {
    store_dev(db, root, None);
}

/// Escanea una raíz y decide el aviso. El dev se aprende o actualiza solo si
/// se encontró música.
async fn check_root(db: Arc<TrackDatabase>, root: &Path) -> (ScanSummary, Option<Notice>) {
    let saved = saved_dev(&db, root);
    // Se lee antes de escanear: es el del montaje que se va a recorrer.
    let current = std::fs::metadata(root).ok().map(|m| m.dev());
    let summary = scan_root(db.clone(), root.to_path_buf()).await;
    let note = verdict(&root_name(root), &summary, saved, current);
    if note.is_none() && current.is_some() && current != saved {
        store_dev(&db, root, current);
    }
    (summary, note)
}

/// Comprueba los archivos en un hilo aparte para no frenar la interfaz.
async fn clean_ghosts(db: Arc<TrackDatabase>, root: PathBuf) -> anyhow::Result<()> {
    let (tx, rx) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let roots = prefixes(&root);
        let result = purge(&db, |p| roots.iter().any(|r| is_ghost(p, r)));
        let _ = tx.send_blocking(result);
    });
    rx.recv().await?
}

fn row(kind: i32, letter: String, albums: Vec<AlbumItem>) -> AlbumRow {
    AlbumRow {
        kind,
        letter: letter.into(),
        albums: ModelRc::new(VecModel::from(albums)),
    }
}

fn load(db: &TrackDatabase, roots: &[PathBuf]) -> anyhow::Result<Library> {
    let mut metas = db.list_all_track_metas()?;
    let shown: Vec<PathBuf> = roots.iter().flat_map(|r| prefixes(r)).collect();
    metas.retain(|m| is_visible(&m.path, &shown));
    // Un archivo ausente o un disco sin montar solo queda fuera de los GB.
    let bytes = metas
        .iter()
        .filter_map(|m| std::fs::metadata(&m.path).ok())
        .map(|m| m.len())
        .sum();
    let mut albums = group(&metas);
    // En paralelo; cada álbum escribe solo su tapa y el orden no cambia.
    albums.par_iter_mut().for_each(|a| {
        // Una tapa rota deja ese álbum sin imagen y la carga sigue.
        let cover = catch_unwind(AssertUnwindSafe(|| load_cover(db, &a.folder, &a.track)));
        a.cover = cover.unwrap_or(None);
    });
    Ok(Library {
        albums,
        tracks: metas.len(),
        bytes,
    })
}

/// Miniatura guardada, portada embebida o imagen suelta, en ese orden.
fn load_cover(db: &TrackDatabase, folder: &Path, track: &Path) -> Option<Pixels> {
    if let Some(image) = db.get_thumb(folder).ok().flatten().and_then(|b| decode(&b)) {
        return Some(pixels(&shrink(image)));
    }
    let image = db
        .get_cover_art(track)
        .ok()
        .flatten()
        .and_then(|b| decode(&b))
        .or_else(|| folder_image(folder))?;
    let thumb = shrink(image);
    if let Some(jpeg) = encode_jpeg(&thumb) {
        // Si no se puede guardar, se regenera en la próxima carga.
        let _ = db.put_thumb(folder, &jpeg);
    }
    Some(pixels(&thumb))
}

fn decode(bytes: &[u8]) -> Option<DynamicImage> {
    image::load_from_memory(bytes).ok()
}

/// Reduce hasta THUMB_SIDE conservando la proporción; nunca amplía.
fn shrink(image: DynamicImage) -> image::RgbImage {
    if image.width() > THUMB_SIDE || image.height() > THUMB_SIDE {
        image.thumbnail(THUMB_SIDE, THUMB_SIDE).into_rgb8()
    } else {
        image.into_rgb8()
    }
}

fn encode_jpeg(image: &image::RgbImage) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, THUMB_QUALITY)
        .encode_image(image)
        .ok()?;
    Some(out)
}

fn pixels(image: &image::RgbImage) -> Pixels {
    Pixels::clone_from_slice(image.as_raw(), image.width(), image.height())
}

/// Imágenes de la carpeta: primero los nombres conocidos, después por tamaño.
fn image_candidates(folder: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut found: Vec<(usize, Reverse<u64>, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            // AppleDouble de macOS: no son imágenes.
            if path.file_name()?.to_string_lossy().starts_with("._") {
                return None;
            }
            let ext = path.extension()?.to_str()?.to_lowercase();
            if !matches!(ext.as_str(), "jpg" | "jpeg" | "png" | "webp") {
                return None;
            }
            let stem = path.file_stem()?.to_string_lossy().to_lowercase();
            let rank = COVER_NAMES
                .iter()
                .position(|n| *n == stem)
                .unwrap_or(COVER_NAMES.len());
            let size = std::fs::metadata(&path).ok()?.len();
            Some((rank, Reverse(size), path))
        })
        .collect();
    found.sort();
    found.into_iter().map(|(_, _, path)| path).collect()
}

fn folder_image(folder: &Path) -> Option<DynamicImage> {
    image_candidates(folder)
        .iter()
        .find_map(|path| decode(&std::fs::read(path).ok()?))
}

fn group(metas: &[TrackMeta]) -> Vec<Album> {
    // Por carpeta: formatos presentes y un archivo DSD representante.
    let mut folders: HashMap<&Path, (BTreeSet<String>, Option<&Path>, Option<&Path>)> =
        HashMap::new();
    for meta in metas {
        let Some(folder) = meta.path.parent() else {
            continue;
        };
        let label = format_label(&meta.path);
        let (formats, dsd_file, track) = folders.entry(folder).or_default();
        let current = meta.path.as_path();
        *track = Some(track.map_or(current, |p| p.min(current)));
        if label == "DSD" {
            // La menor ruta, para que no dependa del orden de la base.
            let path = meta.path.as_path();
            *dsd_file = Some(dsd_file.map_or(path, |p| p.min(path)));
        }
        formats.insert(label);
    }
    let mut albums: Vec<Album> = folders
        .into_iter()
        .map(|(folder, (mut formats, dsd_file, track))| {
            let mut format = match formats.len() {
                1 => formats.pop_first().unwrap_or_default(),
                _ => MIXED.to_string(),
            };
            if format == "DSD" {
                if let Some(path) = dsd_file {
                    format = read_dsd_label(path).to_string();
                }
            }
            let mut item = album(display_name(folder), format);
            item.folder = folder.to_path_buf();
            item.track = track.map(Path::to_path_buf).unwrap_or_default();
            item
        })
        .collect();
    // "#" primero; a igual clave decide el nombre visible.
    albums.sort_by(|a, b| {
        (a.letter != '#', &a.order, &a.name).cmp(&(b.letter != '#', &b.order, &b.name))
    });
    albums
}

/// Familia del archivo según su extensión; DSF y DFF son "DSD".
fn format_label(path: &Path) -> String {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_uppercase())
        .unwrap_or_default();
    match ext.as_str() {
        "DSF" | "DFF" => "DSD".to_string(),
        _ => ext,
    }
}

/// Lee un solo encabezado. Si falla o entra en pánico, queda "DSD".
fn read_dsd_label(path: &Path) -> &'static str {
    match std::panic::catch_unwind(|| crate::dsd::parse_dsd_header(path)) {
        Ok(Ok(info)) => dsd_label(info.sample_rate),
        _ => "DSD",
    }
}

/// Etiqueta según la tasa nativa en Hz.
fn dsd_label(sample_rate: usize) -> &'static str {
    match sample_rate {
        2_822_400 => "DSD64",
        5_644_800 => "DSD128",
        11_289_600 => "DSD256",
        22_579_200 => "DSD512",
        45_158_400 => "DSD1024",
        _ => "DSD",
    }
}

fn display_name(folder: &Path) -> String {
    let file_name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned());
    let Some(name) = file_name(folder) else {
        return folder.to_string_lossy().into_owned();
    };
    match folder.parent().and_then(file_name) {
        Some(parent) if is_disc(&name) => format!("{parent} / {name}"),
        _ => name,
    }
}

fn is_disc(name: &str) -> bool {
    let lower = name.to_lowercase();
    ["cd", "disco", "disc", "disk"].iter().any(|prefix| {
        lower.strip_prefix(prefix).is_some_and(|rest| {
            let rest = rest.trim_start();
            !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit())
        })
    })
}

fn album(name: String, format: String) -> Album {
    let search = normalize(&name);
    let start = search.find(is_letter);
    let letter = start
        .and_then(|i| search[i..].chars().next())
        .and_then(|c| c.to_uppercase().next())
        .unwrap_or('#');
    let order = sort_key(&search[start.unwrap_or(0)..]);
    Album {
        name,
        search,
        order,
        letter,
        format,
        folder: PathBuf::new(),
        track: PathBuf::new(),
        cover: None,
    }
}

fn is_letter(c: char) -> bool {
    c.is_ascii_lowercase() || c == 'ñ'
}

/// Letras a distancia 2 para dejar a la ñ el hueco entre n y o.
fn sort_key(text: &str) -> Vec<u32> {
    let rank = |c: char| 0x100 + (c as u32 - 'a' as u32) * 2;
    text.chars()
        .map(|c| match c {
            'a'..='z' => rank(c),
            'ñ' => rank('n') + 1,
            c if c < 'a' => c as u32,
            c => 0x10000 + c as u32,
        })
        .collect()
}

/// Minúsculas sin diacríticos latinos, conservando la ñ (NFC y NFD).
fn normalize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars().flat_map(char::to_lowercase) {
        let plain = match c {
            '\u{303}' if out.ends_with('n') => {
                out.pop();
                "ñ"
            }
            '\u{300}'..='\u{36f}' => "",
            'à' | 'á' | 'â' | 'ä' | 'ã' | 'å' | 'ā' | 'ą' => "a",
            'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ę' | 'ě' => "e",
            'ì' | 'í' | 'î' | 'ï' | 'ī' => "i",
            'ò' | 'ó' | 'ô' | 'ö' | 'õ' | 'ø' | 'ō' | 'ő' => "o",
            'ù' | 'ú' | 'û' | 'ü' | 'ū' | 'ű' | 'ů' => "u",
            'ý' | 'ÿ' => "y",
            'ç' | 'č' | 'ć' => "c",
            'š' | 'ś' => "s",
            'ž' | 'ź' | 'ż' => "z",
            'ł' => "l",
            'đ' => "d",
            'ř' => "r",
            'æ' => "ae",
            'œ' => "oe",
            'ß' => "ss",
            other => {
                out.push(other);
                continue;
            }
        };
        out.push_str(plain);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn letter(name: &str) -> char {
        album(name.to_string(), String::new()).letter
    }

    fn order(name: &str) -> Vec<u32> {
        album(name.to_string(), String::new()).order
    }

    #[test]
    fn enie_y_acentos() {
        assert_eq!(normalize("\u{d1}and\u{fa}"), "ñandu");
        assert_eq!(normalize("N\u{303}andu\u{301}"), "ñandu");
        assert_eq!(letter("N\u{303}u"), 'Ñ');
        assert_eq!(letter("A\u{301}gaetis"), 'A');
        assert!(!normalize("Ñandú").contains("nandu"));
        assert!(normalize("Björk").contains("bjork"));
    }

    #[test]
    fn miniatura_sin_ampliar() {
        let big = shrink(DynamicImage::new_rgb8(1000, 500));
        assert_eq!(big.dimensions(), (224, 112));
        assert_eq!(
            shrink(DynamicImage::new_rgb8(100, 80)).dimensions(),
            (100, 80)
        );
        let jpeg = encode_jpeg(&big).unwrap();
        assert_eq!(decode(&jpeg).unwrap().width(), 224);
    }

    #[test]
    fn preferencia_de_tapa() {
        let dir = std::env::temp_dir().join(format!("aurum-tapas-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for (name, size) in [
            ("scan.png", 30),
            ("back.jpg", 90),
            ("Cover.JPG", 1),
            ("._cover.jpg", 99),
        ] {
            std::fs::write(dir.join(name), vec![0u8; size]).unwrap();
        }
        let names: Vec<_> = image_candidates(&dir)
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(names, ["Cover.JPG", "back.jpg", "scan.png"]);
    }

    #[test]
    fn raices_anidadas_y_duplicadas() {
        let roots = [PathBuf::from("/m/Rock"), PathBuf::from("/m/Jazz/Vivo")];
        let check = |p: &str| overlap(&roots, Path::new(p));
        assert_eq!(check("/m/Rock"), Some(Overlap::Same));
        assert_eq!(check("/m/Rock/"), Some(Overlap::Same));
        assert_eq!(check("/m/Rock/Pink Floyd"), Some(Overlap::Inside));
        assert_eq!(check("/m/Jazz"), Some(Overlap::Contains));
        assert_eq!(check("/m"), Some(Overlap::Contains));
        assert_eq!(check("/m/Rock2"), None);
        assert_eq!(check("/m/Jazz/Estudio"), None);
    }

    #[test]
    fn filtro_por_raices() {
        let roots = [PathBuf::from("/m/Rock")];
        assert!(is_visible(Path::new("/m/Jazz/a.flac"), &[]));
        assert!(is_visible(Path::new("/m/Rock/x/a.flac"), &roots));
        assert!(!is_visible(Path::new("/m/Rock2/a.flac"), &roots));
    }

    #[test]
    fn fantasmas_y_discos_ausentes() {
        let root = std::env::temp_dir().join(format!("aurum-fantasmas-{}", std::process::id()));
        std::fs::create_dir_all(root.join("disco")).unwrap();
        std::fs::write(root.join("hay.flac"), b"").unwrap();
        assert!(is_ghost(&root.join("borrado.flac"), &root));
        assert!(is_ghost(&root.join("Album/borrado.flac"), &root));
        assert!(!is_ghost(&root.join("hay.flac"), &root));
        // Punto de montaje vacío y raíz ausente: se conserva.
        assert!(!is_ghost(&root.join("disco/Album/a.flac"), &root));
        let absent = root.join("no-esta");
        assert!(!is_ghost(&absent.join("a.flac"), &absent));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn no_borra_sin_lectura_o_sin_musica() {
        let failed = ScanSummary {
            failed: true,
            ..Default::default()
        };
        assert!(verdict("x", &failed, None, None).is_some());
        assert!(verdict("x", &ScanSummary::default(), None, None).is_some());
        let music = ScanSummary {
            found: 1,
            ..Default::default()
        };
        assert!(verdict("x", &music, None, None).is_none());
    }

    #[test]
    fn disco_desconectado_solo_con_dev_distinto_y_sin_musica() {
        let failed = ScanSummary {
            failed: true,
            ..Default::default()
        };
        let empty = ScanSummary::default();
        let music = ScanSummary {
            found: 1,
            ..Default::default()
        };
        let says_disk = |s: &ScanSummary, saved, current| {
            matches!(
                verdict("x", s, saved, current),
                Some(Notice::DiskMissing(_))
            )
        };
        assert!(says_disk(&empty, Some(1), Some(2)));
        assert!(says_disk(&failed, Some(1), Some(2)));
        assert!(!says_disk(&empty, Some(1), Some(1)));
        // Raíz vieja sin dev, o carpeta que ya no está: aviso de siempre.
        assert!(!says_disk(&empty, None, Some(2)));
        assert!(!says_disk(&failed, Some(1), None));
        assert!(verdict("x", &music, Some(1), Some(2)).is_none());
    }

    #[test]
    fn etiquetas_dsd() {
        assert_eq!(dsd_label(2_822_400), "DSD64");
        assert_eq!(dsd_label(5_644_800), "DSD128");
        assert_eq!(dsd_label(11_289_600), "DSD256");
        assert_eq!(dsd_label(22_579_200), "DSD512");
        assert_eq!(dsd_label(45_158_400), "DSD1024");
        assert_eq!(dsd_label(3_072_000), "DSD");
        assert_eq!(dsd_label(48_000), "DSD");
    }

    #[test]
    fn secciones() {
        assert_eq!(letter("(1994) Dummy"), 'D');
        assert_eq!(letter("1999 (2)"), '#');
        assert_eq!(letter("Šárka"), 'S');
    }

    #[test]
    fn orden_n_enie_o() {
        assert!(order("n") < order("ñ") && order("ñ") < order("o"));
        assert!(order("canz") < order("caña") && order("caña") < order("cao"));
    }
}
