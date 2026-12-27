// src/player.rs
//! La costura entre la app y el audio. Sin `AURUM_ENGINE=1` es rodio tal cual;
//! con la variable, un hilo dueño de la `Session` y no se abre nada de rodio.
//!
//! `load` en el motor nuevo no abre nada: el tema queda armado hasta `play`.
//! Así restaurar el estado al arrancar no suena ni toma el dispositivo.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::panel::{self, Panel, Report};
use crate::session::State;

enum Cmd {
    Load { path: PathBuf, at: f64, volume: f32 },
    Pause,
    Resume,
    Stop,
    Seek(f64),
    Volume(f32),
    Quit,
}

#[derive(Clone, Copy, Default)]
struct Status {
    /// Último comando atendido.
    seq: u64,
    state: State,
    position: f64,
}

/// El veredicto publicado y hasta qué comando contempla.
#[derive(Default)]
struct Published {
    seq: u64,
    report: Option<Report>,
}

/// Mientras el hilo no atendió lo último, vale lo que se le pidió.
fn view(seen: Status, sent: u64, wanted: (State, f64)) -> (State, f64) {
    if seen.seq < sent { wanted } else { (seen.state, seen.position) }
}

pub struct Remote {
    commands: Sender<(u64, Cmd)>,
    status: Arc<Mutex<Status>>,
    thread: RefCell<Option<JoinHandle<()>>>,
    published: Arc<Mutex<Published>>,
    /// Último pedido de abrir o de stop: lo publicado antes ya no vale.
    fresh: Cell<u64>,
    stopping: Cell<bool>,
    /// Tema armado y sin abrir, con su posición en segundos.
    armed: RefCell<Option<(PathBuf, f64)>>,
    sent: Cell<u64>,
    wanted: Cell<(State, f64)>,
    volume: Cell<f32>,
}

impl Remote {
    pub fn spawn(profiles: PathBuf, dsd_rate: u32) -> Self {
        let (commands, orders) = channel();
        let status = Arc::new(Mutex::new(Status::default()));
        let shared = Arc::clone(&status);
        let published = Arc::new(Mutex::new(Published::default()));
        let screen = Arc::clone(&published);
        let thread =
            std::thread::spawn(move || run(orders, shared, screen, profiles, dsd_rate));
        Self {
            commands,
            status,
            thread: RefCell::new(Some(thread)),
            published,
            fresh: Cell::new(0),
            stopping: Cell::new(false),
            armed: RefCell::new(None),
            sent: Cell::new(0),
            wanted: Cell::new((State::Idle, 0.0)),
            volume: Cell::new(1.0),
        }
    }

    fn now(&self) -> (State, f64) {
        if let Some((_, at)) = &*self.armed.borrow() {
            return (State::Paused, *at);
        }
        let seen = *self.status.lock().unwrap_or_else(PoisonError::into_inner);
        view(seen, self.sent.get(), self.wanted.get())
    }

    fn send(&self, command: Cmd, wanted: (State, f64)) {
        self.sent.set(self.sent.get() + 1);
        self.wanted.set(wanted);
        if self.commands.send((self.sent.get(), command)).is_err() {
            eprintln!("motor: el hilo de audio murió; reiniciá AURUM");
        }
    }

    pub fn load(&self, path: &Path) {
        *self.armed.borrow_mut() = Some((path.to_path_buf(), 0.0));
    }

    fn play(&self) {
        let armed = self.armed.borrow_mut().take();
        match armed {
            Some((path, at)) => {
                let volume = self.volume.get();
                self.send(Cmd::Load { path, at, volume }, (State::Playing, at));
                self.fresh.set(self.sent.get());
                self.stopping.set(false);
            }
            None => self.send(Cmd::Resume, (State::Playing, self.now().1)),
        }
    }

    fn pause(&self) {
        if self.armed.borrow().is_none() {
            let (state, at) = self.now();
            if state == State::Playing {
                self.send(Cmd::Pause, (State::Paused, at));
            }
        }
    }

    pub fn stop(&self) {
        self.armed.borrow_mut().take();
        self.send(Cmd::Stop, (State::Idle, 0.0));
        self.fresh.set(self.sent.get());
        self.stopping.set(true);
    }

    fn seek(&self, seconds: f64) {
        if let Some((_, at)) = &mut *self.armed.borrow_mut() {
            *at = seconds;
            return;
        }
        let state = self.now().0;
        self.send(Cmd::Seek(seconds), (state, seconds));
    }

    fn set_volume(&self, volume: f32) {
        self.volume.set(volume);
        // No cambia el estado: no mueve la secuencia.
        let _ = self.commands.send((self.sent.get(), Cmd::Volume(volume)));
    }

