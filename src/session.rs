//! La sesión de reproducción. Por ahora: sus tipos y el hilo decodificador,
//! que solo llena el anillo.
#![allow(dead_code)]

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::time::Duration;

use crate::decode::{DecodeError, TrackDecoder};
use crate::hal::{Attempt, Intent, SinkError};
use crate::packer::SourceBlock;
use crate::resample::ResampleError;
use crate::ring::{Producer, RingError};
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
