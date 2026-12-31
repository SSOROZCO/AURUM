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
use std::time::{Duration, Instant};

use crate::panel::{self, DsdRates, Failed, Panel, Report, Stage};
use crate::selector::{Choice, Devices};
use crate::session::State;
use crate::verdict::{Finding, PathVerdict, Reason, Severity};

enum Cmd {
    Load { path: PathBuf, at: f64, volume: f32 },
    Pause,
    Resume,
    Stop,
    Seek(f64),
    Volume(f32),
    /// Soltar el dispositivo a pedido.
    Release,
    /// Volver a mirar los dispositivos y publicarlos.
    Devices,
    Select { choice: Choice, release: bool },
    Exclusive { choice: Choice, on: bool, release: bool },
    Quit,
}

#[derive(Clone, Copy, Default)]
struct Status {
    /// Último comando atendido.
    seq: u64,
    state: State,
    position: f64,
    /// `hw:` tomado.
    exclusive: bool,
    /// Suena bit-perfect: el volumen no se toca.
    locked: bool,
}

/// El veredicto publicado y hasta qué comando contempla.
#[derive(Default)]
struct Published {
    seq: u64,
    report: Option<Report>,
    /// El tema espera porque otro tiene el DAC.
    busy: bool,
    /// El tema no suena y hay que decirlo.
    failure: Option<Failed>,
    /// Última vuelta del hilo de audio.
    beat: Option<Instant>,
}

/// Sin una vuelta en este tiempo, el hilo está trabado en una llamada.
const STALLED_AFTER: Duration = Duration::from_secs(8);

fn stalled(published: &Published) -> bool {
    published.beat.is_some_and(|b| b.elapsed() > STALLED_AFTER)
}

/// Mientras el hilo no atendió lo último, vale lo que se le pidió.
fn view(seen: Status, sent: u64, wanted: (State, f64)) -> (State, f64) {
    if seen.seq < sent { wanted } else { (seen.state, seen.position) }
}

/// El tema que hay que dejar armado al soltar el dispositivo.
fn rearm(state: State, current: Option<&PathBuf>, at: f64) -> Option<(PathBuf, f64)> {
    match state {
        State::Playing | State::Paused => current.map(|path| (path.clone(), at)),
        _ => None,
    }
}

/// Qué sigue tomado en pausa.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Held {
    #[default]
    No,
    /// `hw:` en exclusiva.
    Device,
    /// Solo el flujo del servidor.
    Stream,
}

fn is_shared(report: &Report) -> bool {
    report.verdict.reasons().contains(&Reason::SharedServer)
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
    /// El tema que se mandó a abrir.
    current: RefCell<Option<PathBuf>>,
    devices: Arc<Mutex<Devices>>,
    /// Se soltó a pedido y el tema sigue armado.
    released: Cell<bool>,
}

impl Remote {
    pub fn spawn(profiles: PathBuf, dsd_rate: u32) -> Self {
        let (commands, orders) = channel();
        let status = Arc::new(Mutex::new(Status::default()));
        let shared = Arc::clone(&status);
        let published = Arc::new(Mutex::new(Published::default()));
        let screen = Arc::clone(&published);
        let devices = Arc::new(Mutex::new(Devices::default()));
        let listed = Arc::clone(&devices);
        let thread = std::thread::spawn(move || {
            run(orders, shared, screen, listed, profiles, dsd_rate)
        });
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
            current: RefCell::new(None),
            devices,
            released: Cell::new(false),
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
        self.released.set(false);
        *self.armed.borrow_mut() = Some((path.to_path_buf(), 0.0));
    }