    fn panel(&self) -> Panel {
        let published = self.published.lock().unwrap_or_else(PoisonError::into_inner);
        panel::choose(
            self.armed.borrow().is_some(),
            published.seq < self.fresh.get(),
            self.stopping.get(),
            published.report.as_ref(),
        )
    }

    fn shutdown(&self) {
        let _ = self.commands.send((self.sent.get(), Cmd::Quit));
        if let Some(thread) = self.thread.borrow_mut().take()
            && thread.join().is_err()
        {
            eprintln!("motor: el hilo de audio terminó con pánico");
        }
    }
}

/// Lo que `app.rs` usa de la salida de audio.
pub enum Output {
    Rodio(Rc<rodio::Player>),
    Engine(Remote),
}

impl Output {
    pub fn engine(&self) -> Option<&Remote> {
        match self {
            Self::Engine(remote) => Some(remote),
            Self::Rodio(_) => None,
        }
    }

    pub fn append<S: rodio::Source + Send + 'static>(&self, source: S) {
        if let Self::Rodio(player) = self {
            player.append(source);
        }
    }

    pub fn clear(&self) {
        if let Self::Rodio(player) = self {
            player.clear();
        }
    }

    pub fn stop(&self) {
        match self {
            Self::Rodio(player) => player.stop(),
            Self::Engine(remote) => remote.stop(),
        }
    }

    pub fn play(&self) {
        match self {
            Self::Rodio(player) => player.play(),
            Self::Engine(remote) => remote.play(),
        }
    }

    pub fn pause(&self) {
        match self {
            Self::Rodio(player) => player.pause(),
            Self::Engine(remote) => remote.pause(),
        }
    }

    pub fn is_paused(&self) -> bool {
        match self {
            Self::Rodio(player) => player.is_paused(),
            Self::Engine(remote) => {
                matches!(remote.now().0, State::Paused | State::Idle | State::Failed)
            }
        }
    }

    /// En el motor, un tema fallido cuenta como vacío y en pausa: no avanza
    /// solo al siguiente.
    pub fn empty(&self) -> bool {
        match self {
            Self::Rodio(player) => player.empty(),
            Self::Engine(remote) => {
                matches!(remote.now().0, State::Ended | State::Idle | State::Failed)
            }
        }
    }

    pub fn get_pos(&self) -> Duration {
        match self {
            Self::Rodio(player) => player.get_pos(),
            Self::Engine(remote) => Duration::from_secs_f64(remote.now().1.max(0.0)),
        }
    }

    pub fn try_seek(&self, to: Duration) -> Result<(), String> {
        match self {
            Self::Rodio(player) => player.try_seek(to).map_err(|e| e.to_string()),
            Self::Engine(remote) => {
                remote.seek(to.as_secs_f64());
                Ok(())
            }
        }
    }

    pub fn set_volume(&self, volume: f32) {
        match self {
            Self::Rodio(player) => player.set_volume(volume),
            Self::Engine(remote) => remote.set_volume(volume),
        }
    }

    /// Con rodio no se mide: no se muestra nada.
    pub fn panel(&self) -> Panel {
        match self {
            Self::Rodio(_) => Panel::Hidden,
            Self::Engine(remote) => remote.panel(),
        }
    }

    /// En pausa con el dispositivo abierto.
    pub fn holds_device(&self) -> bool {
        match self {
            Self::Rodio(_) => false,
            Self::Engine(remote) => {
                remote.now().0 == State::Paused && matches!(remote.panel(), Panel::Report(_))
            }
        }
    }

    /// Al cerrar: espera a que el hilo suelte el dispositivo.
    pub fn shutdown(&self) {
        if let Self::Engine(remote) = self {
            remote.shutdown();
        }
    }
}

/// La misma ganancia lineal que rodio, en dB.
fn decibels(volume: f32) -> f64 {
    if volume <= 0.0 { f64::NEG_INFINITY } else { 20.0 * f64::from(volume).log10() }
}

/// `(id de tarjeta, es USB, tiene nodo)`. Sin pedido: el primer USB con nodo,
/// y si no, el primero con nodo.
fn choose(cards: &[(&str, bool, bool)], wanted: Option<&str>) -> Option<usize> {
    if let Some(wanted) = wanted {
        return cards.iter().position(|c| c.0 == wanted);
    }
    cards
        .iter()
        .position(|c| c.1 && c.2)
        .or_else(|| cards.iter().position(|c| c.2))
}

