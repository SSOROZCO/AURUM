// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (C) 2026 Orozco Sergio Sebastián — https://github.com/SSOROZCO/AURUM
// Parte de AURUM. Hecho en Mendoza, Argentina. Mate, los Andes y buen oído.
// src/alsa_sink.rs
//! El sink ALSA real: PCM exclusivo sobre `hw:`. Todavía sin conectar al motor
//! de la app.
//!
//! Todo error de ALSA sale textual por `stderr` y viaja en el `SinkError`.
//! `close` bloquea unos 200 ms en el Q1, así que lo hace un único hilo
//! cerrador: `stop` vuelve al instante y `prepare` espera el cierre pendiente
//! de su dispositivo antes de abrir.
#![allow(dead_code)]

use std::collections::HashMap;
use std::path::Path;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use alsa::pcm::{Access, Format, Frames, HwParams, PCM, State};
use alsa::{Direction, ValueOr};

use crate::hal::{
    Attempt, DevicePath, Got, PcmSink, Prepared, SinkError, SinkErrorKind, Target, Written,
    block_matches,
};
use crate::packer::SampleBlock;
use crate::probe::{PROC_ASOUND, SampleFormat, parse_momentary_freq};

const ENOENT: i32 = 2;
const ENXIO: i32 = 6;
const EAGAIN: i32 = 11;
const EBUSY: i32 = 16;
const ENODEV: i32 = 19;
const EINVAL: i32 = 22;
const EPIPE: i32 = 32;
const EBADFD: i32 = 77;
const ESTRPIPE: i32 = 86;

/// Unos 23 ms a 44,1k: cada cuánto despierta el que escribe. El Q1 lo
/// concedió exacto.
pub const PERIOD: Frames = 1_024;
/// Ocho períodos, unos 186 ms a 44,1k de margen contra un corte. A tasas altas
/// el mismo número de cuadros dura menos.
pub const BUFFER: Frames = 8_192;
/// Diez veces lo que tardó el `close` medido.
pub const CLOSE_WAIT_LIMIT: Duration = Duration::from_secs(2);
/// Sin un solo cuadro aceptado en este tiempo, el dispositivo no consume.
const STALL_LIMIT: Duration = Duration::from_secs(2);
const WAIT_MS: u32 = 100;
/// Cortes seguidos sin avanzar antes de rendirse.
const MAX_STUCK_XRUNS: u32 = 8;

const AMBIGUOUS: &str = "ALSA no distingue si rechazó la tasa o el formato";

/// En qué momento falló la llamada.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Open,
    Negotiate,
    Write,
    Control,
}

/// De errno a tipo de error. Pura.
pub fn classify(stage: Stage, errno: i32) -> SinkErrorKind {
    match errno {
        EBUSY => SinkErrorKind::Busy,
        ENODEV | ENOENT | ENXIO => SinkErrorKind::Gone,
        EPIPE => SinkErrorKind::Xrun,
        EINVAL if stage == Stage::Negotiate => SinkErrorKind::RateRejected,
        // No hay un tipo para E/S genérica: cae acá, con su errno.
        _ => SinkErrorKind::OpenFailed,
    }
}

/// El `SinkError` completo de una llamada fallida. Pura.
pub fn sink_error(stage: Stage, call: &'static str, errno: i32) -> SinkError {
    let error = SinkError::with_errno(classify(stage, errno), errno).during(call);
    if stage == Stage::Negotiate && errno == EINVAL {
        error.noted(AMBIGUOUS)
    } else {
        error
    }
}

/// Imprime el error de ALSA tal cual y lo traduce.
pub fn failed(stage: Stage, error: alsa::Error) -> SinkError {
    eprintln!("alsa_sink: {stage:?}: {error}");
    sink_error(stage, error.func(), error.errno())
}

