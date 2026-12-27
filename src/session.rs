//! La sesión de reproducción: une decodificador, anillo, BRÚGV y motor.
//!
//! Hilos: el decodificador corre en uno propio y solo llena el anillo. La
//! bomba (`step`) corre en el hilo dueño de la sesión, que es el dueño del
//! motor: así hay un único hilo que toca los sinks y los tests avanzan paso a
//! paso, sin dormir a ciegas. El bucle de ese hilo lo pone quien integre.
//!
//! Reglas:
//! - Anillo vacío no escribe nada. Si el motor se está quedando sin qué
//!   sonar, se cuenta un underrun.
//! - El veredicto es el del motor.
//!
//! EL DAC TRAS EL FIN NATURAL: `Event::NaturalEnd` NO lo suelta. Queda tomado
//! para que el tema siguiente reutilice el PCM. El responsable de soltarlo es
//! el dueño de la sesión (quien maneja la cola): al recibir `NaturalEnd` tiene
//! que llamar a `play` con el siguiente o, si no hay siguiente, a `stop`. La
//! sesión no tiene temporizador propio.
#![allow(dead_code)]

use std::path::Path;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel};
use std::thread;
use std::time::{Duration, Instant};

use crate::decode::{DecodeError, TrackDecoder};
use crate::engine::Engine;
use crate::hal::{Attempt, Caps, Intent, Policy, SinkError};
use crate::packer::SourceBlock;
use crate::resample::{ResampleError, Resampler};
use crate::ring::{Consumer, Producer, RingError, SampleKind, Status, ring};
use crate::verdict::{Lang, PathVerdict};

/// Cuadros por vuelta de la bomba. Acota cuánto bloquea una escritura.
pub const CHUNK: usize = 1024;
const RING_FRAMES: usize = 32_768;
/// Espera del decodificador con el anillo lleno.
const FULL_WAIT: Duration = Duration::from_millis(5);
/// Sin avance de los pendientes durante esto, se drena igual.
const DRAIN_STALL: Duration = Duration::from_millis(100);

/// De dónde salen los bloques. En la app es `TrackDecoder`.
pub trait Source: Send + 'static {
    fn intent(&self) -> Intent;
    fn total_frames(&self) -> Option<u64>;
    /// `Ok(None)` es el fin limpio.
    fn next_block(&mut self) -> Result<Option<SourceBlock<'_>>, DecodeError>;
    fn bad_packets(&self) -> u64 {
        0
    }
}

impl Source for TrackDecoder {
    fn intent(&self) -> Intent {
        TrackDecoder::intent(self)
    }
    fn total_frames(&self) -> Option<u64> {
        self.info().total_frames
    }
    fn next_block(&mut self) -> Result<Option<SourceBlock<'_>>, DecodeError> {
        TrackDecoder::next_block(self)
    }
    fn bad_packets(&self) -> u64 {
        TrackDecoder::bad_packets(self)
    }
}

/// Copia propia de un bloque: el préstamo del origen no sobrevive la vuelta.
enum Samples {
    S16(Vec<i16>),
    S24(Vec<i32>),
    S32(Vec<i32>),
    F32(Vec<f32>),
}

impl Samples {
    fn new() -> Self {
        Self::S16(Vec::new())
    }

    /// Reusa la memoria mientras el tipo no cambie.
    fn set(&mut self, block: &SourceBlock<'_>) {
        fn put<T: Copy>(to: &mut Vec<T>, from: &[T]) {
            to.clear();
            to.extend_from_slice(from);
        }
        match (&mut *self, *block) {
            (Self::S16(v), SourceBlock::S16(s)) => put(v, s),
            (Self::S24(v), SourceBlock::S24In32(s)) => put(v, s),
            (Self::S32(v), SourceBlock::S32(s)) => put(v, s),
            (Self::F32(v), SourceBlock::F32(s)) => put(v, s),
            (_, SourceBlock::S16(s)) => *self = Self::S16(s.to_vec()),
            (_, SourceBlock::S24In32(s)) => *self = Self::S24(s.to_vec()),
            (_, SourceBlock::S32(s)) => *self = Self::S32(s.to_vec()),
            (_, SourceBlock::F32(s)) => *self = Self::F32(s.to_vec()),
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::S16(v) => v.len(),
            Self::S24(v) | Self::S32(v) => v.len(),
            Self::F32(v) => v.len(),
        }
    }