#[cfg(not(target_os = "linux"))]
fn run(
    _: Receiver<(u64, Cmd)>,
    _: Arc<Mutex<Status>>,
    _: Arc<Mutex<Published>>,
    _: PathBuf,
    _: u32,
) {
    eprintln!("motor: solo existe en Linux");
}

#[cfg(target_os = "linux")]
use linux::run;

#[cfg(target_os = "linux")]
mod linux {
    use std::sync::mpsc::RecvTimeoutError;
    use std::time::Instant;

    use rodio::Source as _;

    use super::*;
    use crate::alsa_sink::AlsaSink;
    use crate::decode::{DecodeError, TrackDecoder};
    use crate::dsd::{DsdStream, parse_dsd_header};
    use crate::engine::Engine;
    use crate::hal::{Caps, DevicePath, DspState, Intent, Policy};
    use crate::verdict::Lang;
    use crate::packer::SourceBlock;
    use crate::profile::ProfileStore;
    use crate::registry::{Registry, route};
    use crate::server_sink::ServerSink;
    use crate::session::{CHUNK, Event, Session, Source, Step};
    use crate::verdict::SourceDepth;

    /// Si nadie pide el siguiente tras el fin natural, se suelta igual.
    const RELEASE_AFTER_END: Duration = Duration::from_secs(3);
    /// Ruta que no se puede medir: sin nodo fijado no se sabe adónde va.
    const UNMEASURED: &str = "sin-medicion";

    /// CRIBA como origen de la sesión: DSD convertido a PCM.
    struct Dsd {
        stream: DsdStream,
        block: Vec<f32>,
        native: u32,
        rate: u32,
        total: u64,
    }

    impl Dsd {
        fn open(path: &Path, out_rate: u32) -> std::io::Result<Self> {
            let native = parse_dsd_header(path)?.sample_rate as u32;
            let stream = DsdStream::open(path, out_rate)?;
            let rate = stream.sample_rate().get();
            let seconds = stream.total_duration().unwrap_or_default().as_secs_f64();
            Ok(Self {
                stream,
                block: Vec::with_capacity(CHUNK * 2),
                native,
                rate,
                total: (seconds * f64::from(rate)) as u64,
            })
        }
    }