pub fn alsa_format(format: SampleFormat) -> Option<Format> {
    match format {
        SampleFormat::S16Le => Some(Format::S16LE),
        SampleFormat::S24Le => Some(Format::S24LE),
        SampleFormat::S24_3Le => Some(Format::S243LE),
        SampleFormat::S32Le => Some(Format::S32LE),
        SampleFormat::S32Be => Some(Format::S32BE),
        SampleFormat::DsdU32Be => Some(Format::DSDU32BE),
        _ => None,
    }
}

pub fn sample_format(format: Format) -> SampleFormat {
    [
        SampleFormat::S16Le,
        SampleFormat::S24Le,
        SampleFormat::S24_3Le,
        SampleFormat::S32Le,
        SampleFormat::S32Be,
        SampleFormat::DsdU32Be,
    ]
    .into_iter()
    .find(|&f| alsa_format(f) == Some(format))
    .unwrap_or(SampleFormat::Unknown)
}

/// Decide si lo leído de vuelta sirve. Pura. Con otro formato o a otra tasa
/// no se arranca: el intento falla y la escalera prueba el siguiente.
///
/// Una tasa sin informar no rechaza (el veredicto lo dice); un formato sin
/// informar sí, porque no se puede escribir a ciegas.
fn check_readback(rate: u32, format: SampleFormat, got: &Prepared) -> Result<(), SinkError> {
    let rejected = |kind| SinkError::new(kind).during("snd_pcm_hw_params_current");
    match got.format {
        Some(f) if f == format => {}
        Some(f) => return Err(rejected(SinkErrorKind::FormatRejected).got(Got::Format(f))),
        None => {
            return Err(rejected(SinkErrorKind::FormatRejected).noted("no informa el formato"));
        }
    }
    match got.rate {
        Some(hz) if hz != rate => Err(rejected(SinkErrorKind::RateRejected).got(Got::Rate(hz))),
        _ => Ok(()),
    }
}

pub fn sample_bytes(format: SampleFormat) -> usize {
    match format {
        SampleFormat::S16Le => 2,
        SampleFormat::S24_3Le => 3,
        _ => 4,
    }
}

type Job = Box<dyn FnOnce() + Send>;
type Pending = Arc<(Mutex<HashMap<String, usize>>, Condvar)>;

/// Un hilo, una cola, y la cuenta de cierres pendientes por dispositivo.
pub struct Closer {
    queue: Sender<(String, Job)>,
    pending: Pending,
}

fn finish(pending: &Pending, key: &str) {
    let (map, done) = &**pending;
    let mut map = map.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(n) = map.get_mut(key) {
        *n -= 1;
        if *n == 0 {
            map.remove(key);
        }
    }
    done.notify_all();
}

impl Closer {
    fn spawn() -> Self {
        let (queue, jobs) = channel::<(String, Job)>();
        let pending: Pending = Arc::default();
        let seen = Arc::clone(&pending);
        let thread = std::thread::Builder::new()
            .name("aurum-alsa-close".into())
            .spawn(move || {
                for (key, job) in jobs {
                    job();
                    finish(&seen, &key);
                }
            });
        if let Err(e) = thread {
            // Sin hilo, `send` falla y el cierre se hace en el que llama.
            eprintln!("alsa_sink: no se pudo crear el hilo cerrador: {e}");
        }
        Self { queue, pending }
    }

    pub fn close(&self, key: &str, job: impl FnOnce() + Send + 'static) {
        {
            let mut map = self
                .pending
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            *map.entry(key.to_string()).or_insert(0) += 1;
        }
        if let Err(unsent) = self.queue.send((key.to_string(), Box::new(job))) {
            eprintln!("alsa_sink: el hilo cerrador no responde; cierro acá");
            (unsent.0.1)();
            finish(&self.pending, key);
        }
    }

    /// `false` si a `limit` todavía queda un cierre pendiente de `key`.
    pub fn wait(&self, key: &str, limit: Duration) -> bool {
        let (map, done) = &*self.pending;
        let map = map.lock().unwrap_or_else(PoisonError::into_inner);
        let (map, _) = done
            .wait_timeout_while(map, limit, |m| m.contains_key(key))
            .unwrap_or_else(PoisonError::into_inner);
        !map.contains_key(key)
    }
}

