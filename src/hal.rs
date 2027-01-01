// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (C) 2026 Orozco Sergio Sebastián — https://github.com/SSOROZCO/AURUM
// Parte de AURUM. Hecho en Mendoza, Argentina. Mate, los Andes y buen oído.
// src/hal.rs
//! Frontera con el dispositivo: tipos de entrada, el rasgo del sink y un sink
//! falso con guion de fallos. Acá no se abre ALSA.
//!
//! El sink devuelve reportes y nada más: no arma `Facts` ni opina sobre el
//! veredicto. Pausa retiene el dispositivo; `stop` y cerrar (`Drop`) lo
//! sueltan al instante.
#![allow(dead_code)]

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::packer::SampleBlock;
use crate::probe::SampleFormat;
use crate::verdict::{Failure, Reason, SourceDepth};

const EBADFD: i32 = 77;

/// Nombre de PCM, por ejemplo `hw:CARD=Q1,DEV=0`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DevicePath(pub String);

/// Escalón de la escalera. El orden de declaración no es el de intento: eso
/// lo decide el paso 3.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RungId {
    Exact,
    Resampled,
    Truncated,
    Shared,
    Native,
    Dop,
    Criba,
}

/// Adónde va el intento.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Target {
    /// Dispositivo tomado en exclusiva.
    Exclusive(DevicePath),
    /// Servidor de sonido compartido.
    Server,
}

/// Lo que se quiere reproducir.
#[derive(Clone, Debug, PartialEq)]
pub struct Intent {
    pub channels: u32,
    pub file_rate: u32,
    pub dsd_rate: Option<u32>,
    pub depth: SourceDepth,
    pub lossy: bool,
    /// El origen es float de 64 bits y llega convertido a 32.
    pub narrowed: bool,
}

/// De `min` a `max` de a `step`. Con `step` 0 o 1 es continuo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RateInterval {
    pub min: u32,
    pub max: u32,
    pub step: u32,
}

impl RateInterval {
    pub fn single(rate: u32) -> Self {
        Self {
            min: rate,
            max: rate,
            step: 1,
        }
    }

    pub fn contains(&self, rate: u32) -> bool {
        (self.min..=self.max).contains(&rate) && (rate - self.min) % self.step.max(1) == 0
    }