    fn block(&self, from: usize, to: usize) -> SourceBlock<'_> {
        match self {
            Self::S16(v) => SourceBlock::S16(&v[from..to]),
            Self::S24(v) => SourceBlock::S24In32(&v[from..to]),
            Self::S32(v) => SourceBlock::S32(&v[from..to]),
            Self::F32(v) => SourceBlock::F32(&v[from..to]),
        }
    }
}

/// Lo que el hilo decodificador tiene para contar.
enum Report {
    BadPackets(u64),
    Failed(DecodeError),
}

/// Llena el anillo hasta el fin. Se va cuando la sesión suelta su extremo de
/// `alive`, sin que nadie lo espere: stop no depende de un disco lento.
fn decode<S: Source>(
    mut source: S,
    mut block: Samples,
    channels: usize,
    mut ring: Producer,
    alive: Receiver<()>,
    reports: Sender<Report>,
) {
    let mut from = 0;
    let result = loop {
        if matches!(alive.try_recv(), Err(TryRecvError::Disconnected)) {
            return;
        }
        if from < block.len() {
            match ring.write(&block.block(from, block.len())) {
                Ok(0) => {
                    if alive.recv_timeout(FULL_WAIT) == Err(RecvTimeoutError::Disconnected) {
                        return;
                    }
                }
                Ok(frames) => from += frames * channels,
                Err(e) => break Err(ring_error(e)),
            }
            continue;
        }
        match source.next_block() {
            Ok(Some(next)) => {
                block.set(&next);
                from = 0;
            }
            Ok(None) => break Ok(()),
            Err(e) => break Err(e),
        }
    };
    // Primero el motivo y después el fin: quien ve el fin ya lo tiene.
    let _ = reports.send(Report::BadPackets(source.bad_packets()));
    if let Err(e) = result {
        let _ = reports.send(Report::Failed(e));
    }
    ring.finish();
}

fn ring_error(error: RingError) -> DecodeError {
    DecodeError::Corrupt(format!("anillo: {error:?}"))
}

#[derive(Clone, Debug, PartialEq)]
pub enum SessionError {
    Decode(DecodeError),
    Sink(SinkError),
    /// Ningún escalón abrió; el veredicto dice por qué.
    NoRoute(PathVerdict),
    Resample(ResampleError),
    Ring(RingError),
    /// El hilo decodificador murió sin avisar.
    DecoderDied,
    NoTrack,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum State {
    #[default]
    Idle,
    Playing,
    Paused,
    Ended,
    Failed,
}

/// Cómo se llegó al dispositivo para el tema actual.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    First,
    Reused,
    Reprepared(Why),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// Otro dispositivo, o cambió entre exclusivo y servidor.
    Device,
    Rate,
    Format,
    Channels,
    /// El mismo PCM, pero la escalera volvió a probar desde arriba o no se
    /// pudo reutilizar.
    Retry,
}

fn route(previous: Option<&Attempt>, now: &Attempt, reused: bool) -> Route {
    let Some(old) = previous else { return Route::First };
    if reused {
        return Route::Reused;
    }
    Route::Reprepared(if old.target != now.target {
        Why::Device
    } else if old.rate != now.rate {
        Why::Rate
    } else if old.format != now.format {
        Why::Format
    } else if old.channels != now.channels {
        Why::Channels
    } else {
        Why::Retry
    })
}

/// Por qué no se usó el escalón remuestreado. El veredicto del motor no lo
/// sabe: la sesión lo expone para que la pantalla lo diga.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fallback {
    pub from: u32,
    pub to: u32,
    pub cause: ResampleError,
}

