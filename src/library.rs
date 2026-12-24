//! Fase 1: vista Biblioteca con datos de prueba (sin escaneo ni fjall).
use crate::{AlbumItem, AlbumRow, AppWindow, LibraryState};
use slint::{ComponentHandle, ModelRc, Timer, TimerMode, VecModel};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

const DEBOUNCE: Duration = Duration::from_millis(120);

struct Album {
    name: String,
    key: String,
    letter: char,
    format: &'static str,
}

pub struct LibraryController {
    window: slint::Weak<AppWindow>,
    albums: Vec<Album>,
    filter: RefCell<String>,
    cols: Cell<usize>,
    rows: Rc<VecModel<AlbumRow>>,
    search_timer: Timer,
    resize_timer: Timer,
}

impl LibraryController {
    pub fn new(window: &AppWindow) -> Rc<Self> {
        let (albums, tracks, mb) = mock();
        let rows = Rc::new(VecModel::<AlbumRow>::default());
        let state = window.global::<LibraryState>();
        state.set_rows(ModelRc::from(rows.clone()));
        state.set_stats(
            format!("{} álbumes, {} temas, {} GB", albums.len(), tracks, mb / 1000).into(),
        );

        let this = Rc::new(Self {
            window: window.as_weak(),
            albums,
            filter: RefCell::default(),
            cols: Cell::new(5),
            rows,
            search_timer: Timer::default(),
            resize_timer: Timer::default(),
        });
        this.rebuild();

        let c = this.clone();
        state.on_filter_changed(move |text| {
            let inner = c.clone();
            let text = text.to_lowercase();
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

    fn rebuild(&self) {
        let cols = self.cols.get();
        let filter = self.filter.borrow();
        let found: Vec<&Album> = self.albums.iter().filter(|a| a.key.contains(filter.as_str())).collect();

        let mut rows = Vec::new();
        for group in found.chunk_by(|a, b| a.letter == b.letter) {
            rows.push(row(0, group[0].letter.to_string(), Vec::new()));
            for chunk in group.chunks(cols) {
                let items = chunk
                    .iter()
                    .map(|a| AlbumItem { name: a.name.as_str().into(), format: a.format.into() })
                    .collect();
                rows.push(row(1, String::new(), items));
            }
        }
        rows.push(row(2, String::new(), Vec::new()));

        if let Some(w) = self.window.upgrade() {
            let s = w.global::<LibraryState>();
            s.set_columns(cols as i32);
            s.set_empty(found.is_empty());
        }
        self.rows.set_vec(rows);
    }
}

fn row(kind: i32, letter: String, albums: Vec<AlbumItem>) -> AlbumRow {
    AlbumRow { kind, letter: letter.into(), albums: ModelRc::new(VecModel::from(albums)) }
}

/// 26 letras x 3 artistas x 18 ediciones = 1404 álbumes ficticios.
fn mock() -> (Vec<Album>, usize, usize) {
    const ARTISTS: &str = "ABBA,Aerosmith,Air;Beck,Björk,Blur;Camel,Can,Cream;Deftones,Dire Straits,Devo;\
Eagles,Editors,Eels;Faithless,Focus,Foals;Gang of Four,Genesis,Gorillaz;Hawkwind,Heart,Hole;\
Incubus,Interpol,INXS;Jamiroquai,Japan,Journey;Kansas,Keane,Kraftwerk;Lamb,Living Colour,Love;\
Madness,Massive Attack,Muse;Nazareth,New Order,Nirvana;Oasis,Opeth,Orbital;Pavement,Pixies,Portishead;\
Q Lazzarus,Queen,Quicksilver;Radiohead,Ramones,Rush;Slint,Soda Stereo,Suede;Tool,Toto,Travis;\
U2,UFO,Ultravox;Van Halen,Vangelis,Verve;Weezer,Wilco,Wire;X Japan,Xiu Xiu,XTC;Yazoo,Yes,Yo La Tengo;\
Zero 7,Zoé,ZZ Top";
    const EDITIONS: [&str; 18] = [
        "Antología", "B-Sides", "Demos", "En vivo", "Acústico", "Remasterizado", "Singles",
        "Rarezas", "Sesiones", "Grandes éxitos", "Edición aniversario", "Mono", "Estéreo",
        "Remixes", "Instrumentales", "BBC", "Vinilo rip", "Caja completa de la gira mundial",
    ];
    // (etiqueta, MB por tema)
    const FORMATS: [(&str, usize); 10] = [
        ("FLAC", 35), ("FLAC", 35), ("FLAC", 35), ("FLAC", 35), ("MP3", 9), ("MP3", 9),
        ("DSD64", 200), ("DSD128", 400), ("DSD512", 1600), ("MIXTO", 120),
    ];

    let (mut albums, mut tracks, mut mb) = (Vec::new(), 0, 0);
    for (letter, group) in ('A'..='Z').zip(ARTISTS.split(';')) {
        let start = albums.len();
        for artist in group.split(',') {
            for edition in EDITIONS {
                let i = albums.len();
                let (format, size) = FORMATS[(i * 7 + i / 10) % FORMATS.len()];
                let name = format!("{artist} - {edition}");
                let n = 8 + i % 9;
                tracks += n;
                mb += n * size;
                albums.push(Album { key: name.to_lowercase(), name, letter, format });
            }
        }
        albums[start..].sort_by(|a, b| a.key.cmp(&b.key));
    }
    (albums, tracks, mb)
}