    fn play(&self) {
        self.released.set(false);
        let armed = self.armed.borrow_mut().take();
        match armed {
            Some((path, at)) => {
                *self.current.borrow_mut() = Some(path.clone());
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
        self.released.set(false);
        self.armed.borrow_mut().take();
        self.current.borrow_mut().take();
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

    /// Suelta `hw:` ya. El tema queda en pausa donde estaba hasta `play`.
    pub fn release_device(&self) {
        self.switch(Cmd::Release, true);
        self.released.set(self.armed.borrow().is_some());
    }

    /// Falso apenas se pide soltar, sin esperar al hilo.
    pub fn holds_exclusive(&self) -> bool {
        !self.stopping.get()
            && self.status.lock().unwrap_or_else(PoisonError::into_inner).exclusive
    }

    pub fn devices(&self) -> Devices {
        self.devices.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub fn refresh_devices(&self) {
        let now = self.now();
        self.send(Cmd::Devices, now);
    }

    /// Con `release` se suelta el dispositivo ya: el tema queda armado en su
    /// posición y espera `play`.
    fn switch(&self, command: Cmd, release: bool) {
        let (state, at) = self.now();
        if release && self.armed.borrow().is_none() {
            let armed = rearm(state, self.current.borrow().as_ref(), at);
            *self.armed.borrow_mut() = armed;
        }
        self.send(command, (state, at));
        if release {
            self.fresh.set(self.sent.get());
            self.stopping.set(true);
        }
    }

    pub fn select(&self, choice: Choice, release: bool) {
        self.switch(Cmd::Select { choice, release }, release);
    }

    pub fn set_exclusive(&self, choice: Choice, on: bool, release: bool) {
        self.switch(Cmd::Exclusive { choice, on, release }, release);
    }

    fn stalled(&self) -> bool {
        stalled(&self.published.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Mientras suena bit-perfect, el volumen se regula en el DAC.
    pub fn volume_locked(&self) -> bool {
        !self.stopping.get()
            && self.armed.borrow().is_none()
            && !self.stalled()
            && self.status.lock().unwrap_or_else(PoisonError::into_inner).locked
    }

    fn set_volume(&self, volume: f32) {
        // Ninguna vía lo mueve con la ruta bloqueada.
        if self.volume_locked() {
            return;
        }
        self.volume.set(volume);
        // No cambia el estado: no mueve la secuencia.
        let _ = self.commands.send((self.sent.get(), Cmd::Volume(volume)));
    }

    fn panel(&self) -> Panel {
        if self.armed.borrow().is_none() && self.stalled() {
            return Panel::Stalled;
        }
        if self.released.get() {
            return Panel::Released;
        }
        let published = self.published.lock().unwrap_or_else(PoisonError::into_inner);
        let stale = published.seq < self.fresh.get();
        if published.busy && !stale && self.armed.borrow().is_none() {
            return Panel::Busy;
        }
        if let Some(failed) = &published.failure
            && !stale
            && self.armed.borrow().is_none()
        {
            return Panel::Failed(failed.clone());
        }
        panel::choose(
            self.armed.borrow().is_some(),
            stale,
            self.stopping.get(),
            published.report.as_ref(),
        )
    }

    fn shutdown(&self) {
        let _ = self.commands.send((self.sent.get(), Cmd::Quit));
        // Un hilo trabado no se espera: cerrar la app lo suelta todo.
        let stalled = self.stalled();
        if let Some(thread) = self.thread.borrow_mut().take()
            && !stalled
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

    /// Qué sigue abierto en pausa.
    pub fn held(&self) -> Held {
        let Self::Engine(remote) = self else { return Held::No };
        match (remote.now().0, remote.panel()) {
            (State::Paused, Panel::Report(report)) if is_shared(&report) => Held::Stream,
            (State::Paused, Panel::Report(_)) => Held::Device,
            _ => Held::No,
        }
    }

    pub fn holds_exclusive(&self) -> bool {
        self.engine().is_some_and(Remote::holds_exclusive)
    }

    pub fn volume_locked(&self) -> bool {
        self.engine().is_some_and(Remote::volume_locked)
    }

    pub fn release_device(&self) {
        if let Self::Engine(remote) = self {
            remote.release_device();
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

type LogKey = (Severity, Vec<(Reason, Option<String>)>, Vec<(Reason, Option<String>)>);

/// Lo que distingue un veredicto de otro para el log. Las cifras del volumen y
/// de lo saturado cambian con cada paso y no cuentan.
fn log_key(verdict: &PathVerdict) -> LogKey {
    fn strip(list: &[Finding]) -> Vec<(Reason, Option<String>)> {
        list.iter()
            .map(|f| {
                let figure = matches!(f.reason, Reason::SoftwareVolume | Reason::VolumeClipped);
                (f.reason, (!figure).then(|| f.detail.clone()).flatten())
            })
            .collect()
    }
    (verdict.severity(), strip(verdict.findings()), strip(verdict.history()))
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
    _: Arc<Mutex<Devices>>,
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

    use rodio::Source as _;

    use super::*;
    use crate::alsa_sink::AlsaSink;
    use crate::decode::{DecodeError, TrackDecoder};
    use crate::dsd::{DsdReader, DsdStream, parse_dsd_header};
    use crate::engine::Engine;
    use crate::hal::{Attempt, Caps, DopRates, DevicePath, DspState, Intent, Policy, RungId};
    use crate::verdict::Lang;
    use crate::engine::is_raw;
    use crate::packer::{SourceBlock, dop_s32_le, dsd_u32_be};
    use crate::verdict::UNITY_TOLERANCE_DB;
    use crate::profile::{DeviceProfile, ProfileStore, Serial, Strength};
    use crate::registry::{Registry, route};
    use crate::selector::{self, Fault, OptIn, Row};
    use crate::server_sink::ServerSink;
    use crate::session::{CHUNK, Event, Session, SessionError, Source, Step};
    use crate::verdict::SourceDepth;

    /// Si nadie pide el siguiente tras el fin natural, se suelta igual.
    const RELEASE_AFTER_END: Duration = Duration::from_secs(3);
    /// Ruta que no se puede medir: sin nodo fijado no se sabe adónde va.
    const UNMEASURED: &str = "sin-medicion";

    /// Los bits DSD sin convertir, en la forma que pide el escalón.
    struct Bits {
        reader: DsdReader,
        rung: RungId,
        words: Vec<i32>,
        /// Cuadro de portadora que sigue: de él sale el marcador DoP.
        frame: u64,
    }

    impl Bits {
        /// Bytes por canal en cada cuadro.
        fn per_frame(&self) -> usize {
            if self.rung == RungId::Native { 4 } else { 2 }
        }
    }

    /// El origen DSD: CRIBA a PCM, o los bits tal cual si ganó nativo o DoP.
    struct Dsd {
        path: PathBuf,
        stream: DsdStream,
        bits: Option<Bits>,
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
                path: path.to_path_buf(),
                stream,
                bits: None,
                block: Vec::with_capacity(CHUNK * 2),
                native,
                rate,
                total: (seconds * f64::from(rate)) as u64,
            })
        }
    }

    impl Source for Dsd {
        fn intent(&self) -> Intent {
            let file_rate = match &self.bits {
                Some(bits) => self.native / (bits.per_frame() as u32 * 8),
                None => self.rate,
            };
            Intent {
                channels: 2,
                file_rate,
                dsd_rate: Some(self.native),
                depth: SourceDepth::Float(32),
                lossy: false,
            }
        }
        fn total_frames(&self) -> Option<u64> {
            Some(match &self.bits {
                Some(bits) => bits.reader.len().div_ceil(bits.per_frame() as u64),
                None => self.total,
            })
        }
        fn adopt(&mut self, attempt: &Attempt) -> Result<(), DecodeError> {
            self.bits = if is_raw(attempt.rung) {
                let reader = DsdReader::open(&self.path)
                    .map_err(|e| DecodeError::Corrupt(e.to_string()))?;
                Some(Bits { reader, rung: attempt.rung, words: Vec::new(), frame: 0 })
            } else {
                None
            };
            Ok(())
        }
        fn next_block(&mut self) -> Result<Option<SourceBlock<'_>>, DecodeError> {
            if let Some(bits) = &mut self.bits {
                let data = bits
                    .reader
                    .read(CHUNK * bits.per_frame())
                    .map_err(|e| DecodeError::Corrupt(e.to_string()))?;
                let channels: Vec<&[u8]> = data.iter().map(Vec::as_slice).collect();
                let msb = bits.reader.msb_first();
                bits.words = if bits.rung == RungId::Native {
                    dsd_u32_be(&channels, msb)
                        .chunks_exact(4)
                        .map(|w| i32::from_ne_bytes([w[0], w[1], w[2], w[3]]))
                        .collect()
                } else {
                    dop_s32_le(&channels, msb, bits.frame)
                };
                bits.frame += (bits.words.len() / 2) as u64;
                return Ok((!bits.words.is_empty()).then_some(SourceBlock::S32(&bits.words)));
            }
            self.block.clear();
            self.block.extend(self.stream.by_ref().take(CHUNK * 2));
            self.block.truncate(self.block.len() / 2 * 2);
            Ok((!self.block.is_empty()).then_some(SourceBlock::F32(&self.block)))
        }
        fn seek(&mut self, frame: u64) -> Result<u64, DecodeError> {
            if let Some(bits) = &mut self.bits {
                bits.reader.seek(frame * bits.per_frame() as u64);
                bits.frame = frame;
                return Ok(frame);
            }
            let to = Duration::from_secs_f64(frame as f64 / f64::from(self.rate));
            self.stream
                .try_seek(to)
                .map_err(|e| DecodeError::Seek(e.to_string()))?;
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
        /// El último veredicto escrito en el log.
        logged: Option<LogKey>,
        /// Hubo un comando: el veredicto se pide sin esperar el segundo.
        dirty: bool,
        ended: Option<Instant>,
        /// Lo elegido en pantalla. `None`: automático.
        wanted: Option<Choice>,
        fault: Option<Fault>,
        /// Hay que publicar la lista.
        relist: bool,
        /// El último tema que se cargó.
        playing: PathBuf,
        /// Tema y segundos que esperan a que el otro suelte el DAC.
        busy: Option<(PathBuf, f64)>,
        /// Por qué no suena el tema y desde dónde lo reintenta `play`.
        failure: Option<(Failed, f64)>,
        /// Del dispositivo con que se armó el tema.
        device_name: Option<String>,
        /// Tasa de bits del tema actual, si es DSD.
        dsd_file: Option<u32>,
        reconfirm: bool,
        /// La carga actual salió bit-perfect con el volumen al máximo.
        locked: bool,
        /// Arma el motor para un dispositivo: el de verdad o el de las pruebas.
        engines: Engines,
    }

    /// Dispositivo `hw:`, dispositivo donde se mide el servidor y nodo.
    type Engines = Box<dyn FnMut(DevicePath, DevicePath, Option<String>) -> Engine>;

    fn real_engine(hw: DevicePath, measured: DevicePath, node: Option<String>) -> Engine {
        Engine::new(Box::new(AlsaSink::new(hw)), Box::new(ServerSink::new(measured, node)))
    }

    /// Se decide al cargar: subir el volumen después no bloquea hasta la
    /// carga siguiente.
    fn locks(rung: Option<RungId>, volume: f32) -> bool {
        matches!(rung, Some(RungId::Native | RungId::Dop | RungId::Exact))
            && decibels(volume).abs() <= UNITY_TOLERANCE_DB
    }

    impl Worker {
        fn rows(&self) -> Vec<Row> {
            let blank = DeviceProfile::default();
            self.registry
                .devices()
                .iter()
                .map(|e| Row {
                    choice: Choice {
                        card_id: e.output.ident.card_id.clone(),
                        device: e.output.device,
                        key: e.output.key().as_str().to_string(),
                    },
                    name: e.output.card_name.clone(),
                    pcm_name: e.output.pcm_name.clone(),
                    node: e.node.name().is_some(),
                    capable: e.output.caps(&blank).is_some(),
                })
                .collect()
        }

        /// La entrada en uso, y si falta la elegida.
        fn current(&self, rows: &[Row]) -> (Option<usize>, bool) {
            if let Some(wanted) = &self.wanted {
                let present: Vec<&Choice> = rows.iter().map(|r| &r.choice).collect();
                let found = selector::find(&present, wanted);
                return (found, found.is_none());
            }
            let env = std::env::var("AURUM_DEVICE").ok();
            let cards: Vec<_> = self
                .registry
                .devices()
                .iter()
                .map(|e| {
                    let ident = &e.output.ident;
                    (ident.card_id.as_str(), ident.usbid.is_some(), e.node.name().is_some())
                })
                .collect();
            (choose(&cards, env.as_deref()), false)
        }

        fn list(&self) -> Devices {
            let rows = self.rows();
            let (current, missing) = self.current(&rows);
            // Leer el perfil puede mudar un registro viejo; no abre ningún PCM.
            let opt_in = current.and_then(|i| {
                let ident = &self.registry.devices()[i].output.ident;
                let (profile, identity) = self
                    .store
                    .as_ref()?
                    .load_for(ident)
                    .map_err(|e| eprintln!("motor: no se pudo leer el perfil: {e}"))
                    .ok()?;
                Some(OptIn {
                    exclusive: profile.exclusive,
                    reconfirm: identity.reconfirm_exclusive,
                    weak: matches!(identity.strength, Strength::Model(_)),
                    unverified: identity.unverified.is_some() || identity.unmigrated.is_some(),
                })
            });
            Devices { rows, current, missing, opt_in, fault: self.fault.clone() }
        }

        /// Suelta el dispositivo ya.
        fn release(&mut self) {
            self.session = None;
            self.report = None;
            self.ended = None;
            self.busy = None;
            self.failure = None;
        }

        /// Sin ruta y sin reintentos: el tema queda en pausa hasta `play`.
        fn hold_busy(&mut self, at: f64) {
            self.release();
            eprintln!("motor: DAC ocupado; en pausa a los {at:.1} s");
            self.busy = Some((self.playing.clone(), at));
        }

        /// El tema no se pudo abrir o dejó de sonar: se declara y queda
        /// esperando `play`. `at` es donde iba.
        fn fail(&mut self, stage: Stage, cause: SessionError, at: f64) {
            let failed = Failed::new(stage, cause);
            let at = failed.retry_at(at);
            self.failure = Some((failed, at));
        }

        fn set_exclusive(&mut self, choice: &Choice, on: bool) {
            // La tarjeta pudo irse después de publicada la lista.
            if self.registry.cards_changed() {
                self.registry.refresh();
            }
            let rows = self.rows();
            let present: Vec<&Choice> = rows.iter().map(|r| &r.choice).collect();
            let Some(i) = selector::find(&present, choice) else {
                eprintln!("motor: no se guardó el opt-in: el dispositivo no está");
                self.fault = Some(Fault::DeviceMissing);
                return;
            };
            let ident = &self.registry.devices()[i].output.ident;
            let Some(store) = &self.store else {
                eprintln!("motor: no se guardó el opt-in: no hay perfiles");
                self.fault = Some(Fault::ProfilesUnavailable);
                return;
            };
            match store.set_exclusive(ident, on) {
                Ok(()) => self.reconfirm = false,
                Err(e) => {
                    eprintln!("motor: no se guardó el opt-in: {e}");
                    self.fault = Some(match ident.serial {
                        Serial::Unreadable(_) => Fault::SerialUnreadable,
                        _ => Fault::Save(e.to_string()),
                    });
                }
            }
        }

        fn load(&mut self, path: &Path, at: f64) {
            self.busy = None;
            self.failure = None;
            self.locked = false;
            self.playing = path.to_path_buf();
            // Después de un fallo no se hereda nada: sinks nuevos.
            if self.session.as_ref().is_some_and(|(_, _, s)| s.state() == State::Failed) {
                self.session = None;
            }
            if self.registry.cards_changed() || self.session.is_none() {
                self.registry.refresh();
            }
            let chosen = self.current(&self.rows()).0.map(|i| &self.registry.devices()[i]);
            self.device_name = chosen.map(|e| e.output.card_name.clone());
            self.reconfirm = false;
            self.relist = true;

            let dsp = DspState {
                volume_db: decibels(self.volume),
                ..DspState::default()
            };
            let mut policy = Policy { dsp, exclusive: false };
            let mut caps = Caps {
                formats: Vec::new(),
                max_channels: 0,
                native_dsd: false,
                native_rates: Vec::new(),
                dop: DopRates::default(),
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
                                self.reconfirm = route.identity.reconfirm_exclusive;
                                policy = route.policy;
                                if let Some(known) = entry.output.caps(&profile) {
                                    caps = known;
                                }
                            }
                            Err(e) => eprintln!("motor: sin perfil, va compartido: {e}"),
                        }
                    }
                }
                None => eprintln!("motor: no hay dispositivo elegible (elegido {:?})", self.wanted),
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
                let engine = (self.engines)(hw.clone(), measured, node.clone());
                self.session = Some((hw, node, Session::new(engine)));
            }
            let Some((_, _, session)) = &mut self.session else { return };

            let dsd = path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("dsf") || e.eq_ignore_ascii_case("dff"));
            self.dsd_file = None;
            let played = if dsd {
                match Dsd::open(path, self.dsd_rate) {
                    Ok(source) => {
                        let (native, pcm) = (source.native, source.rate);
                        self.rate = pcm;
                        self.dsd_file = Some(native);
                        let played = session.play_source(source, &caps, &policy);
                        match session.attempt().map(|a| (a.rung, a.rate)) {
                            Some((RungId::Native, hz)) => {
                                eprintln!("motor: DSD {native} Hz nativo a {hz} Hz")
                            }
                            Some((RungId::Dop, hz)) => {
                                eprintln!("motor: DSD {native} Hz por DoP a {hz} Hz")
                            }
                            Some(_) => eprintln!(
                                "motor: DSD {native} Hz convertido a PCM {pcm} Hz por CRIBA"
                            ),
                            None => {}
                        }
                        played
                    }
                    Err(e) => {
                        session.stop();
                        eprintln!("motor: no se pudo abrir {}: {e}", path.display());
                        let cause = SessionError::Decode(DecodeError::Open(e.to_string()));
                        self.fail(Stage::Open, cause, at);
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
                        self.fail(Stage::Open, SessionError::Decode(e), at);
                        return;
                    }
                }
            };
            // En nativo y DoP la posición se cuenta en cuadros de portadora.
            if let Some(rate) = session.rate() {
                self.rate = rate;
            }
            self.locked = played.is_ok() && locks(session.attempt().map(|a| a.rung), self.volume);
            if let Err(e) = played {
                eprintln!("motor: no suena {}: {e:?}", path.display());
                if session.dac_busy() {
                    self.hold_busy(at);
                } else {
                    self.fail(Stage::Open, e, at);
                }
            } else if at > 0.0 {
                self.seek(at);
            }
        }

        fn seek(&mut self, seconds: f64) {
            if let Some((_, at)) = &mut self.busy {
                *at = seconds;
                return;
            }
            // Un salto con el tema fallido cambia desde dónde se reintenta.
            if let Some((_, at)) = &mut self.failure {
                *at = seconds;
                return;
            }
            let Some((_, _, session)) = &mut self.session else { return };
            let frame = (seconds * f64::from(self.rate)) as u64;
            let frame = session.duration().map_or(frame, |total| frame.min(total));
            if let Err(e) = session.seek(frame) {
                eprintln!("motor: no se pudo saltar: {e:?}");
                if session.dac_busy() {
                    self.hold_busy(seconds);
                }
            }
        }

        fn volume_locked(&self) -> bool {
            self.locked
                && self.session.as_ref().is_some_and(|(_, _, s)| {
                    s.holds_exclusive() && matches!(s.state(), State::Playing | State::Paused)
                })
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
                    // Con la ruta bloqueada no se aplica: un pedido que llegó
                    // antes de que la pantalla lo supiera vale recién en la
                    // próxima carga. Nunca se sube solo.
                    let locked = self.volume_locked();
                    self.volume = volume;
                    if !locked && let Some((_, _, session)) = &mut self.session {
                        session.set_volume(decibels(volume));
                    }
                }
                Cmd::Pause => {
                    // Una segunda orden de pausa no hace ni dice nada.
                    if let Some((_, _, session)) = &mut self.session
                        && session.state() != State::Paused
                    {
                        let held = if self.report.as_ref().is_some_and(is_shared) {
                            "el flujo sigue abierto"
                        } else {
                            "el dispositivo sigue tomado"
                        };
                        match session.pause() {
                            Ok(()) => eprintln!("motor: en pausa, {held}"),
                            Err(e) => eprintln!("motor: no se pudo pausar: {e:?}"),
                        }
                    }
                }
                Cmd::Resume => {
                    // Con el DAC ocupado, `play` es volver a intentar.
                    if let Some((path, at)) = self.busy.take() {
                        self.load(&path, at);
                    } else if let Some((_, at)) = self.failure.take() {
                        // `play` después de un fallo es volver a intentar.
                        let path = self.playing.clone();
                        self.load(&path, at);
                    } else if let Some((_, _, session)) = &mut self.session {
                        match session.resume() {
                            Ok(()) => eprintln!("motor: sigue"),
                            Err(e) => eprintln!("motor: no se pudo seguir: {e:?}"),
                        }
                    }
                }
                Cmd::Release => {
                    self.release();
                    self.relist = true;
                    eprintln!("motor: dispositivo liberado a pedido");
                }
                Cmd::Devices => {
                    self.fault = None;
                    // Con audio armado no se vuelve a mirar: en exclusiva el
                    // nodo puede no estar publicado.
                    let quiet = self
                        .session
                        .as_ref()
                        .is_none_or(|(_, _, s)| s.state() == State::Idle);
                    if quiet || self.registry.cards_changed() {
                        self.registry.refresh();
                    }
                    self.relist = true;
                }
                Cmd::Select { choice, release } => {
                    if release {
                        self.release();
                    }
                    self.wanted = Some(choice);
                    self.fault = None;
                    self.relist = true;
                }
                Cmd::Exclusive { choice, on, release } => {
                    // Primero se suelta.
                    if release {
                        self.release();
                    }
                    self.fault = None;
                    self.set_exclusive(&choice, on);
                    self.relist = true;
                }
                Cmd::Stop => {
                    self.ended = None;
                    self.busy = None;
                    self.failure = None;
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
                self.logged = None;
                return;
            };
            let mut dirty = std::mem::take(&mut self.dirty);
            let mut broke = None;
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
                    Event::Failed(cause) => {
                        let at = session.position() as f64 / f64::from(self.rate.max(1));
                        broke = Some((cause, at));
                        self.registry.refresh();
                        self.relist = true;
                    }
                    Event::Stopped => {}
                }
            }
            // Si ya se declaró al cargar, ese motivo manda.
            if let Some((cause, at)) = broke
                && session.state() == State::Failed
                && self.failure.is_none()
            {
                let failed = Failed::new(Stage::Playing, cause);
                let at = failed.retry_at(at);
                self.failure = Some((failed, at));
            }
            // El veredicto alimenta al testigo: se pide aunque no cambie.
            if self.ended.is_some_and(|t| t.elapsed() > RELEASE_AFTER_END) {
                self.ended = None;
                session.stop();
            }
            if session.state() == State::Idle {
                self.report = None;
                self.logged = None;
            } else if tick || dirty {
                let verdict = session.verdict();
                let key = log_key(&verdict);
                if self.logged.as_ref() != Some(&key) {
                    eprintln!("motor: veredicto\n{}", verdict.render(Lang::Es));
                    self.logged = Some(key);
                }
                self.report = Some(Report {
                    verdict,
                    fallback: session.resample_fallback(),
                    device: self.device_name.clone(),
                    reconfirm: self.reconfirm,
                    dsd: self.dsd_file.and_then(|file| {
                        let output = session.attempt()?.rate;
                        Some(DsdRates { file, output })
                    }),
                });
            }
        }