impl Fallback {
    pub fn describe(&self, lang: Lang) -> String {
        let es = lang == Lang::Es;
        let why = match self.cause {
            ResampleError::TooLarge { coefficients } if es => {
                format!("la tabla del filtro pediría {coefficients} coeficientes")
            }
            ResampleError::TooLarge { coefficients } => {
                format!("the filter table would need {coefficients} coefficients")
            }
            other if es => format!("error del remuestreador: {other:?}"),
            other => format!("resampler error: {other:?}"),
        };
        let (from, to) = (self.from, self.to);
        if es {
            format!("BRÚGV no puede pasar de {from} Hz a {to} Hz ({why}); se usa el servidor de sonido")
        } else {
            format!("BRÚGV cannot convert {from} Hz to {to} Hz ({why}); using the sound server")
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Started(Route),
    /// El tema sonó entero.
    NaturalEnd,
    /// Lo cortó `stop`.
    Stopped,
    Failed(SessionError),
}

/// Del tema actual, o del último.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub underruns: u64,
    /// Cuadros tirados del anillo por ser de antes de un salto.
    pub discarded: u64,
    /// A la tasa de salida.
    pub frames_written: u64,
    pub bad_packets: u64,
}

/// Qué hizo una vuelta de la bomba.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Hubo avance: llamar otra vez.
    Worked,
    /// Falta algo de afuera: dormir un poco.
    Waiting,
    /// No hay tema.
    Idle,
}

enum Phase {
    Streaming,
    /// Todo escrito: se espera a que quede poco antes de drenar.
    Draining { last: Option<(u64, Instant)> },
}

struct Track {
    ring: Consumer,
    reports: Receiver<Report>,
    /// Soltarlo le avisa al decodificador que se vaya.
    _alive: Sender<()>,
    resampler: Resampler,
    channels: usize,
    file_rate: u32,
    out_rate: u32,
    total: Option<u64>,
    /// Lo leído (y remuestreado) que el motor todavía no tomó.
    pending: Samples,
    offset: usize,
    /// Cuadros entregados al motor, a `out_rate`.
    written: u64,
    /// Cuadros sacados del anillo, a `file_rate`.
    read: u64,
    starving: bool,
    phase: Phase,
    decoder_gone: bool,
    error: Option<DecodeError>,
}

impl Track {
    /// Posición en cuadros del archivo: lo escrito menos lo que no sonó.
    fn position(&self, pending: u64) -> u64 {
        let heard = self.written - pending.min(self.written);
        let frames = u128::from(heard) * u128::from(self.file_rate) / u128::from(self.out_rate);
        // La cola de BRÚGV suena más allá del último cuadro del archivo.
        (frames as u64).min(self.read)
    }

    fn take_reports(&mut self, stats: &mut Stats) {
        loop {
            match self.reports.try_recv() {
                Ok(Report::BadPackets(n)) => stats.bad_packets = n,
                Ok(Report::Failed(e)) => self.error = Some(e),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.decoder_gone = true;
                    break;
                }
            }
        }
    }
}

pub struct Session {
    engine: Engine,
    track: Option<Track>,
    state: State,
    events: Vec<Event>,
    stats: Stats,
    /// Lo que queda cuando ya no hay ruta: el motivo del fallo.
    last_verdict: Option<PathVerdict>,
    /// Posición y duración del último tema, en cuadros del archivo.
    position: u64,
    duration: Option<u64>,
    /// BRÚGV no pudo con la tasa del escalón y se fue por compartido.
    resample_fallback: Option<Fallback>,
}

impl Session {
    pub fn new(engine: Engine) -> Self {
        Self {
            engine,
            track: None,
            state: State::Idle,
            events: Vec::new(),
            stats: Stats::default(),
            last_verdict: None,
            position: 0,
            duration: None,
            resample_fallback: None,
        }
    }

    pub fn play(&mut self, path: &Path, caps: &Caps, policy: &Policy) -> Result<(), SessionError> {
        match TrackDecoder::open(path) {
            Ok(decoder) => self.play_source(decoder, caps, policy),
            Err(e) => Err(self.fail(SessionError::Decode(e))),
        }
    }