    impl Source for Dsd {
        fn intent(&self) -> Intent {
            Intent {
                channels: 2,
                file_rate: self.rate,
                dsd_rate: Some(self.native),
                depth: SourceDepth::Float(32),
                lossy: false,
            }
        }
        fn total_frames(&self) -> Option<u64> {
            Some(self.total)
        }
        fn next_block(&mut self) -> Result<Option<SourceBlock<'_>>, DecodeError> {
            self.block.clear();
            self.block.extend(self.stream.by_ref().take(CHUNK * 2));
            self.block.truncate(self.block.len() / 2 * 2);
            Ok((!self.block.is_empty()).then_some(SourceBlock::F32(&self.block)))
        }
        fn seek(&mut self, frame: u64) -> Result<u64, DecodeError> {
            let to = Duration::from_secs_f64(frame as f64 / f64::from(self.rate));
            self.stream
                .try_seek(to)
                .map_err(|e| DecodeError::Corrupt(e.to_string()))?;
            Ok(frame)
        }
    }

    struct Worker {
        registry: Registry,
        store: Option<ProfileStore>,
        /// La sesión y para qué dispositivo y nodo se armó.
        session: Option<(DevicePath, Option<String>, Session)>,
        dsd_rate: u32,
        /// Tasa de los cuadros del tema actual.
        rate: u32,
        volume: f32,
        /// Lo que va a la pantalla.
        report: Option<Report>,
        /// Hubo un comando: el veredicto se pide sin esperar el segundo.
        dirty: bool,
        ended: Option<Instant>,
    }

    impl Worker {
        fn load(&mut self, path: &Path, at: f64) {
            if self.registry.cards_changed() || self.session.is_none() {
                self.registry.refresh();
            }
            let wanted = std::env::var("AURUM_DEVICE").ok();
            let entries = self.registry.devices();
            let cards: Vec<_> = entries
                .iter()
                .map(|e| {
                    let ident = &e.output.ident;
                    (ident.card_id.as_str(), ident.usbid.is_some(), e.node.name().is_some())
                })
                .collect();
            let chosen = choose(&cards, wanted.as_deref()).map(|i| &entries[i]);

            let dsp = DspState {
                volume_db: decibels(self.volume),
                ..DspState::default()
            };
            let mut policy = Policy { dsp, exclusive: false };
            let mut caps = Caps {
                formats: Vec::new(),
                max_channels: 0,
                native_dsd: false,
                degraded_dsd_rates: Vec::new(),
                momentary_available: false,
            };
            let mut hw = DevicePath(UNMEASURED.into());
            let mut node = None;
            match chosen {
                Some(entry) => {
                    hw = entry.output.path.clone();
                    node = entry.node.name().map(str::to_string);
                    if let Some(store) = &self.store {
                        let found = route(store, entry, policy.dsp.clone())
                            .and_then(|r| Ok((r, store.load_for(&entry.output.ident)?.0)));
                        match found {
                            Ok((route, profile)) => {
                                eprintln!("motor: identidad {:?}", route.identity);
                                policy = route.policy;
                                if let Some(known) = entry.output.caps(&profile) {
                                    caps = known;
                                }
                            }
                            Err(e) => eprintln!("motor: sin perfil, va compartido: {e}"),
                        }
                    }
                }
                None => eprintln!("motor: no hay dispositivo elegible (AURUM_DEVICE={wanted:?})"),
            }

            let same = matches!(&self.session, Some((h, n, _)) if *h == hw && *n == node);
            if !same {
                // Primero se suelta el anterior.
                self.session = None;
                let measured = if node.is_some() { hw.clone() } else { DevicePath(UNMEASURED.into()) };
                eprintln!(
                    "motor: dispositivo {} nodo {node:?} exclusivo {}",
                    hw.0, policy.exclusive
                );
                let engine = Engine::new(
                    Box::new(AlsaSink::new(hw.clone())),
                    Box::new(ServerSink::new(measured, node.clone())),
                );
                self.session = Some((hw, node, Session::new(engine)));
            }
            let Some((_, _, session)) = &mut self.session else { return };

            let dsd = path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("dsf") || e.eq_ignore_ascii_case("dff"));
            let played = if dsd {
                match Dsd::open(path, self.dsd_rate) {
                    Ok(source) => {
                        self.rate = source.rate;
                        eprintln!(
                            "motor: DSD {} Hz convertido a PCM {} Hz por CRIBA",
                            source.native, source.rate
                        );
                        session.play_source(source, &caps, &policy)
                    }
                    Err(e) => {
                        session.stop();
                        eprintln!("motor: no se pudo abrir {}: {e}", path.display());
                        return;
                    }
                }
            } else {
                match TrackDecoder::open(path) {
                    Ok(source) => {
                        self.rate = source.intent().file_rate;
                        session.play_source(source, &caps, &policy)
                    }
                    Err(e) => {
                        session.stop();
                        eprintln!("motor: no se pudo abrir {}: {e:?}", path.display());
                        return;
                    }
                }
            };
            if let Err(e) = played {
                eprintln!("motor: no suena {}: {e:?}", path.display());
            } else if at > 0.0 {
                self.seek(at);
            }
        }

        fn seek(&mut self, seconds: f64) {
            let Some((_, _, session)) = &mut self.session else { return };
            let frame = (seconds * f64::from(self.rate)) as u64;
            let frame = session.duration().map_or(frame, |total| frame.min(total));
            if let Err(e) = session.seek(frame) {
                eprintln!("motor: no se pudo saltar: {e:?}");
            }
        }

        fn handle(&mut self, command: Cmd) -> bool {
            self.dirty = true;
            match command {
                Cmd::Quit => return false,
                Cmd::Load { path, at, volume } => {
                    self.ended = None;
                    self.volume = volume;
                    self.load(&path, at);
                }
                Cmd::Seek(seconds) => {
                    self.ended = None;
                    self.seek(seconds);
                }
                Cmd::Volume(volume) => {
                    self.volume = volume;
                    if let Some((_, _, session)) = &mut self.session {
                        session.set_volume(decibels(volume));
                    }
                }
                Cmd::Pause => {
                    // Una segunda orden de pausa no hace ni dice nada.
                    if let Some((_, _, session)) = &mut self.session
                        && session.state() != State::Paused
                    {
                        match session.pause() {
                            Ok(()) => eprintln!("motor: en pausa, el dispositivo sigue tomado"),
                            Err(e) => eprintln!("motor: no se pudo pausar: {e:?}"),
                        }
                    }
                }
                Cmd::Resume => {
                    if let Some((_, _, session)) = &mut self.session {
                        match session.resume() {
                            Ok(()) => eprintln!("motor: sigue"),
                            Err(e) => eprintln!("motor: no se pudo seguir: {e:?}"),
                        }
                    }
                }
                Cmd::Stop => {
                    self.ended = None;
                    if let Some((_, _, session)) = &mut self.session {
                        session.stop();
                    }
                }
            }
            true
        }

        /// Eventos, veredicto al log y liberación tras el fin.
        fn observe(&mut self, tick: bool) {
            let Some((_, _, session)) = &mut self.session else {
                self.report = None;
                return;
            };
            let mut dirty = std::mem::take(&mut self.dirty);
            for event in session.take_events() {
                dirty = true;
                eprintln!("motor: {event:?}");
                match event {
                    Event::NaturalEnd => {
                        self.ended = Some(Instant::now());
                        eprintln!("motor: {:?}", session.stats());
                    }
                    Event::Started(_) => {
                        if let Some(fallback) = session.resample_fallback() {
                            eprintln!("motor: {}", fallback.describe(Lang::Es));
                        }
                    }
                    // La tarjeta pudo irse: la próxima carga vuelve a mirar.
                    Event::Failed(_) => self.registry.refresh(),
                    Event::Stopped => {}
                }
            }
            // El veredicto alimenta al testigo: se pide aunque no cambie.
            if self.ended.is_some_and(|t| t.elapsed() > RELEASE_AFTER_END) {
                self.ended = None;
                session.stop();
            }
            if session.state() == State::Idle {
                self.report = None;
            } else if tick || dirty {
                let verdict = session.verdict();
                if self.report.as_ref().map(|r| &r.verdict) != Some(&verdict) {
                    eprintln!("motor: veredicto\n{}", verdict.render(Lang::Es));
                }
                self.report = Some(Report {
                    verdict,
                    fallback: session.resample_fallback(),
                });
            }
        }

        fn status(&mut self, seq: u64) -> Status {
            match &mut self.session {
                Some((_, _, session)) => Status {
                    seq,
                    state: session.state(),
                    position: session.position() as f64 / f64::from(self.rate.max(1)),
                },
                None => Status { seq, ..Status::default() },
            }
        }
    }

    pub(super) fn run(
        orders: Receiver<(u64, Cmd)>,
        shared: Arc<Mutex<Status>>,
        screen: Arc<Mutex<Published>>,
        profiles: PathBuf,
        dsd_rate: u32,
    ) {
        let store = ProfileStore::open(&profiles)
            .map_err(|e| eprintln!("motor: sin perfiles, todo va compartido: {e}"))
            .ok();
        let mut worker = Worker {
            registry: Registry::system(),
            store,
            session: None,
            dsd_rate,
            rate: 1,
            volume: 1.0,
            report: None,
            dirty: false,
            ended: None,
        };
        let mut seq = 0;
        let mut wait = Duration::from_millis(50);
        let mut last_tick = Instant::now();
        'run: loop {
            let mut next = match orders.recv_timeout(wait) {
                Ok(order) => Some(order),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            };
            while let Some((number, command)) = next {
                seq = number;
                if !worker.handle(command) {
                    break 'run;
                }
                next = orders.try_recv().ok();
            }
            let step = worker.session.as_mut().map_or(Step::Idle, |s| s.2.step());
            wait = match step {
                Step::Worked => Duration::ZERO,
                Step::Waiting => Duration::from_millis(3),
                Step::Idle => Duration::from_millis(50),
            };
            let tick = last_tick.elapsed() >= Duration::from_secs(1);
            if tick {
                last_tick = Instant::now();
            }
            worker.observe(tick);
            let status = worker.status(seq);
            *shared.lock().unwrap_or_else(PoisonError::into_inner) = status;
            let mut published = screen.lock().unwrap_or_else(PoisonError::into_inner);
            published.seq = seq;
            if published.report != worker.report {
                published.report.clone_from(&worker.report);
            }
        }
        // Al soltar la sesión, el motor libera el dispositivo.
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_request_holds_until_the_thread_answers() {
        let old = Status { seq: 1, state: State::Ended, position: 9.0 };
        assert!(view(old, 2, (State::Playing, 0.0)) == (State::Playing, 0.0));
        assert!(view(old, 1, (State::Playing, 0.0)) == (State::Ended, 9.0));
    }

    #[test]
    fn a_usb_device_with_a_node_is_preferred() {
        let cards = [("PCH", false, true), ("Mudo", true, false), ("Q1", true, true)];
        assert_eq!(choose(&cards, None), Some(2));
        assert_eq!(choose(&cards[..2], None), Some(0));
        assert_eq!(choose(&cards, Some("Mudo")), Some(1));
        assert_eq!(choose(&cards, Some("otra")), None);
    }

    #[test]
    fn volume_keeps_the_linear_gain() {
        assert_eq!(decibels(1.0), 0.0);
        assert!((decibels(0.5) + 6.0206).abs() < 0.001);
        assert_eq!(decibels(0.0), f64::NEG_INFINITY);
    }
}