    /// La tasa válida más cercana; en empate, la más alta.
    pub fn nearest(&self, hz: u32) -> Option<u32> {
        if self.min > self.max {
            return None;
        }
        let step = self.step.max(1);
        let last = self.min + (self.max - self.min) / step * step;
        if hz <= self.min {
            return Some(self.min);
        }
        if hz >= last {
            return Some(last);
        }
        let below = self.min + (hz - self.min) / step * step;
        let above = below + step;
        Some(if hz - below < above - hz {
            below
        } else {
            above
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RateSet(pub Vec<RateInterval>);

impl RateSet {
    pub fn discrete(rates: &[u32]) -> Self {
        Self(rates.iter().map(|&r| RateInterval::single(r)).collect())
    }

    pub fn contains(&self, rate: u32) -> bool {
        self.0.iter().any(|i| i.contains(rate))
    }

    /// La tasa válida más cercana a `hz` en todo el conjunto; en empate, la
    /// más alta. No mira familias (44.1k / 48k).
    pub fn nearest(&self, hz: u32) -> Option<u32> {
        self.0
            .iter()
            .filter_map(|i| i.nearest(hz))
            .min_by_key(|&r| (r.abs_diff(hz), std::cmp::Reverse(r)))
    }
}

/// Las tasas a las que llega un formato.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormatRates {
    pub format: SampleFormat,
    pub rates: RateSet,
}

/// Lo que el usuario confirmó sobre DoP en este DAC, por tasa DSD. Una tasa
/// que no está en ninguna lista no se probó: no suena por DoP.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DopRates {
    /// Música confirmada.
    pub confirmed: Vec<u32>,
    /// Ruido confirmado o no admitida: no se ofrece más.
    pub rejected: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Caps {
    pub formats: Vec<FormatRates>,
    pub max_channels: u32,
    pub native_dsd: bool,
    /// Tasas de cuadro (portadora) de los altsets `DSD_U32_BE`. Van aparte de
    /// `formats`: no son tasas PCM.
    pub native_rates: Vec<u32>,
    pub dop: DopRates,
    pub degraded_dsd_rates: Vec<u32>,
    pub momentary_available: bool,
}

impl Caps {
    /// Todos los formatos con las mismas tasas.
    pub fn uniform(formats: &[SampleFormat], rates: &RateSet) -> Vec<FormatRates> {
        formats
            .iter()
            .map(|&format| FormatRates {
                format,
                rates: rates.clone(),
            })
            .collect()
    }

    /// Los formatos que llegan a esta tasa.
    pub fn formats_at(&self, rate: u32) -> Vec<SampleFormat> {
        self.formats
            .iter()
            .filter(|f| f.rates.contains(rate))
            .map(|f| f.format)
            .collect()
    }

    /// Algún formato llega a la tasa.
    pub fn has_rate(&self, rate: u32) -> bool {
        self.formats.iter().any(|f| f.rates.contains(rate))
    }

    pub fn supports(&self, format: SampleFormat, rate: u32) -> bool {
        self.formats
            .iter()
            .any(|f| f.format == format && f.rates.contains(rate))
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct DspState {
    pub volume_db: f64,
    pub replay_gain: bool,
    pub replay_gain_db: Option<f64>,
    pub eq_bands: u32,
    pub crossfade: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Policy {
    pub dsp: DspState,
    /// El usuario habilitó el exclusivo para este dispositivo. Apagado, la
    /// escalera no toca `hw:`.
    pub exclusive: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resampler {
    Criba,
    Brugv,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Attempt {
    pub rung: RungId,
    pub target: Target,
    pub rate: u32,
    pub format: SampleFormat,
    pub channels: u32,
    pub resampler: Option<Resampler>,
    pub dsp: DspState,
}

/// Lo que informó `hw_params`. `None`: no informó, y eso es un hecho.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Prepared {
    pub rate: Option<u32>,
    pub format: Option<SampleFormat>,
}

/// Muestras aceptadas (intercaladas, no cuadros).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Written {
    pub samples: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SinkErrorKind {
    Busy,
    Gone,
    OpenFailed,
    RateRejected,
    FormatRejected,
    PackFailed,
    ReleaseTimeout { waited_ms: u64 },
    ReserveDenied,
    Xrun,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SinkError {
    pub kind: SinkErrorKind,
    pub errno: Option<i32>,
    /// La llamada que falló.
    pub call: Option<&'static str>,
    /// Lo que hay que saber para leer el error.
    pub note: Option<&'static str>,
    /// Lo que el hardware dejó puesto en lugar de lo pedido.
    pub got: Option<Got>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Got {
    Rate(u32),
    Format(SampleFormat),
}

impl SinkError {
    pub fn new(kind: SinkErrorKind) -> Self {
        Self {
            kind,
            errno: None,
            call: None,
            note: None,
            got: None,
        }
    }

    pub fn with_errno(kind: SinkErrorKind, errno: i32) -> Self {
        Self {
            errno: Some(errno),
            ..Self::new(kind)
        }
    }

    pub fn during(self, call: &'static str) -> Self {
        Self {
            call: Some(call),
            ..self
        }
    }

    pub fn noted(self, note: &'static str) -> Self {
        Self {
            note: Some(note),
            ..self
        }
    }

    pub fn got(self, got: Got) -> Self {
        Self {
            got: Some(got),
            ..self
        }
    }

    /// El kernel dijo `EBUSY`: otro tiene el PCM. Un `Busy` sin errno es
    /// nuestro (el cierre anterior pendiente) y no cuenta.
    pub fn busy_elsewhere(&self) -> bool {
        const EBUSY: i32 = 16;
        self.kind == SinkErrorKind::Busy && self.errno == Some(EBUSY)
    }

    /// El fallo para el historial. `Xrun` no es un evento: se mide por contador.
    pub fn to_failure(self) -> Option<Failure> {
        let reason = match self.kind {
            SinkErrorKind::Busy => Reason::DeviceBusy,
            SinkErrorKind::Gone => Reason::DeviceGone,
            SinkErrorKind::OpenFailed => Reason::DeviceOpenFailed,
            SinkErrorKind::PackFailed => Reason::PackFailed,
            SinkErrorKind::ReserveDenied | SinkErrorKind::ReleaseTimeout { .. } => {
                Reason::DeviceReservedByOther
            }
            SinkErrorKind::RateRejected => Reason::RateRejected,
            SinkErrorKind::FormatRejected => Reason::FormatRejected,
            SinkErrorKind::Xrun => return None,
        };
        let waited = match self.kind {
            SinkErrorKind::ReleaseTimeout { waited_ms } => Some(format!("{waited_ms} ms")),
            _ => None,
        };
        let got = self.got.map(|g| match g {
            Got::Rate(hz) => format!("salió {hz} Hz"),
            Got::Format(f) => format!("salió {}", f.as_str()),
        });
        let parts: Vec<String> = [
            waited,
            self.errno.map(|n| format!("errno {n}")),
            self.call.map(str::to_string),
            self.note.map(str::to_string),
            got,
        ]
        .into_iter()
        .flatten()
        .collect();
        let detail = (!parts.is_empty()).then(|| parts.join(", "));
        Some(Failure { reason, detail })
    }
}

/// Lo que el dispositivo real dice de un flujo que sale por un servidor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServerEvidence {
    /// Corre a la tasa pedida.
    Matches,
    /// Corre a otra tasa: el servidor remuestrea.
    Resampled(u32),
    /// No se pudo leer.
    Unreadable,
}

pub trait PcmSink: Send {
    fn device(&self) -> &DevicePath;
    fn prepare(&mut self, attempt: &Attempt) -> Result<Prepared, SinkError>;
    fn write(&mut self, block: &SampleBlock<'_>) -> Result<Written, SinkError>;
    fn momentary_hz(&mut self) -> Option<f64>;
    fn pause(&mut self) -> Result<(), SinkError>;
    fn resume(&mut self) -> Result<(), SinkError>;
    fn drain(&mut self) -> Result<(), SinkError>;
    /// Descarta lo encolado sin cerrar el PCM. Deja la pausa como estaba y
    /// no toca el contador de cortes.
    fn flush(&mut self) -> Result<(), SinkError>;
    /// Cuadros aceptados que todavía no sonaron; `None` si no se sabe.
    fn pending_frames(&mut self) -> Option<u64>;
    fn stop(&mut self);
    fn xruns(&self) -> u64;

    /// El flujo propio está en `Running`.
    fn running(&mut self) -> bool {
        true
    }

    /// Solo los sinks de servidor la dan.
    fn evidence(&mut self) -> Option<ServerEvidence> {
        None
    }

    /// Nodo del servidor elegido, si se eligió uno.
    fn server_node(&self) -> Option<&str> {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Point {
    Reserve,
    Open,
    NegotiateRate,
    NegotiateFormat,
    PackProbe,
    WriteAfter,
    Momentary,
    RequestRelease,
    Pause,
    Resume,
    Drain,
    Flush,
    PartialWrite,
    /// Evidencia del dispositivo: `Hz(Some)` es la tasa a la que corre,
    /// `Hz(None)` no se puede leer y `Pass` no hay evidencia.
    DeviceHw,
    /// Estado del flujo: `Hz(None)` es que no está en `Running`.
    DeviceStream,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fault {
    /// Esta vez no pasa nada.
    Pass,
    Fail(SinkError),
    /// En `PartialWrite`: cuántos cuadros completos entran.
    Partial(usize),
    /// En `Momentary`: lo que se lee en lugar de la tasa preparada.
    Hz(Option<f64>),
    /// En las negociaciones: el dato no se informa.
    Unreported,
}

pub trait FaultSource: Send {
    fn next(&mut self, rung: RungId, point: Point) -> Fault;
}

/// Cola de fallos por (escalón, punto). Cola vacía: todo anda.
#[derive(Debug, Default)]
pub struct Script {
    queues: HashMap<(RungId, Point), VecDeque<Fault>>,
}

impl Script {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(mut self, rung: RungId, point: Point, fault: Fault) -> Self {
        self.queues
            .entry((rung, point))
            .or_default()
            .push_back(fault);
        self
    }
}

impl FaultSource for Script {
    fn next(&mut self, rung: RungId, point: Point) -> Fault {
        self.queues
            .get_mut(&(rung, point))
            .and_then(VecDeque::pop_front)
            .unwrap_or(Fault::Pass)
    }
}

/// Dispositivos declarados como dato.
pub struct FakeCaps;

impl FakeCaps {
    /// Q1 Mark II, lo medido: `S32_LE` hasta 384k y altsets `DSD_U32_BE` para
    /// DSD64, DSD128 y DSD256, que sonaron enteros. DoP sin confirmar.
    pub fn q1(momentary_available: bool) -> Caps {
        Caps {
            formats: Caps::uniform(
                &[SampleFormat::S32Le],
                &RateSet::discrete(&[
                    44_100, 48_000, 88_200, 96_000, 176_400, 192_000, 352_800, 384_000,
                ]),
            ),
            max_channels: 2,
            native_dsd: true,
            native_rates: vec![88_200, 176_400, 352_800],
            dop: DopRates::default(),
            degraded_dsd_rates: Vec::new(),
            momentary_available,
        }
    }
}

#[derive(Clone, Copy)]
struct Open {
    rung: RungId,
    rate: u32,
    format: SampleFormat,
    /// Unidades de bloque por cuadro: canales, y en DSD por bytes de palabra.
    frame: usize,
    paused: bool,
}

pub struct FakeSink {
    device: DevicePath,
    caps: Caps,
    faults: Box<dyn FaultSource>,
    open: Option<Open>,
    held: Arc<AtomicBool>,
    data: Vec<u8>,
    xruns: u64,
    /// Cuadros aceptados desde el último vaciado; el falso no consume.
    queued: u64,
    prepares: Arc<AtomicUsize>,
    flushes: Arc<AtomicUsize>,
}

impl FakeSink {
    pub fn new(device: DevicePath, caps: Caps, faults: impl FaultSource + 'static) -> Self {
        Self {
            device,
            caps,
            faults: Box::new(faults),
            open: None,
            held: Arc::new(AtomicBool::new(false)),
            data: Vec::new(),
            xruns: 0,
            queued: 0,
            prepares: Arc::default(),
            flushes: Arc::default(),
        }
    }

    /// Testigo de la retención: sigue legible después de soltar el sink.
    pub fn held(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.held)
    }

    /// Cuántas veces se llamó a `prepare`, haya salido bien o no.
    pub fn prepares(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.prepares)
    }

    /// Cuántos `flush` salieron bien.
    pub fn flushes(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.flushes)
    }

    /// Bytes que el dispositivo falso recibió.
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    fn check(&mut self, rung: RungId, point: Point) -> Result<Fault, SinkError> {
        match self.faults.next(rung, point) {
            Fault::Fail(error) => Err(error),
            other => Ok(other),
        }
    }

    fn negotiate(&mut self, a: &Attempt) -> Result<Prepared, SinkError> {
        self.check(a.rung, Point::RequestRelease)?;
        self.check(a.rung, Point::Reserve)?;
        self.held.store(true, Ordering::SeqCst);
        self.check(a.rung, Point::Open)?;

        let rate_fault = self.check(a.rung, Point::NegotiateRate)?;
        let dsd_rate = a.format.is_dsd() && self.caps.native_rates.contains(&a.rate);
        if !dsd_rate && !self.caps.has_rate(a.rate) {
            return Err(SinkError::new(SinkErrorKind::RateRejected));
        }
        let format_fault = self.check(a.rung, Point::NegotiateFormat)?;
        let supported = if a.format.is_dsd() {
            self.caps.native_dsd && self.caps.native_rates.contains(&a.rate)
        } else {
            self.caps.supports(a.format, a.rate)
        };
        if !supported || a.channels == 0 || a.channels > self.caps.max_channels {
            return Err(SinkError::new(SinkErrorKind::FormatRejected));
        }
        self.check(a.rung, Point::PackProbe)?;

        self.open = Some(Open {
            rung: a.rung,
            rate: a.rate,
            format: a.format,
            frame: a.channels as usize * a.format.dsd_divisor().map_or(1, |bits| bits as usize / 8),
            paused: false,
        });
        Ok(Prepared {
            rate: (rate_fault != Fault::Unreported).then_some(a.rate),
            format: (format_fault != Fault::Unreported).then_some(a.format),
        })
    }

    fn current(&self) -> Result<Open, SinkError> {
        self.open
            .ok_or_else(|| SinkError::with_errno(SinkErrorKind::OpenFailed, EBADFD))
    }

    /// Una pérdida del dispositivo lo suelta; lo demás lo deja como está.
    fn lose_if_gone(&mut self, error: SinkError) -> SinkError {
        if error.kind == SinkErrorKind::Gone {
            self.stop();
        }
        error
    }

    fn set_paused(&mut self, point: Point, paused: bool) -> Result<(), SinkError> {
        let open = self.current()?;
        self.check(open.rung, point)
            .map_err(|e| self.lose_if_gone(e))?;
        self.open = Some(Open { paused, ..open });
        Ok(())
    }
}

pub fn block_matches(block: &SampleBlock<'_>, format: SampleFormat) -> bool {
    match block {
        SampleBlock::S16(_) => format == SampleFormat::S16Le,
        SampleBlock::S24In32(_) => format == SampleFormat::S24Le,
        SampleBlock::S24Packed(b) => format == SampleFormat::S24_3Le && b.len() % 3 == 0,
        SampleBlock::S32(_) => matches!(format, SampleFormat::S32Le | SampleFormat::S32Be),
        SampleBlock::Dsd(_) => format.is_dsd(),
    }
}

impl PcmSink for FakeSink {
    fn device(&self) -> &DevicePath {
        &self.device
    }

    fn prepare(&mut self, attempt: &Attempt) -> Result<Prepared, SinkError> {
        // Un intento nuevo empieza de cero, y uno fallido no retiene nada.
        self.prepares.fetch_add(1, Ordering::SeqCst);
        self.stop();
        self.xruns = 0;
        self.queued = 0;
        self.data.clear();
        match &attempt.target {
            Target::Exclusive(device) if *device == self.device => {}
            Target::Exclusive(_) => return Err(SinkError::new(SinkErrorKind::Gone)),
            // El servidor es otro sink: llega en el paso 3.
            Target::Server => return Err(SinkError::new(SinkErrorKind::OpenFailed)),
        }
        self.negotiate(attempt).inspect_err(|_| self.stop())
    }

    fn write(&mut self, block: &SampleBlock<'_>) -> Result<Written, SinkError> {
        let open = self.current()?;
        if open.paused {
            return Err(SinkError::with_errno(SinkErrorKind::OpenFailed, EBADFD));
        }
        // Un bloque con un cuadro cortado dejaría un canal huérfano.
        if !block_matches(block, open.format) || block.samples() % open.frame != 0 {
            return Err(SinkError::new(SinkErrorKind::PackFailed));
        }
        match self.check(open.rung, Point::WriteAfter) {
            // El xrun se cuenta y la escritura sigue.
            Err(e) if e.kind == SinkErrorKind::Xrun => self.xruns += 1,
            Err(e) => return Err(self.lose_if_gone(e)),
            Ok(_) => {}
        }
        let partial = self
            .check(open.rung, Point::PartialWrite)
            .map_err(|e| self.lose_if_gone(e))?;
        let samples = match partial {
            Fault::Partial(frames) => frames.min(block.samples() / open.frame) * open.frame,
            _ => block.samples(),
        };
        let bytes = block.to_bytes();
        let width = bytes.len().checked_div(block.samples()).unwrap_or(0);
        self.data.extend_from_slice(&bytes[..samples * width]);
        self.queued += (samples / open.frame) as u64;
        Ok(Written { samples })
    }

    fn momentary_hz(&mut self) -> Option<f64> {
        let open = self.open?;
        if !self.caps.momentary_available || open.paused {
            return None;
        }
        match self.faults.next(open.rung, Point::Momentary) {
            Fault::Hz(hz) => hz,
            Fault::Fail(e) => {
                self.lose_if_gone(e);
                None
            }
            _ => Some(f64::from(open.rate)),
        }
    }

    fn pause(&mut self) -> Result<(), SinkError> {
        self.set_paused(Point::Pause, true)
    }

    fn resume(&mut self) -> Result<(), SinkError> {
        self.set_paused(Point::Resume, false)
    }

    fn drain(&mut self) -> Result<(), SinkError> {
        let open = self.current()?;
        self.check(open.rung, Point::Drain)
            .map_err(|e| self.lose_if_gone(e))?;
        self.queued = 0;
        self.open = Some(Open {
            paused: false,
            ..open
        });
        Ok(())
    }

    fn flush(&mut self) -> Result<(), SinkError> {
        let open = self.current()?;
        self.check(open.rung, Point::Flush)
            .map_err(|e| self.lose_if_gone(e))?;
        self.queued = 0;
        self.flushes.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }

    fn pending_frames(&mut self) -> Option<u64> {
        self.open.map(|_| self.queued)
    }

    fn stop(&mut self) {
        self.open = None;
        self.held.store(false, Ordering::SeqCst);
    }

    fn xruns(&self) -> u64 {
        self.xruns
    }

    fn running(&mut self) -> bool {
        let Some(open) = self.open else { return false };
        !open.paused && self.faults.next(open.rung, Point::DeviceStream) != Fault::Hz(None)
    }

    fn evidence(&mut self) -> Option<ServerEvidence> {
        let open = self.open?;
        match self.faults.next(open.rung, Point::DeviceHw) {
            Fault::Hz(Some(hz)) if hz as u32 == open.rate => Some(ServerEvidence::Matches),
            Fault::Hz(Some(hz)) => Some(ServerEvidence::Resampled(hz as u32)),
            Fault::Hz(None) => Some(ServerEvidence::Unreadable),
            _ => None,
        }
    }
}

impl Drop for FakeSink {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const R: RungId = RungId::Exact;

    fn q1() -> DevicePath {
        DevicePath("hw:CARD=Q1,DEV=0".into())
    }

    fn attempt() -> Attempt {
        Attempt {
            rung: R,
            target: Target::Exclusive(q1()),
            rate: 44_100,
            format: SampleFormat::S32Le,
            channels: 2,
            resampler: None,
            dsp: DspState::default(),
        }
    }

    fn sink(script: Script) -> FakeSink {
        FakeSink::new(q1(), FakeCaps::q1(true), script)
    }

    fn open(script: Script) -> FakeSink {
        let mut s = sink(script);
        s.prepare(&attempt()).unwrap();
        s
    }

    fn fail(kind: SinkErrorKind) -> Fault {
        Fault::Fail(SinkError::new(kind))
    }

    const BLOCK: SampleBlock<'static> = SampleBlock::S32(&[1, 2, 3, 4]);

    #[test]
    fn only_the_kernel_ebusy_means_someone_else() {
        assert!(SinkError::with_errno(SinkErrorKind::Busy, 16).busy_elsewhere());
        assert!(!SinkError::new(SinkErrorKind::Busy).busy_elsewhere());
        assert!(!SinkError::with_errno(SinkErrorKind::OpenFailed, 16).busy_elsewhere());
    }

    #[test]
    fn fails_twice_and_opens_on_the_third() {
        let busy = Fault::Fail(SinkError::with_errno(SinkErrorKind::Busy, 16));
        let mut s = sink(
            Script::new()
                .push(R, Point::Open, busy)
                .push(R, Point::Open, busy),
        );
        for _ in 0..2 {
            assert_eq!(s.prepare(&attempt()).unwrap_err().kind, SinkErrorKind::Busy);
            assert!(!s.held().load(Ordering::SeqCst));
        }
        assert!(s.prepare(&attempt()).is_ok());
        assert!(s.held().load(Ordering::SeqCst));
    }

    #[test]
    fn faults_are_per_rung() {
        let script = Script::new().push(RungId::Resampled, Point::Open, fail(SinkErrorKind::Busy));
        assert!(sink(script).prepare(&attempt()).is_ok());
    }

    #[test]
    fn every_prepare_point_can_fail() {
        for point in [
            Point::RequestRelease,
            Point::Reserve,
            Point::Open,
            Point::NegotiateRate,
            Point::NegotiateFormat,
            Point::PackProbe,
        ] {
            let mut s = sink(Script::new().push(R, point, fail(SinkErrorKind::OpenFailed)));
            assert!(s.prepare(&attempt()).is_err(), "{point:?}");
            assert!(!s.held().load(Ordering::SeqCst), "{point:?}");
        }
    }

    #[test]
    fn q1_takes_only_s32_up_to_384k() {
        let mut a = attempt();
        a.format = SampleFormat::S24_3Le;
        let err = sink(Script::new()).prepare(&a).unwrap_err();
        assert_eq!(err.kind, SinkErrorKind::FormatRejected);
        let mut a = attempt();
        a.rate = 705_600;
        let err = sink(Script::new()).prepare(&a).unwrap_err();
        assert_eq!(err.kind, SinkErrorKind::RateRejected);
        assert!(FakeCaps::q1(true).degraded_dsd_rates.is_empty());

        let rates = FakeCaps::q1(true).formats[0].rates.clone();
        assert_eq!(rates.nearest(44_100), Some(44_100));
        assert_eq!(rates.nearest(768_000), Some(384_000));
        assert_eq!(rates.nearest(46_050), Some(48_000));
        assert_eq!(RateSet::default().nearest(44_100), None);
        let stepped = RateSet(vec![RateInterval {
            min: 8_000,
            max: 50_000,
            step: 8_000,
        }]);
        assert!(stepped.contains(16_000) && !stepped.contains(20_000));
        assert_eq!(stepped.nearest(19_000), Some(16_000));
        assert_eq!(stepped.nearest(96_000), Some(48_000));

        for target in [Target::Server, Target::Exclusive(DevicePath("hw:9".into()))] {
            let mut a = attempt();
            a.target = target;
            assert!(sink(Script::new()).prepare(&a).is_err());
        }
    }

    #[test]
    fn unreported_hw_params_are_none() {
        let script = Script::new()
            .push(R, Point::NegotiateRate, Fault::Unreported)
            .push(R, Point::NegotiateFormat, Fault::Unreported);
        let p = sink(script).prepare(&attempt()).unwrap();
        assert_eq!(
            p,
            Prepared {
                rate: None,
                format: None
            }
        );
    }

    #[test]
    fn packed_block_reaches_the_device_untouched() {
        use crate::packer::{Packer, SourceBlock};
        let mut s = open(Script::new());
        let mut packer = Packer::new(SampleFormat::S32Le, SourceDepth::Integer(16)).unwrap();
        let mut block = SampleBlock::S16(&[]);
        packer
            .pack(&SourceBlock::S16(&[1, -1]), &mut block)
            .unwrap();
        assert_eq!(s.write(&block).unwrap(), Written { samples: 2 });
        assert_eq!(s.data(), [0, 0, 1, 0, 0, 0, 0xFF, 0xFF]);
    }

    #[test]
    fn wrong_block_is_pack_failed() {
        let err = open(Script::new())
            .write(&SampleBlock::S16(&[1]))
            .unwrap_err();
        assert_eq!(err.kind, SinkErrorKind::PackFailed);
    }

    #[test]
    fn partial_write_reports_what_went_in() {
        let mut s = open(Script::new().push(R, Point::PartialWrite, Fault::Partial(1)));
        assert_eq!(s.write(&BLOCK).unwrap().samples, 2);
        assert_eq!(s.data().len(), 8);
        assert_eq!(s.write(&BLOCK).unwrap().samples, 4);
        let orphan = s.write(&SampleBlock::S32(&[1, 2, 3])).unwrap_err();
        assert_eq!(orphan.kind, SinkErrorKind::PackFailed);
    }

    #[test]
    fn xrun_is_counted_not_failed() {
        let mut s = open(Script::new().push(R, Point::WriteAfter, fail(SinkErrorKind::Xrun)));
        assert_eq!(s.write(&BLOCK).unwrap().samples, 4);
        assert_eq!(s.xruns(), 1);
        assert_eq!(SinkError::new(SinkErrorKind::Xrun).to_failure(), None);
    }

    #[test]
    fn device_gone_after_some_writes_releases_it() {
        let script = Script::new().push(R, Point::WriteAfter, Fault::Pass).push(
            R,
            Point::WriteAfter,
            fail(SinkErrorKind::Gone),
        );
        let mut s = open(script);
        assert!(s.write(&BLOCK).is_ok());
        assert_eq!(s.write(&BLOCK).unwrap_err().kind, SinkErrorKind::Gone);
        assert!(!s.held().load(Ordering::SeqCst));
    }

    #[test]
    fn momentary_follows_availability_and_script() {
        let mut s = open(Script::new().push(R, Point::Momentary, Fault::Hz(Some(48_000.0))));
        assert_eq!(s.momentary_hz(), Some(48_000.0));
        assert_eq!(s.momentary_hz(), Some(44_100.0));
        let mut s = FakeSink::new(q1(), FakeCaps::q1(false), Script::new());
        s.prepare(&attempt()).unwrap();
        assert_eq!(s.momentary_hz(), None);
    }

    #[test]
    fn pause_keeps_the_device_and_resume_writes_again() {
        let mut s = open(Script::new());
        s.pause().unwrap();
        assert!(s.held().load(Ordering::SeqCst));
        assert!(s.write(&BLOCK).is_err());
        s.resume().unwrap();
        assert!(s.write(&BLOCK).is_ok());
    }

    #[test]
    fn stop_and_drop_release_at_once() {
        let mut s = open(Script::new());
        let held = s.held();
        s.stop();
        assert!(!held.load(Ordering::SeqCst));
        s.prepare(&attempt()).unwrap();
        drop(s);
        assert!(!held.load(Ordering::SeqCst));
    }

    #[test]
    fn pause_resume_and_drain_can_fail() {
        let script = Script::new()
            .push(R, Point::Pause, fail(SinkErrorKind::Busy))
            .push(R, Point::Resume, fail(SinkErrorKind::Busy))
            .push(R, Point::Drain, fail(SinkErrorKind::Busy));
        let mut s = open(script);
        assert!(s.pause().is_err());
        assert!(s.resume().is_err());
        assert!(s.drain().is_err());
        assert!(s.held().load(Ordering::SeqCst));
    }

    #[test]
    fn errors_map_to_reasons() {
        use SinkErrorKind::*;
        for (kind, reason) in [
            (Busy, Reason::DeviceBusy),
            (Gone, Reason::DeviceGone),
            (OpenFailed, Reason::DeviceOpenFailed),
            (PackFailed, Reason::PackFailed),
            (ReserveDenied, Reason::DeviceReservedByOther),
            (
                ReleaseTimeout { waited_ms: 3000 },
                Reason::DeviceReservedByOther,
            ),
            (RateRejected, Reason::RateRejected),
            (FormatRejected, Reason::FormatRejected),
        ] {
            assert_eq!(SinkError::new(kind).to_failure().unwrap().reason, reason);
        }
    }

    #[test]
    fn release_timeout_detail_has_the_milliseconds() {
        let e = SinkError::new(SinkErrorKind::ReleaseTimeout { waited_ms: 3000 });
        assert_eq!(e.to_failure().unwrap().detail.as_deref(), Some("3000 ms"));
    }

    #[test]
    fn flush_discards_the_queue_without_reopening() {
        let mut s = open(Script::new());
        let (prepares, flushes) = (s.prepares(), s.flushes());
        s.write(&SampleBlock::S32(&[1, 2, 3, 4])).unwrap();
        assert_eq!(s.pending_frames(), Some(2));
        s.pause().unwrap();
        s.flush().unwrap();
        assert_eq!(s.pending_frames(), Some(0));
        // Sigue retenido y en pausa, sin otro prepare.
        assert!(s.held().load(Ordering::SeqCst));
        assert!(s.write(&SampleBlock::S32(&[0, 0])).is_err());
        assert_eq!(prepares.load(Ordering::SeqCst), 1);
        assert_eq!(flushes.load(Ordering::SeqCst), 1);
        s.stop();
        assert!(s.flush().is_err());
        assert_eq!(s.pending_frames(), None);
    }
}