pub fn closer() -> &'static Closer {
    static CLOSER: OnceLock<Closer> = OnceLock::new();
    CLOSER.get_or_init(Closer::spawn)
}

/// Escribe todos los bytes, esperando al dispositivo. Cuenta los cortes y
/// devuelve las muestras que entraron (bytes si es DSD).
pub fn write_frames(
    pcm: &PCM,
    format: SampleFormat,
    channels: usize,
    bytes: &[u8],
    xruns: &mut u64,
) -> Result<Written, SinkError> {
    let frame = sample_bytes(format) * channels;
    let (mut done, mut stuck) = (0usize, 0u32);
    let mut progress = Instant::now();
    let mut fatal = None;

    while done < bytes.len() {
        let result = pcm.io_bytes().writei(&bytes[done..]);
        let error = match result {
            Ok(0) => None,
            Ok(frames) => {
                done += frames * frame;
                stuck = 0;
                progress = Instant::now();
                continue;
            }
            Err(e) => Some(e),
        };
        match error.map(|e| (e.errno(), e)) {
            // Búfer lleno: se espera al dispositivo.
            None | Some((EAGAIN, _)) => {
                // Un error de `wait` lo vuelve a dar el próximo `writei`.
                if let Err(e) = pcm.wait(Some(WAIT_MS)) {
                    eprintln!("alsa_sink: wait: {e}");
                }
            }
            Some((errno @ (EPIPE | ESTRPIPE), e)) => {
                if errno == EPIPE {
                    *xruns += 1;
                    eprintln!("alsa_sink: corte {} ({e}); repreparo", *xruns);
                } else {
                    eprintln!("alsa_sink: suspendido ({e}); repreparo");
                }
                stuck += 1;
                if let Err(e) = pcm.prepare() {
                    fatal = Some(failed(Stage::Write, e));
                    break;
                }
                if stuck > MAX_STUCK_XRUNS {
                    fatal = Some(sink_error(Stage::Write, "snd_pcm_writei", errno));
                    break;
                }
            }
            Some((_, e)) => {
                fatal = Some(failed(Stage::Write, e));
                break;
            }
        }
        if progress.elapsed() > STALL_LIMIT {
            eprintln!("alsa_sink: el dispositivo no consume");
            // Lo que ya entró se informa; si no entró nada, es un error.
            if done == 0 {
                fatal = Some(
                    SinkError::new(SinkErrorKind::OpenFailed)
                        .during("snd_pcm_writei")
                        .noted("el dispositivo no consume"),
                );
            }
            break;
        }
    }

    // En DSD las muestras son bytes, como en `SampleBlock::Dsd`.
    let samples = if format.is_dsd() {
        done
    } else {
        done / sample_bytes(format)
    };
    match fatal {
        Some(error) => Err(error),
        None => Ok(Written { samples }),
    }
}