        fn status(&mut self, seq: u64) -> Status {
            let locked = self.volume_locked();
            let failed_at = self.failure.as_ref().map(|(_, at)| *at);
            match &mut self.session {
                Some((_, _, session)) => Status {
                    seq,
                    state: failed_at.map_or(session.state(), |_| State::Failed),
                    position: failed_at
                        .unwrap_or_else(|| session.position() as f64 / f64::from(self.rate.max(1))),
                    exclusive: session.holds_exclusive(),
                    locked,
                },
                None => match &self.busy {
                    Some((_, at)) => Status {
                        seq,
                        state: State::Paused,
                        position: *at,
                        exclusive: false,
                        locked: false,
                    },
                    None => Status { seq, ..Status::default() },
                },
            }
        }
    }

    pub(super) fn run(
        orders: Receiver<(u64, Cmd)>,
        shared: Arc<Mutex<Status>>,
        screen: Arc<Mutex<Published>>,
        listed: Arc<Mutex<Devices>>,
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
            logged: None,
            dirty: false,
            ended: None,
            wanted: None,
            fault: None,
            relist: false,
            playing: PathBuf::new(),
            busy: None,
            failure: None,
            device_name: None,
            dsd_file: None,
            reconfirm: false,
            locked: false,
            engines: Box::new(real_engine),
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
            if std::mem::take(&mut worker.relist) {
                let list = worker.list();
                *listed.lock().unwrap_or_else(PoisonError::into_inner) = list;
            }
            let status = worker.status(seq);
            *shared.lock().unwrap_or_else(PoisonError::into_inner) = status;
            let mut published = screen.lock().unwrap_or_else(PoisonError::into_inner);
            published.seq = seq;
            published.beat = Some(Instant::now());
            published.busy = worker.busy.is_some();
            let failure = worker.failure.as_ref().map(|(failed, _)| failed);
            if published.failure.as_ref() != failure {
                published.failure = failure.cloned();
            }
            if published.report != worker.report {
                published.report.clone_from(&worker.report);
            }
        }
        // Al soltar la sesión, el motor libera el dispositivo.
    }

    #[cfg(test)]
    mod worker_tests {
        use super::*;
        use crate::devices::tests::{proc, sys};
        use crate::hal::{
            FakeCaps, FakeSink, Fault as SinkFault, PcmSink, Point, Prepared, Script, SinkError,
            SinkErrorKind, Target, Written,
        };
        use crate::hal::RateSet;
        use crate::packer::SampleBlock;
        use crate::probe::SampleFormat;
        use crate::nodes::DumpSource;

        struct NoNodes;

        impl DumpSource for NoNodes {
            fn dump(&self) -> Result<String, String> {
                Ok("[]".into())
            }
        }

        fn bits_source(tag: &str) -> (Dsd, PathBuf) {
            let mut file = vec![0u8; 92];
            file[0..4].copy_from_slice(b"DSD ");
            file[52..56].copy_from_slice(&2u32.to_le_bytes());
            file[56..60].copy_from_slice(&2_822_400u32.to_le_bytes());
            file[60..64].copy_from_slice(&8u32.to_le_bytes());
            file[64..72].copy_from_slice(&80u64.to_le_bytes()); // 10 bytes por canal
            file[72..76].copy_from_slice(&4096u32.to_le_bytes());
            file.extend(vec![0x55; 8192]);
            let path = std::env::temp_dir().join(format!("aurum-bits-{tag}-{}.dsf", std::process::id()));
            std::fs::write(&path, file).unwrap();
            (Dsd::open(&path, 88_200).unwrap(), path)
        }

        #[test]
        fn a_dsd_source_gives_what_the_winning_rung_asks() {
            let (mut source, path) = bits_source("source");
            let attempt = |rung| Attempt {
                rung,
                target: Target::Server,
                rate: 0,
                format: SampleFormat::S32Le,
                channels: 2,
                resampler: None,
                dsp: DspState::default(),
            };
            let bytes = |b: Option<SourceBlock<'_>>| match b {
                Some(SourceBlock::S32(w)) => SampleBlock::S32(w).to_bytes(),
                _ => Vec::new(),
            };
            source.adopt(&attempt(RungId::Native)).unwrap();
            assert_eq!((source.intent().file_rate, source.total_frames()), (88_200, Some(3)));
            // 10 bytes de música y 2 de silencio; ni un cero.
            assert_eq!(bytes(source.next_block().unwrap()), [0x55; 24]);
            assert!(source.next_block().unwrap().is_none());

            source.adopt(&attempt(RungId::Dop)).unwrap();
            assert_eq!((source.intent().file_rate, source.total_frames()), (176_400, Some(5)));
            assert_eq!(source.seek(3).unwrap(), 3);
            // Cuadro impar: sigue el marcador 0xFA.
            assert_eq!(
                bytes(source.next_block().unwrap())[..12],
                [0, 0x55, 0x55, 0xFA, 0, 0x55, 0x55, 0xFA, 0, 0x55, 0x55, 0x05]
            );

            source.adopt(&attempt(RungId::Shared)).unwrap();
            assert_eq!(source.intent().file_rate, 88_200);
            std::fs::remove_file(path).unwrap();
        }

        /// Sin almacén de perfiles.
        fn worker(tag: &str) -> Worker {
            Worker {
                registry: Registry::new(proc(tag), sys(tag), NoNodes),
                store: None,
                session: None,
                dsd_rate: 48_000,
                rate: 0,
                volume: 1.0,
                report: None,
                logged: None,
                dirty: false,
                ended: None,
                wanted: None,
                fault: None,
                relist: false,
                playing: PathBuf::new(),
                busy: None,
                failure: None,
                device_name: None,
                dsd_file: None,
                reconfirm: false,
                locked: false,
                engines: Box::new(real_engine),
            }
        }

        fn wav(tag: &str) -> PathBuf {
            let data = vec![1u8; 4 * 4_000];
            let mut out = b"RIFF".to_vec();
            out.extend((36 + data.len() as u32).to_le_bytes());
            out.extend(b"WAVEfmt ");
            out.extend(16u32.to_le_bytes());
            out.extend(1u16.to_le_bytes());
            out.extend(2u16.to_le_bytes());
            out.extend(44_100u32.to_le_bytes());
            out.extend(176_400u32.to_le_bytes());
            out.extend(4u16.to_le_bytes());
            out.extend(16u16.to_le_bytes());
            out.extend(b"data");
            out.extend((data.len() as u32).to_le_bytes());
            out.extend(data);
            let path = std::env::temp_dir().join(format!("aurum-fail-{tag}-{}.wav", std::process::id()));
            std::fs::write(&path, out).unwrap();
            path
        }

        /// El primer motor falla al escribir por el servidor, como el DAC que
        /// PipeWire no recuperó; los siguientes andan.
        fn failing_once(tag: &str) -> Worker {
            let mut first = true;
            let mut worker = worker(tag);
            worker.engines = Box::new(move |hw, _, _| {
                let script = if std::mem::take(&mut first) {
                    let error = SinkError::new(SinkErrorKind::OpenFailed);
                    Script::new().push(RungId::Shared, Point::WriteAfter, SinkFault::Fail(error))
                } else {
                    Script::new()
                };
                // El servidor admite lo que se le pida.
                let mut any = FakeCaps::q1(true);
                any.formats = Caps::uniform(
                    &[SampleFormat::S16Le, SampleFormat::S24Le, SampleFormat::S32Le, SampleFormat::Special],
                    &RateSet::discrete(&[44_100, 48_000]),
                );
                let sink = |script| {
                    Box::new(ServerFake(FakeSink::new(hw.clone(), any.clone(), script)))
                };
                Engine::new(sink(Script::new()), sink(script))
            });
            worker
        }

        /// El falso no tiene servidor: se le presenta como exclusivo.
        struct ServerFake(FakeSink);

        impl PcmSink for ServerFake {
            fn device(&self) -> &DevicePath {
                self.0.device()
            }
            fn prepare(&mut self, attempt: &Attempt) -> Result<Prepared, SinkError> {
                let mut attempt = attempt.clone();
                attempt.target = Target::Exclusive(self.0.device().clone());
                self.0.prepare(&attempt)
            }
            fn write(&mut self, block: &SampleBlock<'_>) -> Result<Written, SinkError> {
                self.0.write(block)
            }
            fn momentary_hz(&mut self) -> Option<f64> {
                self.0.momentary_hz()
            }
            fn pause(&mut self) -> Result<(), SinkError> {
                self.0.pause()
            }
            fn resume(&mut self) -> Result<(), SinkError> {
                self.0.resume()
            }
            fn drain(&mut self) -> Result<(), SinkError> {
                self.0.drain()
            }
            fn flush(&mut self) -> Result<(), SinkError> {
                self.0.flush()
            }
            fn pending_frames(&mut self) -> Option<u64> {
                self.0.pending_frames()
            }
            fn stop(&mut self) {
                self.0.stop()
            }
            fn xruns(&self) -> u64 {
                self.0.xruns()
            }
        }

        /// Vueltas del hilo hasta que la sesión cumpla `done`.
        fn pump(worker: &mut Worker, done: impl Fn(State, u64) -> bool) {
            let started = Instant::now();
            while started.elapsed() < Duration::from_secs(5) {
                let session = &mut worker.session.as_mut().unwrap().2;
                session.step();
                if done(session.state(), session.stats().frames_written) {
                    worker.observe(true);
                    return;
                }
                std::thread::yield_now();
            }
            panic!("la sesión no llegó");
        }

        fn shown(worker: &Worker) -> crate::panel::View {
            let panel = crate::panel::choose(false, false, false, worker.report.as_ref());
            crate::panel::view(&panel, crate::i18n::Lang::EsRp)
        }

        #[test]
        fn after_a_sink_failure_the_next_track_starts_clean() {
            let mut worker = failing_once("sequence");
            let path = wav("sequence");
            let load = |path: &Path| Cmd::Load { path: path.into(), at: 0.0, volume: 1.0 };
            worker.handle(load(&path));
            pump(&mut worker, |state, _| state == State::Failed);
            let failed = shown(&worker);
            assert_eq!(failed.level, crate::panel::AMBER);
            assert!(!failed.detail.is_empty());

            worker.handle(load(&path));
            pump(&mut worker, |_, written| written > 0);
            assert!(worker.status(2).state == State::Playing);
            assert_ne!(shown(&worker).level, crate::panel::MEASURING);
            assert_ne!(shown(&worker).detail, failed.detail);
            std::fs::remove_file(path).unwrap();
        }

        #[test]
        fn an_open_failure_is_declared_and_play_retries() {
            let mut worker = worker("missing");
            let good = wav("missing");
            let path = good.with_extension("later.wav");
            worker.handle(Cmd::Load { path: path.clone(), at: 7.0, volume: 1.0 });
            let status = worker.status(1);
            assert!(status.state == State::Failed && status.position == 7.0);
            assert!(worker.failure.is_some());
            // Un salto cambia desde dónde se reintenta, sin borrar el fallo.
            worker.handle(Cmd::Seek(3.0));
            assert!(worker.status(2).position == 3.0);
            // `play` vuelve a intentar el mismo tema: si sigue sin estar, lo
            // vuelve a decir.
            worker.handle(Cmd::Resume);
            assert!(worker.failure.is_some() && worker.playing == path);
            worker.handle(Cmd::Stop);
            assert!(worker.failure.is_none() && worker.status(4).state == State::Idle);
            std::fs::remove_file(good).unwrap();
        }

        #[test]
        fn a_device_failure_keeps_the_place_until_play() {
            let mut worker = failing_once("declared");
            let path = wav("declared");
            worker.handle(Cmd::Load { path: path.clone(), at: 0.0, volume: 1.0 });
            pump(&mut worker, |state, _| state == State::Failed);
            let (failed, _) = worker.failure.clone().expect("sin declarar");
            assert_eq!(failed.retry_at(12.0), 12.0);
            assert!(worker.status(1).state == State::Failed);
            worker.handle(Cmd::Resume);
            assert!(worker.failure.is_none());
            pump(&mut worker, |_, written| written > 0);
            std::fs::remove_file(path).unwrap();
        }

        #[test]
        fn a_file_failure_while_playing_restarts_from_the_top() {
            let cause = SessionError::Decode(DecodeError::Seek("x".into()));
            assert_eq!(Failed::new(Stage::Playing, cause.clone()).retry_at(12.0), 0.0);
            // Al abrir no se llegó a ningún punto malo: se respeta el pedido.
            assert_eq!(Failed::new(Stage::Open, cause).retry_at(12.0), 12.0);
        }

        #[test]
        fn play_after_a_failure_tries_again() {
            let mut worker = failing_once("retry");
            let path = wav("retry");
            worker.handle(Cmd::Load { path: path.clone(), at: 0.0, volume: 1.0 });
            pump(&mut worker, |state, _| state == State::Failed);
            worker.handle(Cmd::Resume);
            pump(&mut worker, |_, written| written > 0);
            assert!(worker.status(2).state == State::Playing);
            std::fs::remove_file(path).unwrap();
        }

        #[test]
        fn only_a_bit_perfect_load_at_full_volume_locks_the_slider() {
            for rung in [RungId::Native, RungId::Dop, RungId::Exact] {
                assert!(locks(Some(rung), 1.0));
                assert!(!locks(Some(rung), 0.9));
                assert!(!locks(Some(rung), 0.0));
            }
            for rung in [RungId::Resampled, RungId::Truncated, RungId::Shared, RungId::Criba] {
                assert!(!locks(Some(rung), 1.0));
            }
            assert!(!locks(None, 1.0));
        }

        #[test]
        fn a_busy_track_waits_paused_until_released_or_stopped() {
            let mut worker = worker("busy");
            worker.playing = PathBuf::from("a.flac");
            worker.hold_busy(42.0);
            let status = worker.status(1);
            assert!(status.state == State::Paused && !status.exclusive);
            assert_eq!(status.position, 42.0);
            worker.handle(Cmd::Pause);
            worker.handle(Cmd::Seek(7.0));
            assert_eq!(worker.busy, Some((PathBuf::from("a.flac"), 7.0)));
            // Lo que manda apagar el exclusivo.
            worker.release();
            assert!(worker.status(2).state == State::Idle);
            worker.hold_busy(1.0);
            worker.handle(Cmd::Stop);
            assert_eq!(worker.busy, None);
        }

        #[test]
        fn a_toggle_on_an_absent_device_says_so() {
            let mut worker = worker("toggle-absent");
            let gone = Choice { card_id: "Nada".into(), device: 0, key: "USB=9999:9999".into() };
            worker.set_exclusive(&gone, true);
            assert_eq!(worker.fault, Some(Fault::DeviceMissing));
        }

        #[test]
        fn a_toggle_without_profiles_says_so() {
            let mut worker = worker("toggle-no-profiles");
            let here = worker.rows()[0].choice.clone();
            worker.set_exclusive(&here, true);
            assert_eq!(worker.fault, Some(Fault::ProfilesUnavailable));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_request_holds_until_the_thread_answers() {
        let old = Status { seq: 1, state: State::Ended, position: 9.0, exclusive: false, locked: false };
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
    fn a_volume_step_is_not_a_new_verdict() {
        use crate::verdict::{Facts, assess};
        let at = |db: f64| {
            let mut facts = Facts::default();
            facts.software_volume_db = db;
            log_key(&assess(&facts))
        };
        assert!(at(-6.0) == at(-7.0));
        assert!(at(-6.0) != at(0.0));
    }

    #[test]
    fn volume_keeps_the_linear_gain() {
        assert_eq!(decibels(1.0), 0.0);
        assert!((decibels(0.5) + 6.0206).abs() < 0.001);
        assert_eq!(decibels(0.0), f64::NEG_INFINITY);
    }

    #[test]
    fn a_locked_route_ignores_the_volume() {
        let (remote, orders) = remote("a.flac", 0.0);
        remote.status.lock().unwrap().locked = true;
        assert!(remote.volume_locked());
        remote.set_volume(0.3);
        assert_eq!(remote.volume.get(), 1.0);
        assert!(orders.try_recv().is_err());
        // Al soltar el DAC vuelve a estar disponible.
        remote.status.lock().unwrap().locked = false;
        remote.set_volume(0.3);
        assert_eq!(remote.volume.get(), 0.3);

    }

    #[test]
    fn a_thread_that_does_not_answer_is_said_instead_of_measuring() {
        let (remote, _orders) = remote("a.flac", 0.0);
        remote.status.lock().unwrap().locked = true;
        remote.fresh.set(1);
        assert_eq!(remote.panel(), Panel::Measuring);
        remote.published.lock().unwrap().beat = Instant::now().checked_sub(STALLED_AFTER * 2);
        assert_eq!(remote.panel(), Panel::Stalled);
        assert!(!remote.volume_locked());
        let view = panel::view(&remote.panel(), crate::i18n::Lang::EsRp);
        assert_eq!(view.level, panel::AMBER);
        assert_eq!(view.headline, "DEGRADADO");
    }

    #[test]
    fn releasing_the_device_rearms_only_a_live_track() {
        let track = PathBuf::from("a.flac");
        for state in [State::Playing, State::Paused] {
            assert_eq!(rearm(state, Some(&track), 7.0), Some((track.clone(), 7.0)));
        }
        for state in [State::Idle, State::Ended, State::Failed] {
            assert_eq!(rearm(state, Some(&track), 7.0), None);
        }
        assert_eq!(rearm(State::Playing, None, 7.0), None);
    }

    /// Sin hilo: el test hace de motor.
    fn remote(playing: &str, at: f64) -> (Remote, Receiver<(u64, Cmd)>) {
        let (commands, orders) = channel();
        let status =
            Status { seq: 0, state: State::Playing, position: at, exclusive: true, locked: false };
        let remote = Remote {
            commands,
            status: Arc::new(Mutex::new(status)),
            thread: RefCell::new(None),
            published: Arc::default(),
            fresh: Cell::new(0),
            stopping: Cell::new(false),
            armed: RefCell::new(None),
            sent: Cell::new(0),
            wanted: Cell::new((State::Idle, 0.0)),
            volume: Cell::new(1.0),
            current: RefCell::new(Some(PathBuf::from(playing))),
            devices: Arc::default(),
            released: Cell::new(false),
        };
        (remote, orders)
    }

    #[test]
    fn release_keeps_the_position_and_play_reopens_there() {
        let (remote, orders) = remote("a.flac", 42.0);
        assert!(remote.holds_exclusive());
        remote.release_device();
        assert!(matches!(orders.try_recv(), Ok((1, Cmd::Release))));
        assert!(!remote.holds_exclusive());
        assert!(remote.now() == (State::Paused, 42.0));
        assert_eq!(remote.panel(), Panel::Released);
        remote.play();
        assert!(matches!(orders.try_recv(), Ok((2, Cmd::Load { at, .. })) if at == 42.0));
        assert_ne!(remote.panel(), Panel::Released);
    }

    #[test]
    fn stop_or_another_track_drop_the_released_notice() {
        for forget in [true, false] {
            let (remote, _orders) = remote("a.flac", 42.0);
            remote.release_device();
            if forget {
                remote.stop();
            } else {
                remote.load(Path::new("b.flac"));
            }
            assert_ne!(remote.panel(), Panel::Released);
        }
    }

    #[test]
    fn a_busy_dac_is_shown_and_play_only_retries() {
        let (remote, orders) = remote("a.flac", 42.0);
        remote.published.lock().unwrap().busy = true;
        assert_eq!(remote.panel(), Panel::Busy);
        remote.play();
        assert!(matches!(orders.try_recv(), Ok((1, Cmd::Resume))));
        // Hasta que el hilo conteste el aviso sigue.
        assert_eq!(remote.panel(), Panel::Busy);
        remote.load(Path::new("b.flac"));
        assert_ne!(remote.panel(), Panel::Busy);
        remote.stop();
        assert_ne!(remote.panel(), Panel::Busy);
    }
}