    /// Reemplaza lo que sonaba. El PCM abierto se reutiliza si la escalera
    /// pide el mismo.
    pub fn play_source<S: Source>(
        &mut self,
        mut source: S,
        caps: &Caps,
        policy: &Policy,
    ) -> Result<(), SessionError> {
        self.track = None;
        self.stats = Stats::default();
        self.last_verdict = None;
        self.position = 0;
        self.resample_fallback = None;

        let mut first = Samples::new();
        let empty = || DecodeError::Corrupt("no hay audio".into());
        let read = match source.next_block() {
            Ok(Some(block)) => {
                first.set(&block);
                Ok(())
            }
            Ok(None) => Err(empty()),
            Err(e) => Err(e),
        };
        if let Err(e) = read {
            return Err(self.fail(SessionError::Decode(e)));
        }
        let intent = source.intent();
        let channels = intent.channels as usize;
        self.duration = source.total_frames();

        let previous = self.engine.attempt().cloned();
        let mut policy = policy.clone();
        let (attempt, resampler) = loop {
            let verdict = self.engine.play(&intent, caps, &policy);
            let Some(attempt) = self.engine.attempt().cloned() else {
                return Err(self.fail(SessionError::NoRoute(verdict)));
            };
            match Resampler::new(intent.file_rate, attempt.rate, channels, CHUNK) {
                Ok(resampler) => break (attempt, resampler),
                // Sin filtro ese escalón mentiría: se va por compartido, que
                // va a la tasa del archivo.
                Err(e) if policy.exclusive => {
                    eprintln!("sesión: BRÚGV no puede ({e:?}); voy por compartido");
                    self.resample_fallback = Some(Fallback {
                        from: intent.file_rate,
                        to: attempt.rate,
                        cause: e,
                    });
                    policy.exclusive = false;
                    self.engine.stop();
                }
                Err(e) => return Err(self.fail(SessionError::Resample(e))),
            }
        };

        let kind = SampleKind::of(&first.block(0, first.len()));
        let (producer, consumer) = match ring(kind, channels, RING_FRAMES) {
            Ok(ends) => ends,
            Err(e) => return Err(self.fail(SessionError::Ring(e))),
        };
        let (alive, watch) = channel();
        let (reports, inbox) = channel();
        let total = self.duration;
        thread::spawn(move || decode(source, first, channels, producer, watch, reports));

        let how = route(previous.as_ref(), &attempt, self.engine.reused());
        self.track = Some(Track {
            ring: consumer,
            reports: inbox,
            _alive: alive,
            resampler,
            channels,
            file_rate: intent.file_rate,
            out_rate: attempt.rate,
            total,
            pending: Samples::new(),
            offset: 0,
            written: 0,
            read: 0,
            starving: false,
            phase: Phase::Streaming,
            decoder_gone: false,
            error: None,
        });
        self.state = State::Playing;
        self.events.push(Event::Started(how));
        Ok(())
    }

    /// Una vuelta de la bomba. Solo bloquea en la escritura de a lo sumo
    /// `CHUNK` cuadros y en el `drain` final.
    pub fn step(&mut self) -> Step {
        let Some(track) = self.track.as_mut() else {
            return Step::Idle;
        };
        track.take_reports(&mut self.stats);
        if self.state == State::Paused {
            return Step::Waiting;
        }
        if let Phase::Draining { last } = &mut track.phase {
            let now = Instant::now();
            if let Some(left) = self.engine.pending_frames()
                && left > CHUNK as u64
            {
                match *last {
                    Some((before, since)) if left >= before => {
                        if now.duration_since(since) < DRAIN_STALL {
                            return Step::Waiting;
                        }
                    }
                    _ => {
                        *last = Some((left, now));
                        return Step::Waiting;
                    }
                }
            }
            return self.finish();
        }
        self.stats.discarded = track.ring.stats().discarded;
        if track.offset >= track.pending.len() {
            let read = track.ring.read(CHUNK);
            let status = read.status;
            let out = match status {
                Status::Data => {
                    track.read += (read.block.len() / track.channels) as u64;
                    Some(track.resampler.process(read.block))
                }
                _ => None,
            };
            match (status, out) {
                (Status::Data, Some(Ok(block))) => {
                    track.pending.set(&block);
                    track.offset = 0;
                    track.starving = false;
                }
                (Status::Data, Some(Err(e))) => {
                    self.fail(SessionError::Resample(e));
                    return Step::Idle;
                }
                (Status::End, _) => {
                    track.take_reports(&mut self.stats);
                    match track.resampler.flush() {
                        Some(tail) => {
                            track.pending.set(&tail);
                            track.offset = 0;
                        }
                        None => track.phase = Phase::Draining { last: None },
                    }
                }
                _ => {
                    if track.decoder_gone {
                        self.fail(SessionError::DecoderDied);
                        return Step::Idle;
                    }
                    let hungry = self
                        .engine
                        .pending_frames()
                        .is_none_or(|left| left <= CHUNK as u64);
                    // Antes del primer cuadro no hay nada que se interrumpa.
                    if hungry && !track.starving && track.written > 0 {
                        track.starving = true;
                        self.stats.underruns += 1;
                    }
                    return Step::Waiting;
                }
            }
            return Step::Worked;
        }
        let end = track.pending.len().min(track.offset + CHUNK * track.channels);
        match self.engine.write(&track.pending.block(track.offset, end)) {
            Ok(written) if written.samples == 0 => Step::Waiting,
            Ok(written) => {
                track.offset += written.samples;
                track.written += (written.samples / track.channels) as u64;
                self.stats.frames_written = track.written;
                Step::Worked
            }
            Err(e) => {
                self.fail(SessionError::Sink(e));
                Step::Idle
            }
        }
    }