/// Espera a que suene lo que queda, en un PCM sin bloqueo.
pub fn drain_pcm(pcm: &PCM, rate: u32) -> Result<(), SinkError> {
    let queued = Duration::from_secs_f64(BUFFER as f64 / f64::from(rate.max(1)));
    let started = Instant::now();
    // Sin bloqueo, `drain` contesta EAGAIN y sigue por su cuenta.
    match pcm.drain() {
        Ok(()) => return Ok(()),
        Err(e) if e.errno() == EAGAIN => {}
        // El búfer ya se vació solo: no queda nada por sonar.
        Err(e) if e.errno() == EPIPE => {
            eprintln!("alsa_sink: drain: {e}; el búfer ya estaba vacío");
            return Ok(());
        }
        Err(e) => return Err(failed(Stage::Control, e)),
    }
    while pcm.state() == State::Draining {
        if started.elapsed() > queued + STALL_LIMIT {
            return Err(SinkError::new(SinkErrorKind::OpenFailed)
                .during("snd_pcm_drain")
                .noted("no terminó a tiempo"));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    if pcm.state() == State::Disconnected {
        return Err(sink_error(Stage::Control, "snd_pcm_drain", ENODEV));
    }
    Ok(())
}

/// Descarta lo encolado y deja el mismo PCM listo para escribir. Los
/// parámetros de hardware y el umbral de arranque se conservan.
pub fn flush_pcm(pcm: &PCM) -> Result<(), SinkError> {
    pcm.drop()
        .and_then(|()| pcm.prepare())
        .map_err(|e| failed(Stage::Control, e))
}

/// Cuadros que faltan sonar según ALSA. Por un plug incluye su latencia.
pub fn pending_pcm(pcm: &PCM) -> Option<u64> {
    match pcm.state() {
        State::Prepared | State::Running | State::Paused | State::Draining => {
            pcm.delay().ok().map(|frames| frames.max(0) as u64)
        }
        // Drenado o cortado: no queda nada por sonar.
        State::Setup | State::XRun => Some(0),
        _ => None,
    }
}

/// El PCM abierto y lo que se pidió.
struct Open {
    pcm: PCM,
    format: SampleFormat,
    channels: usize,
    rate: u32,
    can_pause: bool,
    card: Option<(u32, u32)>,
    paused: bool,
}

pub struct AlsaSink {
    device: DevicePath,
    open: Option<Open>,
    xruns: u64,
}

pub fn not_open(call: &'static str) -> SinkError {
    SinkError::with_errno(SinkErrorKind::OpenFailed, EBADFD)
        .during(call)
        .noted("no hay un PCM preparado")
}

/// Fija los parámetros y devuelve lo que ALSA dice que quedó.
fn negotiate(pcm: &PCM, format: Format, attempt: &Attempt) -> alsa::Result<Prepared> {
    {
        let hwp = HwParams::any(pcm)?;
        hwp.set_rate_resample(false)?;
        hwp.set_access(Access::RWInterleaved)?;
        hwp.set_format(format)?;
        hwp.set_channels(attempt.channels)?;
        hwp.set_rate(attempt.rate, ValueOr::Nearest)?;
        hwp.set_period_size_near(PERIOD, ValueOr::Nearest)?;
        hwp.set_buffer_size_near(BUFFER)?;
        pcm.hw_params(&hwp)?;
    }
    let got = pcm.hw_params_current()?;
    // Arranca recién con el búfer lleno.
    let swp = pcm.sw_params_current()?;
    swp.set_start_threshold(got.get_buffer_size()?)?;
    pcm.sw_params(&swp)?;

    let report = |what: &str, e: alsa::Error| eprintln!("alsa_sink: no informa {what}: {e}");
    Ok(Prepared {
        rate: got.get_rate().map_err(|e| report("tasa", e)).ok(),
        format: got
            .get_format()
            .map_err(|e| report("formato", e))
            .ok()
            .map(sample_format),
    })
}

/// Manda el PCM al hilo cerrador.
pub fn release(device: &str, pcm: PCM) {
    closer().close(device, move || {
        // Sin configurar no hay nada que cortar: `drop` daría EBADFD.
        if pcm.state() != State::Open
            && let Err(e) = pcm.drop()
        {
            eprintln!("alsa_sink: drop: {e}");
        }
        drop(pcm);
    });
}

impl AlsaSink {
    pub fn new(device: DevicePath) -> Self {
        Self {
            device,
            open: None,
            xruns: 0,
        }
    }

    /// Si el dispositivo se fue, se suelta.
    fn lose_if_gone(&mut self, error: SinkError) -> SinkError {
        if error.kind == SinkErrorKind::Gone {
            self.stop();
        }
        error
    }

    fn write_bytes(&mut self, bytes: &[u8]) -> Result<Written, SinkError> {
        let open = self.open.as_ref().ok_or_else(|| not_open("write"))?;
        write_frames(
            &open.pcm,
            open.format,
            open.channels,
            bytes,
            &mut self.xruns,
        )
        .map_err(|e| self.lose_if_gone(e))
    }
}

impl PcmSink for AlsaSink {
    fn device(&self) -> &DevicePath {
        &self.device
    }

    fn prepare(&mut self, attempt: &Attempt) -> Result<Prepared, SinkError> {
        // Primero se suelta lo propio: nunca abrir contra nuestro PCM.
        self.stop();
        self.xruns = 0;
        match &attempt.target {
            Target::Exclusive(device) if *device == self.device => {}
            Target::Exclusive(_) => return Err(SinkError::new(SinkErrorKind::Gone)),
            Target::Server => return Err(SinkError::new(SinkErrorKind::OpenFailed)),
        }
        let Some(format) = alsa_format(attempt.format) else {
            return Err(SinkError::new(SinkErrorKind::FormatRejected));
        };
        if !closer().wait(&self.device.0, CLOSE_WAIT_LIMIT) {
            return Err(SinkError::new(SinkErrorKind::Busy)
                .noted("nuestro cierre anterior sigue pendiente tras 2 s"));
        }
        let pcm = PCM::new(&self.device.0, Direction::Playback, true)
            .map_err(|e| failed(Stage::Open, e))?;
        let prepared = match negotiate(&pcm, format, attempt) {
            Ok(p) => p,
            Err(e) => {
                let error = failed(Stage::Negotiate, e);
                release(&self.device.0, pcm);
                return Err(error);
            }
        };
        if let Err(error) = check_readback(attempt.rate, attempt.format, &prepared) {
            eprintln!("alsa_sink: lo leído de vuelta no es lo pedido: {error:?}");
            release(&self.device.0, pcm);
            return Err(error);
        }
        let can_pause = pcm.hw_params_current().is_ok_and(|h| h.can_pause());
        let card = match pcm.info() {
            Ok(i) => u32::try_from(i.get_card())
                .ok()
                .map(|c| (c, i.get_device())),
            Err(e) => {
                eprintln!("alsa_sink: info: {e}");
                None
            }
        };
        self.open = Some(Open {
            pcm,
            format: attempt.format,
            channels: attempt.channels as usize,
            rate: attempt.rate,
            can_pause,
            card,
            paused: false,
        });
        Ok(prepared)
    }

    fn write(&mut self, block: &SampleBlock<'_>) -> Result<Written, SinkError> {
        let open = self.open.as_ref().ok_or_else(|| not_open("write"))?;
        if open.paused {
            return Err(not_open("write").noted("en pausa"));
        }
        let bytes = block.to_bytes();
        let frame = sample_bytes(open.format) * open.channels;
        if !block_matches(block, open.format) || bytes.len() % frame != 0 {
            return Err(SinkError::new(SinkErrorKind::PackFailed));
        }
        self.write_bytes(&bytes)
    }

    /// Solo con el PCM corriendo: detenido o en pausa no hay qué medir.
    fn momentary_hz(&mut self) -> Option<f64> {
        let open = self.open.as_ref()?;
        if open.pcm.state() != State::Running {
            return None;
        }
        let (card, device) = open.card?;
        let path = Path::new(PROC_ASOUND).join(format!("card{card}/stream{device}"));
        match std::fs::read_to_string(&path) {
            Ok(text) => parse_momentary_freq(&text),
            Err(e) => {
                eprintln!("alsa_sink: {}: {e}", path.display());
                None
            }
        }
    }

    fn pause(&mut self) -> Result<(), SinkError> {
        let open = self.open.as_mut().ok_or_else(|| not_open("pause"))?;
        // Antes de arrancar no suena nada: alcanza con no escribir.
        if open.pcm.state() == State::Running {
            if !open.can_pause {
                return Err(not_open("pause").noted("el dispositivo no admite pausa"));
            }
            if let Err(e) = open.pcm.pause(true) {
                let error = failed(Stage::Control, e);
                return Err(self.lose_if_gone(error));
            }
        }
        open.paused = true;
        Ok(())
    }

    fn resume(&mut self) -> Result<(), SinkError> {
        let open = self.open.as_mut().ok_or_else(|| not_open("resume"))?;
        let result = match open.pcm.state() {
            State::Paused => open.pcm.pause(false),
            State::Suspended => {
                eprintln!("alsa_sink: suspendido; repreparo");
                open.pcm.prepare()
            }
            _ => Ok(()),
        };
        let result = match result {
            Err(e) if e.errno() == ESTRPIPE => {
                eprintln!("alsa_sink: {e}; repreparo");
                open.pcm.prepare()
            }
            other => other,
        };
        match result {
            Ok(()) => {
                open.paused = false;
                Ok(())
            }
            Err(e) => {
                let error = failed(Stage::Control, e);
                Err(self.lose_if_gone(error))
            }
        }
    }

    /// Fin natural del tema: espera a que suene lo que queda.
    fn drain(&mut self) -> Result<(), SinkError> {
        self.resume()?;
        let open = self.open.as_ref().ok_or_else(|| not_open("drain"))?;
        drain_pcm(&open.pcm, open.rate).map_err(|e| self.lose_if_gone(e))
    }

    fn flush(&mut self) -> Result<(), SinkError> {
        let open = self.open.as_ref().ok_or_else(|| not_open("flush"))?;
        flush_pcm(&open.pcm).map_err(|e| self.lose_if_gone(e))
    }

    fn pending_frames(&mut self) -> Option<u64> {
        pending_pcm(&self.open.as_ref()?.pcm)
    }

    /// Vuelve al instante: el `close` lo hace el hilo cerrador. Sin `drain`.
    fn stop(&mut self) {
        if let Some(open) = self.open.take() {
            release(&self.device.0, open.pcm);
        }
    }

    fn xruns(&self) -> u64 {
        self.xruns
    }

    fn running(&mut self) -> bool {
        self.open
            .as_ref()
            .is_some_and(|o| o.pcm.state() == State::Running)
    }
}

impl Drop for AlsaSink {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hal::{DspState, RungId};

    fn attempt(device: &str, format: SampleFormat) -> Attempt {
        Attempt {
            rung: RungId::Exact,
            target: Target::Exclusive(DevicePath(device.into())),
            rate: 44_100,
            format,
            channels: 2,
            resampler: None,
            dsp: DspState::default(),
        }
    }

    /// El PCM `null` de ALSA: recorre el código sin hardware.
    fn null(format: SampleFormat) -> (AlsaSink, Prepared) {
        let mut sink = AlsaSink::new(DevicePath("null".into()));
        let prepared = sink.prepare(&attempt("null", format)).unwrap();
        (sink, prepared)
    }

    #[test]
    fn busy_is_busy_at_any_stage() {
        for stage in [Stage::Open, Stage::Negotiate, Stage::Write, Stage::Control] {
            assert_eq!(classify(stage, EBUSY), SinkErrorKind::Busy);
        }
    }

    #[test]
    fn a_missing_device_is_gone() {
        for errno in [ENODEV, ENOENT, ENXIO] {
            assert_eq!(classify(Stage::Open, errno), SinkErrorKind::Gone);
            assert_eq!(classify(Stage::Write, errno), SinkErrorKind::Gone);
        }
    }

    #[test]
    fn epipe_is_xrun() {
        assert_eq!(classify(Stage::Write, EPIPE), SinkErrorKind::Xrun);
    }

    #[test]
    fn einval_in_negotiation_declares_the_ambiguity() {
        let e = sink_error(Stage::Negotiate, "snd_pcm_hw_params", EINVAL);
        assert_eq!(e.kind, SinkErrorKind::RateRejected);
        let detail = e.to_failure().unwrap().detail.unwrap();
        assert!(detail.contains("errno 22"), "{detail}");
        assert!(detail.contains("snd_pcm_hw_params"), "{detail}");
        assert!(detail.contains(AMBIGUOUS), "{detail}");
    }

    #[test]
    fn einval_elsewhere_and_unknown_errnos_are_open_failed() {
        assert_eq!(classify(Stage::Open, EINVAL), SinkErrorKind::OpenFailed);
        assert_eq!(classify(Stage::Write, EINVAL), SinkErrorKind::OpenFailed);
        assert_eq!(classify(Stage::Control, 5), SinkErrorKind::OpenFailed);
        assert_eq!(sink_error(Stage::Open, "x", EINVAL).note, None);
    }

    #[test]
    fn dsd_u32_be_is_written_and_counted_in_bytes() {
        let (mut sink, prepared) = null(SampleFormat::DsdU32Be);
        assert_eq!(prepared.format, Some(SampleFormat::DsdU32Be));
        let written = sink.write(&SampleBlock::Dsd(&[0x55; 32])).unwrap();
        assert_eq!(written.samples, 32);
        // Medio cuadro no entra.
        assert!(sink.write(&SampleBlock::Dsd(&[0x55; 4])).is_err());
    }

    #[test]
    fn pcm_formats_map_both_ways_and_dsd_does_not() {
        use SampleFormat::*;
        for f in [S16Le, S24Le, S24_3Le, S32Le, S32Be] {
            assert_eq!(sample_format(alsa_format(f).unwrap()), f);
        }
        assert!(alsa_format(DsdU32Le).is_none());
        assert_eq!(sample_format(Format::FloatLE), Unknown);
    }

    fn readback(rate: Option<u32>, format: Option<SampleFormat>) -> Result<(), SinkError> {
        check_readback(44_100, SampleFormat::S32Le, &Prepared { rate, format })
    }

    fn detail(error: SinkError) -> String {
        error.to_failure().unwrap().detail.unwrap()
    }

    #[test]
    fn a_matching_readback_passes() {
        assert_eq!(readback(Some(44_100), Some(SampleFormat::S32Le)), Ok(()));
    }

    #[test]
    fn another_format_is_format_rejected_and_says_which() {
        let e = readback(Some(44_100), Some(SampleFormat::S16Le)).unwrap_err();
        assert_eq!(e.kind, SinkErrorKind::FormatRejected);
        assert!(detail(e).contains("salió S16_LE"), "{}", detail(e));
    }

    #[test]
    fn another_rate_is_rate_rejected_and_says_which() {
        let e = readback(Some(48_000), Some(SampleFormat::S32Le)).unwrap_err();
        assert_eq!(e.kind, SinkErrorKind::RateRejected);
        assert!(detail(e).contains("salió 48000 Hz"), "{}", detail(e));
    }

    #[test]
    fn an_unreported_format_is_rejected_but_an_unreported_rate_is_not() {
        let e = readback(Some(44_100), None).unwrap_err();
        assert_eq!(e.kind, SinkErrorKind::FormatRejected);
        assert_eq!(readback(None, Some(SampleFormat::S32Le)), Ok(()));
    }

    #[test]
    fn close_returns_at_once_and_wait_sees_it_finish() {
        let closer = Closer::spawn();
        let (go, gate) = channel::<()>();
        closer.close("a", move || gate.recv().unwrap());
        assert!(!closer.wait("a", Duration::from_millis(20)));
        go.send(()).unwrap();
        assert!(closer.wait("a", Duration::from_secs(5)));
    }

    #[test]
    fn waiting_is_per_device() {
        let closer = Closer::spawn();
        let (go, gate) = channel::<()>();
        closer.close("a", move || gate.recv().unwrap());
        assert!(closer.wait("b", Duration::ZERO));
        go.send(()).unwrap();
    }

    #[test]
    fn every_pending_close_of_a_device_is_awaited() {
        let closer = Closer::spawn();
        let (go, gate) = channel::<()>();
        closer.close("a", || {});
        closer.close("a", move || gate.recv().unwrap());
        assert!(!closer.wait("a", Duration::from_millis(20)));
        go.send(()).unwrap();
        assert!(closer.wait("a", Duration::from_secs(5)));
    }

    #[test]
    fn wrong_targets_are_rejected_without_opening() {
        let mut sink = AlsaSink::new(DevicePath("null".into()));
        let mut a = attempt("otro", SampleFormat::S32Le);
        assert_eq!(sink.prepare(&a).unwrap_err().kind, SinkErrorKind::Gone);
        a.target = Target::Server;
        assert_eq!(
            sink.prepare(&a).unwrap_err().kind,
            SinkErrorKind::OpenFailed
        );
        assert!(sink.open.is_none());
    }

    #[test]
    fn nothing_works_before_prepare() {
        let mut sink = AlsaSink::new(DevicePath("null".into()));
        assert!(sink.write(&SampleBlock::S32(&[0, 0])).is_err());
        assert!(sink.pause().is_err());
        assert!(sink.resume().is_err());
        assert!(sink.drain().is_err());
        assert_eq!(sink.momentary_hz(), None);
        sink.stop();
    }

    #[test]
    fn a_card_that_is_not_there_fails_to_open() {
        let name = "hw:CARD=AurumNoExiste,DEV=0";
        let mut sink = AlsaSink::new(DevicePath(name.into()));
        let e = sink
            .prepare(&attempt(name, SampleFormat::S32Le))
            .unwrap_err();
        assert_eq!(e.kind, SinkErrorKind::Gone, "{e:?}");
        assert_eq!(e.call, Some("snd_pcm_open"));
    }

    #[test]
    fn null_reports_back_what_was_negotiated() {
        let (_sink, prepared) = null(SampleFormat::S24_3Le);
        assert_eq!(prepared.rate, Some(44_100));
        assert_eq!(prepared.format, Some(SampleFormat::S24_3Le));
    }

    #[test]
    fn null_takes_packed_24_bit_in_whole_frames() {
        let (mut sink, _) = null(SampleFormat::S24_3Le);
        let two_frames = [0u8; 12];
        let written = sink.write(&SampleBlock::S24Packed(&two_frames)).unwrap();
        assert_eq!(written.samples, 4);
        let orphan = sink
            .write(&SampleBlock::S24Packed(&two_frames[..9]))
            .unwrap_err();
        assert_eq!(orphan.kind, SinkErrorKind::PackFailed);
        let wrong = sink.write(&SampleBlock::S32(&[0, 0])).unwrap_err();
        assert_eq!(wrong.kind, SinkErrorKind::PackFailed);
    }

    #[test]
    fn null_pauses_before_starting_and_drains() {
        let (mut sink, _) = null(SampleFormat::S32Le);
        sink.pause().unwrap();
        assert!(sink.write(&SampleBlock::S32(&[0, 0])).is_err());
        sink.resume().unwrap();
        sink.write(&SampleBlock::S32(&[0, 0])).unwrap();
        sink.drain().unwrap();
        assert_eq!(sink.xruns(), 0);
    }

    #[test]
    fn prepare_again_waits_for_our_own_close() {
        let (mut sink, _) = null(SampleFormat::S32Le);
        sink.prepare(&attempt("null", SampleFormat::S16Le)).unwrap();
        sink.stop();
        assert!(sink.open.is_none());
        sink.prepare(&attempt("null", SampleFormat::S32Le)).unwrap();
    }

    #[test]
    fn null_flushes_on_the_same_pcm_and_writes_again() {
        let (mut sink, _) = null(SampleFormat::S32Le);
        sink.write(&SampleBlock::S32(&[0, 0])).unwrap();
        sink.flush().unwrap();
        sink.write(&SampleBlock::S32(&[0, 0])).unwrap();
        // También revive un PCM drenado, y conserva la pausa.
        sink.drain().unwrap();
        sink.pause().unwrap();
        sink.flush().unwrap();
        assert!(sink.write(&SampleBlock::S32(&[0, 0])).is_err());
        sink.resume().unwrap();
        sink.write(&SampleBlock::S32(&[0, 0])).unwrap();
        assert!(sink.pending_frames().is_some());
        sink.stop();
        assert!(sink.flush().is_err());
    }
}
