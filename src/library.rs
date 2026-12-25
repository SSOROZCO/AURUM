//! Vista Biblioteca: una carpeta de la base es un álbum.
use crate::db::{TrackDatabase, TrackMeta};
use crate::{AlbumItem, AlbumRow, AppWindow, LibraryState};
use slint::{ComponentHandle, ModelRc, Timer, TimerMode, VecModel};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

const DEBOUNCE: Duration = Duration::from_millis(120);

struct Album {
    name: String,
    search: String,
    order: Vec<u32>,
    letter: char,
    format: String,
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
    loaded: Cell<bool>,
    generation: Cell<u64>,
    filter: RefCell<String>,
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

        let this = Rc::new(Self {
            window: window.as_weak(),
            db,
            albums: RefCell::default(),
            loaded: Cell::new(false),
            generation: Cell::new(0),
            filter: RefCell::default(),
            cols: Cell::new(5),
            rows,
            search_timer: Timer::default(),
            resize_timer: Timer::default(),
        });
        this.reload();

        let c = this.clone();
        state.on_filter_changed(move |text| {
            let inner = c.clone();
            let text = normalize(&text);
            c.search_timer.start(TimerMode::SingleShot, DEBOUNCE, move || {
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
            c.resize_timer.start(TimerMode::SingleShot, DEBOUNCE, move || {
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
        std::thread::spawn(move || {
            let _ = tx.send_blocking(load(&db));
        });
        let this = self.clone();
        let task = slint::spawn_local(async move {
            let Ok(result) = rx.recv().await else { return };
            // Comprobación en el hilo de la UI, justo antes de aplicar.
            if generation != this.generation.get() {
                return;
            }
            match result {
                Ok(library) => {
                    this.apply(library);
                    eprintln!("AURUM biblioteca: carga completa en {} ms", started.elapsed().as_millis());
                }
                Err(e) => eprintln!("AURUM biblioteca: no se pudo leer la base: {e}"),
            }
        });
        if let Err(e) = task {
            eprintln!("AURUM biblioteca: no se pudo programar la carga: {e}");
        }
    }

    fn apply(&self, library: Library) {
        if let Some(w) = self.window.upgrade() {
            let stats = format!(
                "{} álbumes, {} temas, {:.1} GB",
                library.albums.len(),
                library.tracks,
                library.bytes as f64 / 1e9
            );
            w.global::<LibraryState>().set_stats(stats.into());
        }
        self.albums.replace(library.albums);
        self.loaded.set(true);
        self.rebuild();
    }

    fn rebuild(&self) {
        let cols = self.cols.get();
        let filter = self.filter.borrow();
        let albums = self.albums.borrow();
        let found: Vec<&Album> = albums.iter().filter(|a| a.search.contains(filter.as_str())).collect();

        let mut rows = Vec::new();
        for group in found.chunk_by(|a, b| a.letter == b.letter) {
            rows.push(row(0, group[0].letter.to_string(), Vec::new()));
            for chunk in group.chunks(cols) {
                let items = chunk
                    .iter()
                    .map(|a| AlbumItem { name: a.name.as_str().into(), format: a.format.as_str().into() })
                    .collect();
                rows.push(row(1, String::new(), items));
            }
        }
        rows.push(row(2, String::new(), Vec::new()));

        if let Some(w) = self.window.upgrade() {
            let s = w.global::<LibraryState>();
            s.set_columns(cols as i32);
            s.set_empty(self.loaded.get() && found.is_empty());
        }
        self.rows.set_vec(rows);
    }
}

fn row(kind: i32, letter: String, albums: Vec<AlbumItem>) -> AlbumRow {
    AlbumRow { kind, letter: letter.into(), albums: ModelRc::new(VecModel::from(albums)) }
}

fn load(db: &TrackDatabase) -> anyhow::Result<Library> {
    let metas = db.list_all_track_metas()?;
    // Un archivo ausente o un disco sin montar solo queda fuera de los GB.
    let bytes = metas
        .iter()
        .filter_map(|m| std::fs::metadata(&m.path).ok())
        .map(|m| m.len())
        .sum();
    Ok(Library { albums: group(&metas), tracks: metas.len(), bytes })
}

fn group(metas: &[TrackMeta]) -> Vec<Album> {
    // Por carpeta: formatos presentes y un archivo DSD representante.
    let mut folders: HashMap<&Path, (BTreeSet<String>, Option<&Path>)> = HashMap::new();
    for meta in metas {
        let Some(folder) = meta.path.parent() else { continue };
        let label = format_label(&meta.path);
        let (formats, dsd_file) = folders.entry(folder).or_default();
        if label == "DSD" {
            // La menor ruta, para que no dependa del orden de la base.
            let path = meta.path.as_path();
            *dsd_file = Some(dsd_file.map_or(path, |p| p.min(path)));
        }
        formats.insert(label);
    }
    let mut albums: Vec<Album> = folders
        .into_iter()
        .map(|(folder, (mut formats, dsd_file))| {
            let mut format = match formats.len() {
                1 => formats.pop_first().unwrap_or_default(),
                _ => "MIXTO".to_string(),
            };
            if format == "DSD" {
                if let Some(path) = dsd_file {
                    format = read_dsd_label(path).to_string();
                }
            }
            album(display_name(folder), format)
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
    let ext = path.extension().map(|e| e.to_string_lossy().to_uppercase()).unwrap_or_default();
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
        _ => "DSD",
    }
}

fn display_name(folder: &Path) -> String {
    let file_name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().into_owned());
    let Some(name) = file_name(folder) else { return folder.to_string_lossy().into_owned() };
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
    Album { name, search, order, letter, format }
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
    fn etiquetas_dsd() {
        assert_eq!(dsd_label(2_822_400), "DSD64");
        assert_eq!(dsd_label(5_644_800), "DSD128");
        assert_eq!(dsd_label(11_289_600), "DSD256");
        assert_eq!(dsd_label(22_579_200), "DSD512");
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