    /// Fin del tema: `drain`, nunca `flush`. El PCM queda abierto. Cuando
    /// haya gapless, este es el único lugar que cambia.
    fn finish(&mut self) -> Step {
        if let Err(e) = self.engine.drain() {
            self.fail(SessionError::Sink(e));
            return Step::Idle;
        }
        if let Some(track) = self.track.take() {
            self.position = track.position(0);
            match track.error {
                // Sonó lo que se pudo decodificar, pero no es un fin natural.
                Some(e) => {
                    self.fail(SessionError::Decode(e));
                }
                None => {
                    self.state = State::Ended;
                    self.events.push(Event::NaturalEnd);
                }
            }
        }
        Step::Worked
    }

    /// Suelta todo y deja el motivo a la vista.
    fn fail(&mut self, error: SessionError) -> SessionError {
        self.track = None;
        // Con la ruta viva, su veredicto puede ser verde y ya no suena nada:
        // se suelta primero. Sin ruta, el motor todavía tiene el motivo.
        if self.engine.attempt().is_some() {
            self.engine.stop();
        }
        self.last_verdict = Some(match &error {
            SessionError::NoRoute(verdict) => verdict.clone(),
            _ => self.engine.verdict(),
        });
        self.engine.stop();
        self.state = State::Failed;
        self.events.push(Event::Failed(error.clone()));
        error
    }

    pub fn pause(&mut self) -> Result<(), SessionError> {
        self.set_paused(true)
    }

    pub fn resume(&mut self) -> Result<(), SessionError> {
        self.set_paused(false)
    }

    fn set_paused(&mut self, paused: bool) -> Result<(), SessionError> {
        if self.track.is_none() {
            return Err(SessionError::NoTrack);
        }
        let result = if paused { self.engine.pause() } else { self.engine.resume() };
        match result {
            Ok(()) => {
                // El reloj del drenaje no cuenta el tiempo en pausa.
                if let Some(Track { phase: Phase::Draining { last }, .. }) = &mut self.track {
                    *last = None;
                }
                self.state = if paused { State::Paused } else { State::Playing };
                Ok(())
            }
            // Si el dispositivo se fue no hay ruta; si no, sigue como estaba.
            Err(e) if self.engine.attempt().is_none() => Err(self.fail(SessionError::Sink(e))),
            Err(e) => Err(SessionError::Sink(e)),
        }
    }

    /// Suelta el dispositivo al instante.
    pub fn stop(&mut self) {
        let had_track = self.track.take().is_some();
        self.engine.stop();
        self.state = State::Idle;
        self.last_verdict = None;
        self.position = 0;
        if had_track {
            self.events.push(Event::Stopped);
        }
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    pub fn stats(&self) -> Stats {
        self.stats
    }

    pub fn position(&mut self) -> u64 {
        match &self.track {
            Some(track) => track.position(self.engine.pending_frames().unwrap_or(0)),
            None => self.position,
        }
    }

    /// En cuadros del archivo, si el archivo lo dice.
    pub fn duration(&self) -> Option<u64> {
        self.duration
    }

    pub fn resample_fallback(&self) -> Option<Fallback> {
        self.resample_fallback
    }

    /// El del motor. Hay que pedirlo cada segundo: alimenta al testigo.
    pub fn verdict(&mut self) -> PathVerdict {
        match &self.last_verdict {
            Some(verdict) => verdict.clone(),
            None => self.engine.verdict(),
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.engine.stop();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::channel;
    use std::thread;

    use super::*;
    use crate::ring::{Consumer, SampleKind, Status, ring};
    use crate::verdict::SourceDepth;

    /// Entrega `blocks` bloques de 100 cuadros y después `end`.
    struct Blocks {
        blocks: usize,
        end: Option<DecodeError>,
        data: Vec<i16>,
    }

    impl Source for Blocks {
        fn intent(&self) -> Intent {
            Intent {
                channels: 2,
                file_rate: 44_100,
                dsd_rate: None,
                depth: SourceDepth::Integer(16),
                lossy: false,
            }
        }
        fn total_frames(&self) -> Option<u64> {
            None
        }
        fn next_block(&mut self) -> Result<Option<SourceBlock<'_>>, DecodeError> {
            if self.blocks == 0 {
                return self.end.take().map_or(Ok(None), Err);
            }
            self.blocks -= 1;
            self.data = vec![7; 200];
            Ok(Some(SourceBlock::S16(&self.data)))
        }
    }

    type Running = (Consumer, Sender<()>, Receiver<Report>, thread::JoinHandle<()>);

    fn start(blocks: usize, end: Option<DecodeError>, frames: usize) -> Running {
        let source = Blocks { blocks, end, data: Vec::new() };
        let (producer, consumer) = ring(SampleKind::S16, 2, frames).unwrap();
        let (alive, watch) = channel();
        let (reports, inbox) = channel();
        let thread =
            thread::spawn(move || decode(source, Samples::new(), 2, producer, watch, reports));
        (consumer, alive, inbox, thread)
    }

    /// Cuadros leídos hasta el fin.
    fn drain(ring: &mut Consumer) -> usize {
        let mut frames = 0;
        loop {
            let read = ring.read(64);
            match read.status {
                Status::Data => frames += read.block.len() / 2,
                Status::Empty => thread::sleep(Duration::from_millis(1)),
                Status::End => return frames,
            }
        }
    }

    #[test]
    fn decoder_thread_fills_a_small_ring_and_reports_before_the_end() {
        let cut = DecodeError::Truncated { expected: 2000, got: 1000 };
        let (mut ring, _alive, reports, thread) = start(10, Some(cut.clone()), 256);
        assert_eq!(drain(&mut ring), 1000);
        // Quien ve el fin ya tiene el motivo.
        let failed = reports
            .try_iter()
            .any(|r| matches!(r, Report::Failed(e) if e == cut));
        assert!(failed);
        thread.join().unwrap();
    }

    #[test]
    fn decoder_thread_leaves_with_a_full_ring() {
        let (_ring, alive, _reports, thread) = start(1000, None, 256);
        drop(alive);
        thread.join().unwrap();
    }
}

#[cfg(test)]
mod session_tests {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::hal::{
        DevicePath, FakeSink, PcmSink, Prepared, RateInterval, RateSet, Script, Target, Written,
    };
    use crate::packer::SampleBlock;
    use crate::probe::SampleFormat;
    use crate::verdict::{Reason, SourceDepth};

    #[derive(Debug, PartialEq)]
    enum Op {
        Prepare,
        /// Cuadros y si alguna muestra era cero.
        Write(usize, bool),
        Drain,
        Flush,
    }

    /// Un `FakeSink` que anota lo que recibe y deja fijar los pendientes.
    struct Tap {
        inner: FakeSink,
        log: Arc<Mutex<Vec<Op>>>,
        /// `u64::MAX`: lo que diga el falso.
        pending: Arc<AtomicU64>,
    }

    impl PcmSink for Tap {
        fn device(&self) -> &DevicePath {
            self.inner.device()
        }
        fn prepare(&mut self, attempt: &Attempt) -> Result<Prepared, SinkError> {
            self.log.lock().unwrap().push(Op::Prepare);
            // El falso no tiene servidor: se le presenta como exclusivo.
            let mut attempt = attempt.clone();
            attempt.target = Target::Exclusive(self.inner.device().clone());
            self.inner.prepare(&attempt)
        }
        fn write(&mut self, block: &SampleBlock<'_>) -> Result<Written, SinkError> {
            let zero = match block {
                SampleBlock::S16(s) => s.contains(&0),
                SampleBlock::S24In32(s) | SampleBlock::S32(s) => s.contains(&0),
                _ => false,
            };
            let written = self.inner.write(block)?;
            self.log.lock().unwrap().push(Op::Write(written.samples / 2, zero));
            Ok(written)
        }
        fn momentary_hz(&mut self) -> Option<f64> {
            self.inner.momentary_hz()
        }
        fn pause(&mut self) -> Result<(), SinkError> {
            self.inner.pause()
        }
        fn resume(&mut self) -> Result<(), SinkError> {
            self.inner.resume()
        }
        fn drain(&mut self) -> Result<(), SinkError> {
            self.log.lock().unwrap().push(Op::Drain);
            self.inner.drain()
        }
        fn flush(&mut self) -> Result<(), SinkError> {
            self.log.lock().unwrap().push(Op::Flush);
            self.inner.flush()
        }
        fn pending_frames(&mut self) -> Option<u64> {
            match self.pending.load(Ordering::SeqCst) {
                u64::MAX => self.inner.pending_frames(),
                n => Some(n),
            }
        }
        fn stop(&mut self) {
            self.inner.stop()
        }
        fn xruns(&self) -> u64 {
            self.inner.xruns()
        }
    }

    struct Rig {
        session: Session,
        exclusive: Arc<Mutex<Vec<Op>>>,
        server: Arc<Mutex<Vec<Op>>>,
        pending: Arc<AtomicU64>,
        held: Arc<std::sync::atomic::AtomicBool>,
    }

    fn caps() -> Caps {
        Caps {
            formats: vec![SampleFormat::S32Le],
            rates: RateSet::discrete(&[44_100, 48_000]),
            max_channels: 2,
            native_dsd: false,
            degraded_dsd_rates: Vec::new(),
            momentary_available: true,
        }
    }

    fn opted() -> Policy {
        Policy { exclusive: true, ..Policy::default() }
    }

    fn rig() -> Rig {
        let pending = Arc::new(AtomicU64::new(u64::MAX));
        let tap = |caps: Caps| {
            let inner = FakeSink::new(DevicePath("hw:T".into()), caps, Script::new());
            let held = inner.held();
            let log = Arc::new(Mutex::new(Vec::new()));
            (Tap { inner, log: log.clone(), pending: pending.clone() }, log, held)
        };
        let (ex, exclusive, held) = tap(caps());
        // El servidor acepta también el formato del archivo.
        let mut any = caps();
        any.formats.push(SampleFormat::S16Le);
        any.rates = RateSet(vec![RateInterval { min: 8000, max: 192_000, step: 1 }]);
        let (sv, server, _) = tap(any);
        let session = Session::new(Engine::new(Box::new(ex), Box::new(sv)));
        Rig { session, exclusive, server, pending, held }
    }

    /// Origen de guion: entrega lo que se le manda por el canal; si el
    /// extremo se suelta, termina.
    struct Scripted {
        rate: u32,
        inbox: Receiver<Result<usize, DecodeError>>,
        buffer: Vec<i16>,
    }

    impl Source for Scripted {
        fn intent(&self) -> Intent {
            Intent {
                channels: 2,
                file_rate: self.rate,
                dsd_rate: None,
                depth: SourceDepth::Integer(16),
                lossy: false,
            }
        }
        fn total_frames(&self) -> Option<u64> {
            None
        }
        fn next_block(&mut self) -> Result<Option<SourceBlock<'_>>, DecodeError> {
            match self.inbox.recv() {
                Ok(Ok(frames)) => {
                    self.buffer = vec![1000; frames * 2];
                    Ok(Some(SourceBlock::S16(&self.buffer)))
                }
                Ok(Err(e)) => Err(e),
                Err(_) => Ok(None),
            }
        }
    }

    fn scripted(rate: u32) -> (Sender<Result<usize, DecodeError>>, Scripted) {
        let (feed, inbox) = channel();
        (feed, Scripted { rate, inbox, buffer: Vec::new() })
    }

    /// Un tema entero de `frames` cuadros.
    fn track(rate: u32, frames: usize) -> Scripted {
        let (feed, source) = scripted(rate);
        feed.send(Ok(frames)).unwrap();
        source
    }

    fn run_until(session: &mut Session, mut done: impl FnMut(&mut Session) -> bool) {
        let limit = Instant::now() + Duration::from_secs(5);
        while !done(session) {
            assert!(Instant::now() < limit, "la sesión no avanzó");
            if session.step() != Step::Worked {
                thread::sleep(Duration::from_millis(1));
            }
        }
    }

    /// WAV estéreo de 16 bits a 44,1k, sin silencios.
    fn wav(name: &str, frames: u32) -> std::path::PathBuf {
        let data = frames * 4;
        let mut out = b"RIFF".to_vec();
        out.extend((36 + data).to_le_bytes());
        out.extend(b"WAVEfmt ");
        out.extend(16u32.to_le_bytes());
        for half in [1u16, 2] {
            out.extend(half.to_le_bytes());
        }
        out.extend(44_100u32.to_le_bytes());
        out.extend((44_100u32 * 4).to_le_bytes());
        for half in [4u16, 16] {
            out.extend(half.to_le_bytes());
        }
        out.extend(b"data");
        out.extend(data.to_le_bytes());
        out.extend((0..frames * 2).flat_map(|_| 1000i16.to_le_bytes()));
        let path = std::env::temp_dir().join(format!("aurum-{name}-{}.wav", std::process::id()));
        std::fs::write(&path, out).unwrap();
        path
    }

    fn written(log: &Arc<Mutex<Vec<Op>>>) -> usize {
        log.lock().unwrap().iter().map(|op| match op {
            Op::Write(n, _) => *n,
            _ => 0,
        }).sum()
    }

    fn count(log: &Arc<Mutex<Vec<Op>>>, op: Op) -> usize {
        log.lock().unwrap().iter().filter(|&o| *o == op).count()
    }

    #[test]
    fn play_pause_resume_stop() {
        let mut r = rig();
        r.session.play_source(track(44_100, 5000), &caps(), &opted()).unwrap();
        run_until(&mut r.session, |s| s.stats().frames_written >= 2048);
        r.session.pause().unwrap();
        let before = written(&r.exclusive);
        for _ in 0..5 {
            assert_eq!(r.session.step(), Step::Waiting);
        }
        assert_eq!(written(&r.exclusive), before);
        assert!(r.held.load(Ordering::SeqCst), "la pausa retiene");
        r.session.resume().unwrap();
        run_until(&mut r.session, |s| s.stats().frames_written > before as u64);
        r.session.stop();
        assert!(!r.held.load(Ordering::SeqCst));
        assert_eq!(r.session.state(), State::Idle);
        assert_eq!(r.session.take_events(), [Event::Started(Route::First), Event::Stopped]);
    }

    #[test]
    fn natural_end_delivers_the_resampler_tail_and_drains() {
        // 88,2k no está en las capacidades: trabaja BRÚGV a 44,1k.
        let mut r = rig();
        r.session.play_source(track(88_200, 5000), &caps(), &opted()).unwrap();
        run_until(&mut r.session, |s| s.state() == State::Ended);
        // 2500 del tema más la cola del filtro.
        let tail = Resampler::new(88_200, 44_100, 2, CHUNK).unwrap().latency_output_frames();
        assert!(tail > 0);
        assert_eq!(written(&r.exclusive), 2500 + tail);
        assert_eq!(count(&r.exclusive, Op::Drain), 1);
        assert_eq!(count(&r.exclusive, Op::Flush), 0);
        assert!(r.session.verdict().reasons().contains(&Reason::Resampled));
        assert_eq!(r.session.position(), 5000);
        assert!(r.session.take_events().ends_with(&[Event::NaturalEnd]));
        assert!(r.held.load(Ordering::SeqCst), "queda tomado para el siguiente");

        // Con un archivo y el decodificador de verdad.
        let path = wav("fin", 3000);
        r.session.play(&path, &caps(), &opted()).unwrap();
        run_until(&mut r.session, |s| s.state() == State::Ended);
        assert_eq!(written(&r.exclusive), 2500 + tail + 3000);
        assert_eq!((r.session.position(), r.session.duration()), (3000, Some(3000)));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn without_opt_in_hardware_is_never_touched() {
        let mut r = rig();
        r.session.play_source(track(44_100, 500), &caps(), &Policy::default()).unwrap();
        run_until(&mut r.session, |s| s.state() == State::Ended);
        assert!(r.exclusive.lock().unwrap().is_empty());
        assert_eq!(written(&r.server), 500);
        let reasons = r.session.verdict().reasons();
        assert!(!reasons.contains(&Reason::DeviceBusy));
        r.session.stop();
        let error = r.session.pause().unwrap_err();
        assert_eq!(error, SessionError::NoTrack);
    }
}
