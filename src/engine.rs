// src/engine.rs
//! El motor: recorre la escalera sobre dos sinks y traduce sus reportes a
//! `Facts`. El sink no opina; el veredicto se recalcula en cada pedido.
//!
//! En DSD, `Intent::file_rate` es la tasa PCM de la conversión, y `write`
//! recibe ya el PCM.
//!
//! No remuestrea: los bloques que recibe `write` ya vienen a la tasa del
//! intento ganador (`attempt().rate`).
#![allow(dead_code)]

use std::time::{Duration, Instant};

use crate::hal::{
    Attempt, Caps, Intent, PcmSink, Policy, Prepared, ServerEvidence, SinkError, SinkErrorKind,
    Target, Written,
};
use crate::ladder::ladder;
use crate::packer::{Packer, SampleBlock, SourceBlock, ramp};
use crate::verdict::{
    DsdOutput, Facts, Failure, PathVerdict, SourceDepth, assess, assess_exhausted,
};

const RAMP_STEPS: u32 = 4096;

/// Cada cuánto se espera que se pida el veredicto.
const WITNESS_INTERVAL: Duration = Duration::from_secs(1);

/// El testigo de la medición, por tiempo. Una vez perdido no vuelve.
#[derive(Default)]
struct Witness {
    /// Desde cuándo corre la ventana: última lectura buena o entrada a
    /// `Running`. `None` fuera de `Running`.
    since: Option<Instant>,
    had_reading: bool,
    lost: bool,
}

impl Witness {
    fn observe(&mut self, now: Instant, running: bool, reading: bool) {
        if !running {
            self.since = None;
            return;
        }
        let since = *self.since.get_or_insert(now);
        if reading {
            self.had_reading = true;
            self.since = Some(now);
        } else if self.had_reading && now.duration_since(since) > 2 * WITNESS_INTERVAL {
            self.lost = true;
        }
    }
}

type Clock = Box<dyn Fn() -> Instant + Send>;

/// Cómo se descartó la cola.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flushed {
    /// Sobre el PCM abierto.
    Kept,
    /// No se pudo y hubo que reabrir; va el motivo.
    Reopened(SinkError),
}

/// La ruta viva.
struct Active {
    attempt: Attempt,
    prepared: Prepared,
    packer: Packer,
    intent: Intent,
    policy: Policy,
    native_dsd: bool,
    paused: bool,
    witness: Witness,
    through_float: bool,
    /// Cortes de antes de una reapertura: `prepare` pone el del sink en cero.
    carried_xruns: u64,
}

pub struct Engine {
    exclusive: Box<dyn PcmSink>,
    server: Box<dyn PcmSink>,
    active: Option<Active>,
    failures: Vec<Failure>,
    clock: Clock,
}

/// Rampa del mismo tipo de bloque que va a entregar una fuente así.
fn probe(packer: &Packer, depth: SourceDepth) -> Result<(), SinkError> {
    let report = match depth {
        SourceDepth::Float(_) => {
            let floats: Vec<f32> = ramp(24, RAMP_STEPS)
                .iter()
                .map(|&v| v as f32 / 8_388_608.0)
                .collect();
            packer.probe(&SourceBlock::F32(&floats))
        }
        SourceDepth::Integer(0..=16) => {
            let shorts: Vec<i16> = ramp(16, RAMP_STEPS).iter().map(|&v| v as i16).collect();
            packer.probe(&SourceBlock::S16(&shorts))
        }
        SourceDepth::Integer(17..=24) => {
            packer.probe(&SourceBlock::S24In32(&ramp(24, RAMP_STEPS)))
        }
        SourceDepth::Integer(_) => packer.probe(&SourceBlock::S32(&ramp(32, RAMP_STEPS))),
    };
    if report.passed() {
        Ok(())
    } else {
        Err(report
            .error
            .unwrap_or_else(|| SinkError::new(SinkErrorKind::PackFailed)))
    }
}

fn no_route() -> SinkError {
    SinkError::new(SinkErrorKind::OpenFailed)
}

impl Engine {
    pub fn new(exclusive: Box<dyn PcmSink>, server: Box<dyn PcmSink>) -> Self {
        Self {
            exclusive,
            server,
            active: None,
            failures: Vec::new(),
            clock: Box::new(Instant::now),
        }
    }

    /// Otro reloj, para probar ventanas sin dormir.
    pub fn with_clock(mut self, clock: impl Fn() -> Instant + Send + 'static) -> Self {
        self.clock = Box::new(clock);
        self
    }

    /// El intento que ganó, si hay ruta viva.
    pub fn attempt(&self) -> Option<&Attempt> {
        self.active.as_ref().map(|a| &a.attempt)
    }

    /// Suelta lo anterior y recorre la escalera: gana el primero que prepara.
    pub fn play(&mut self, intent: &Intent, caps: &Caps, policy: &Policy) -> PathVerdict {
        self.stop();
        for attempt in ladder(intent, caps, policy, self.exclusive.device()) {
            let sink = match attempt.target {
                Target::Exclusive(_) => &mut self.exclusive,
                Target::Server => &mut self.server,
            };
            let result = Packer::new(attempt.format, intent.depth).and_then(|packer| {
                probe(&packer, intent.depth)?;
                Ok((sink.prepare(&attempt)?, packer))
            });
            match result {
                Ok((prepared, packer)) => {
                    self.active = Some(Active {
                        attempt,
                        prepared,
                        packer,
                        intent: intent.clone(),
                        policy: policy.clone(),
                        native_dsd: caps.native_dsd,
                        paused: false,
                        witness: Witness::default(),
                        through_float: false,
                        carried_xruns: 0,
                    });
                    break;
                }
                Err(error) => self.failures.extend(error.to_failure()),
            }
        }
        self.verdict()
    }

    pub fn verdict(&mut self) -> PathVerdict {
        let Some(active) = self.active.as_mut() else {
            return assess_exhausted(&self.failures);
        };
        let (sink, exclusive) = match active.attempt.target {
            Target::Exclusive(_) => (&mut self.exclusive, true),
            Target::Server => (&mut self.server, false),
        };
        let measured_rate = sink.momentary_hz();
        // Ni la pausa ni el fin de tema cuentan contra el testigo.
        let running = !active.paused && sink.running();
        active
            .witness
            .observe((self.clock)(), running, measured_rate.is_some());
        let evidence = if exclusive { None } else { sink.evidence() };
        let asked = active.attempt.rate;
        // Por servidor manda lo que dice el dispositivo, no el readback del
        // plug. Si remuestrea, la portadora es la del dispositivo y así el
        // veredicto muestra las dos tasas.
        let (carrier_rate, negotiated_rate, written_format) = match evidence {
            None => (asked, active.prepared.rate, active.prepared.format),
            Some(ServerEvidence::Matches) => (asked, Some(asked), Some(active.attempt.format)),
            Some(ServerEvidence::Resampled(hz)) => (hz, Some(hz), Some(active.attempt.format)),
            // Sin contenedor confirmado: `Unmeasured` bloquea el verde.
            Some(ServerEvidence::Unreadable) => (asked, Some(asked), None),
        };
        let server_node = (!exclusive)
            .then(|| sink.server_node().map(str::to_string))
            .flatten();
        let dsp = &active.policy.dsp;
        let dsd = active.intent.dsd_rate.is_some();
        // El PCM que sale de un DSD no tiene "bits de origen": comparar contra
        // el bit del DSD inventaría un relleno con ceros.
        let source_depth = match active.attempt.format.bits() {
            Some(bits) if dsd => SourceDepth::Integer(bits),
            _ => active.intent.depth,
        };
        assess(&Facts {
            exclusive,
            // Al servidor lo señala `exclusive`; no es además un plugin.
            hw_device: !exclusive || sink.device().0.starts_with("hw:"),
            carrier_rate,
            file_rate: active.intent.file_rate,
            dsd_rate: active.intent.dsd_rate,
            source_depth,
            negotiated_rate,
            measured_rate,
            written_format,
            dsd_source: dsd,
            dsd_output: if dsd { DsdOutput::Pcm } else { DsdOutput::None },
            native_dsd_available: active.native_dsd,
            software_volume_db: dsp.volume_db,
            replay_gain: dsp.replay_gain,
            replay_gain_db: dsp.replay_gain_db,
            dsp_active: dsp.crossfade,
            eq_bands: dsp.eq_bands,
            rate_degraded: false,
            rate_unstable: false,
            xruns: active.carried_xruns + sink.xruns(),
            lossy_codec: active.intent.lossy,
            failures: self.failures.clone(),
            witness_lost: active.witness.lost,
            server_node,
            source_through_float: active.through_float && !dsd,
        })
    }

    pub fn write(&mut self, src: &SourceBlock<'_>) -> Result<Written, SinkError> {
        let active = self.active.as_mut().ok_or_else(no_route)?;
        let sink = match active.attempt.target {
            Target::Exclusive(_) => &mut self.exclusive,
            Target::Server => &mut self.server,
        };
        let mut block = SampleBlock::S16(&[]);
        active.packer.pack(src, &mut block)?;
        match sink.write(&block) {
            Ok(written) => {
                active.through_float |= matches!(src, SourceBlock::F32(_));
                Ok(written)
            }
            Err(error) => Err(self.fail_route(error)),
        }
    }

    pub fn pause(&mut self) -> Result<(), SinkError> {
        self.set_paused(true)
    }

    pub fn resume(&mut self) -> Result<(), SinkError> {
        self.set_paused(false)
    }

    fn set_paused(&mut self, paused: bool) -> Result<(), SinkError> {
        let active = self.active.as_mut().ok_or_else(no_route)?;
        let sink = match active.attempt.target {
            Target::Exclusive(_) => &mut self.exclusive,
            Target::Server => &mut self.server,
        };
        let result = if paused { sink.pause() } else { sink.resume() };
        match result {
            Ok(()) => {
                active.paused = paused;
                // Al volver a `Running` la ventana arranca de cero.
                active.witness.since = None;
                Ok(())
            }
            Err(error) => Err(self.fail_route(error)),
        }
    }

    /// Para el seek: descarta lo encolado sin soltar el dispositivo. Quien
    /// llama reposiciona su fuente y sigue escribiendo.
    ///
    /// Si el PCM no lo admite se reabre el mismo intento. Si tampoco abre,
    /// la ruta muere, el fallo queda en el historial y vuelve el error.
    pub fn flush(&mut self) -> Result<Flushed, SinkError> {
        let active = self.active.as_mut().ok_or_else(no_route)?;
        let (sink, server) = match active.attempt.target {
            Target::Exclusive(_) => (&mut self.exclusive, false),
            Target::Server => (&mut self.server, true),
        };
        // El flujo deja de correr: la ventana del testigo arranca de cero.
        active.witness.since = None;
        let Err(cause) = sink.flush() else {
            return Ok(Flushed::Kept);
        };
        // Un DAC que se fue no se reabre. Por servidor se intenta igual.
        if !server && cause.kind == SinkErrorKind::Gone {
            return Err(self.fail_route(cause));
        }
        eprintln!("engine: no se pudo descartar la cola ({cause:?}); reabro el PCM");
        active.carried_xruns += sink.xruns();
        let reopened = sink.prepare(&active.attempt).and_then(|prepared| {
            if active.paused {
                sink.pause()?;
            }
            Ok(prepared)
        });
        match reopened {
            Ok(prepared) => {
                active.prepared = prepared;
                Ok(Flushed::Reopened(cause))
            }
            Err(error) => Err(self.end_route(error)),
        }
    }

    /// Fin natural del tema: espera a que suene lo que queda. Bloquea. Para
    /// volver a escribir sin reabrir hace falta un `flush`.
    pub fn drain(&mut self) -> Result<(), SinkError> {
        let active = self.active.as_mut().ok_or_else(no_route)?;
        let sink = match active.attempt.target {
            Target::Exclusive(_) => &mut self.exclusive,
            Target::Server => &mut self.server,
        };
        match sink.drain() {
            Ok(()) => {
                // `drain` saca de la pausa.
                active.paused = false;
                active.witness.since = None;
                Ok(())
            }
            Err(error) => Err(self.fail_route(error)),
        }
    }

    /// Cuadros escritos que todavía no sonaron, a `attempt().rate`.
    pub fn pending_frames(&mut self) -> Option<u64> {
        let sink = match self.active.as_ref()?.attempt.target {
            Target::Exclusive(_) => &mut self.exclusive,
            Target::Server => &mut self.server,
        };
        sink.pending_frames()
    }

    /// Si el dispositivo se fue ya no hay ruta viva.
    fn fail_route(&mut self, error: SinkError) -> SinkError {
        if error.kind == SinkErrorKind::Gone {
            return self.end_route(error);
        }
        error
    }

    /// Suelta todo y deja el fallo en el historial.
    fn end_route(&mut self, error: SinkError) -> SinkError {
        self.exclusive.stop();
        self.server.stop();
        self.active = None;
        self.failures.extend(error.to_failure());
        error
    }

    /// Suelta al instante y olvida el tema, con sus fallos y sus cortes.
    pub fn stop(&mut self) {
        self.exclusive.stop();
        self.server.stop();
        self.active = None;
        self.failures.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hal::{
        DevicePath, FakeCaps, FakeSink, Fault, Point, RateSet, RungId, Script,
    };
    use crate::probe::SampleFormat;
    use crate::verdict::{Reason, Severity};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    type Log = Arc<Mutex<Vec<Target>>>;

    /// Anota qué le llega a cada sink. El de servidor, además, hace de
    /// servidor falso: `FakeSink` solo acepta destinos exclusivos.
    struct Spy {
        inner: FakeSink,
        server: bool,
        log: Log,
    }

    impl PcmSink for Spy {
        fn device(&self) -> &DevicePath {
            self.inner.device()
        }
        fn prepare(&mut self, attempt: &Attempt) -> Result<Prepared, SinkError> {
            self.log.lock().unwrap().push(attempt.target.clone());
            let mut a = attempt.clone();
            if self.server && a.target == Target::Server {
                a.target = Target::Exclusive(self.inner.device().clone());
            }
            self.inner.prepare(&a)
        }
        fn write(&mut self, block: &SampleBlock<'_>) -> Result<Written, SinkError> {
            self.inner.write(block)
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
            self.inner.drain()
        }
        fn flush(&mut self) -> Result<(), SinkError> {
            self.inner.flush()
        }
        fn pending_frames(&mut self) -> Option<u64> {
            self.inner.pending_frames()
        }
        fn stop(&mut self) {
            self.inner.stop()
        }
        fn xruns(&self) -> u64 {
            self.inner.xruns()
        }
        fn running(&mut self) -> bool {
            self.inner.running()
        }
        fn evidence(&mut self) -> Option<ServerEvidence> {
            self.inner.evidence()
        }
    }

    struct Rig {
        engine: Engine,
        exclusive_log: Log,
        server_log: Log,
        held: Arc<AtomicBool>,
        /// `prepare` y `flush` de cada sink: (exclusivo, servidor).
        prepares: [Arc<AtomicUsize>; 2],
        flushes: [Arc<AtomicUsize>; 2],
    }

    fn rig(exclusive: Script, server: Script) -> Rig {
        let device = DevicePath("hw:CARD=Q1,DEV=0".into());
        let ex = FakeSink::new(device, FakeCaps::q1(true), exclusive);
        let held = ex.held();
        let server_caps = Caps {
            formats: vec![SampleFormat::S16Le, SampleFormat::S24_3Le, SampleFormat::S32Le],
            ..FakeCaps::q1(false)
        };
        let sv = FakeSink::new(DevicePath("server".into()), server_caps, server);
        let exclusive_log = Log::default();
        let server_log = Log::default();
        let prepares = [ex.prepares(), sv.prepares()];
        let flushes = [ex.flushes(), sv.flushes()];
        let engine = Engine::new(
            Box::new(Spy { inner: ex, server: false, log: exclusive_log.clone() }),
            Box::new(Spy { inner: sv, server: true, log: server_log.clone() }),
        );
        Rig { engine, exclusive_log, server_log, held, prepares, flushes }
    }

    fn intent(bits: u32) -> Intent {
        Intent {
            channels: 2,
            file_rate: 44_100,
            dsd_rate: None,
            depth: SourceDepth::Integer(bits),
            lossy: false,
        }
    }

    fn opted() -> Policy {
        Policy {
            exclusive: true,
            ..Policy::default()
        }
    }

    fn play(r: &mut Rig, bits: u32) -> PathVerdict {
        r.engine.play(&intent(bits), &FakeCaps::q1(true), &opted())
    }

    fn fail(kind: SinkErrorKind) -> Fault {
        Fault::Fail(SinkError::new(kind))
    }

    fn rung(r: &Rig) -> Option<RungId> {
        r.engine.attempt().map(|a| a.rung)
    }

    #[test]
    fn server_attempts_never_reach_the_exclusive_sink() {
        let script = Script::new().push(RungId::Exact, Point::Open, fail(SinkErrorKind::Busy));
        let mut r = rig(script, Script::new());
        let v = play(&mut r, 24);
        assert_eq!(rung(&r), Some(RungId::Shared));
        assert!(v.reasons().contains(&Reason::SharedServer));
        assert!(!v.reasons().contains(&Reason::PlugHw));
        assert!(!r.exclusive_log.lock().unwrap().contains(&Target::Server));
        assert_eq!(*r.server_log.lock().unwrap(), [Target::Server]);
        assert!(!r.held.load(Ordering::SeqCst));
    }

    #[test]
    fn resampled_wins_outright_and_busy_exact_leaves_history() {
        // Tasa que el Q1 no tiene: Resampled de entrada, sin fallos.
        let mut r = rig(Script::new(), Script::new());
        let mut high = intent(24);
        high.file_rate = 705_600;
        let v = r.engine.play(&high, &FakeCaps::q1(true), &opted());
        assert_eq!(rung(&r), Some(RungId::Resampled));
        assert_eq!(r.engine.attempt().map(|a| a.rate), Some(352_800));
        assert_eq!(v.severity(), Severity::NotBitPerfect);
        assert!(v.reasons().contains(&Reason::Resampled));
        assert!(v.history().is_empty());

        // Exact ocupado: cae a Shared y el fallo queda en el historial.
        let script = Script::new().push(RungId::Exact, Point::Open, fail(SinkErrorKind::Busy));
        let mut r = rig(script, Script::new());
        let v = play(&mut r, 24);
        assert_eq!(rung(&r), Some(RungId::Shared));
        assert_eq!(v.severity(), Severity::Degraded);
        assert_eq!(v.history().len(), 1);
        assert_eq!(v.history()[0].reason, Reason::DeviceBusy);
    }

    #[test]
    fn counted_xrun_reaches_facts_and_paints() {
        let script = Script::new().push(
            RungId::Exact,
            Point::WriteAfter,
            fail(SinkErrorKind::Xrun),
        );
        let mut r = rig(script, Script::new());
        assert!(play(&mut r, 24).is_bit_perfect());
        r.engine.write(&SourceBlock::S24In32(&[1, 2])).unwrap();
        r.engine.write(&SourceBlock::S24In32(&[3, 4])).unwrap();
        let v = r.engine.verdict();
        assert_eq!(v.severity(), Severity::NotBitPerfect);
        let xrun = v.findings().iter().find(|f| f.reason == Reason::Xrun).unwrap();
        assert_eq!(xrun.detail.as_deref(), Some("1"));
    }

    #[test]
    fn exhausted_ladder_reports_every_failure() {
        let script = Script::new().push(RungId::Exact, Point::Open, fail(SinkErrorKind::Busy));
        let server = Script::new().push(
            RungId::Shared,
            Point::Open,
            fail(SinkErrorKind::OpenFailed),
        );
        let mut r = rig(script, server);
        let v = play(&mut r, 24);
        assert_eq!(rung(&r), None);
        assert_eq!(v.severity(), Severity::Degraded);
        assert_eq!(v.reasons(), &[Reason::DeviceBusy, Reason::DeviceOpenFailed]);
        assert!(r.engine.write(&SourceBlock::S24In32(&[0, 0])).is_err());
    }

    #[test]
    fn failed_probe_never_prepares() {
        // 33 bits no entran en ningún bloque: la rampa no puede pasar.
        let mut r = rig(Script::new(), Script::new());
        let v = play(&mut r, 33);
        assert_eq!(v.reasons(), &[Reason::PackFailed]);
        assert!(r.exclusive_log.lock().unwrap().is_empty());
        assert!(r.server_log.lock().unwrap().is_empty());
    }

    #[test]
    fn pause_holds_and_stop_releases() {
        let mut r = rig(Script::new(), Script::new());
        play(&mut r, 16);
        r.engine.pause().unwrap();
        assert!(r.held.load(Ordering::SeqCst));
        assert!(r.engine.verdict().is_bit_perfect());
        r.engine.resume().unwrap();
        r.engine.stop();
        assert!(!r.held.load(Ordering::SeqCst));
        assert_eq!(r.engine.verdict().reasons(), &[Reason::Unmeasured]);
    }

    #[test]
    fn device_gone_while_writing_drops_the_route() {
        let script = Script::new().push(
            RungId::Exact,
            Point::WriteAfter,
            fail(SinkErrorKind::Gone),
        );
        let mut r = rig(script, Script::new());
        play(&mut r, 16);
        assert!(r.engine.write(&SourceBlock::S16(&[0, 0])).is_err());
        assert_eq!(rung(&r), None);
        assert_eq!(r.engine.verdict().reasons(), &[Reason::DeviceGone]);
        assert!(!r.held.load(Ordering::SeqCst));
    }

    /// Un motor con el reloj en la mano: `advance` lo adelanta.
    fn timed(script: Script) -> (Rig, impl Fn(u64)) {
        let mut r = rig(script, Script::new());
        let now = Arc::new(Mutex::new(Instant::now()));
        let seen = Arc::clone(&now);
        r.engine = r.engine.with_clock(move || *seen.lock().unwrap());
        (r, move |ms| *now.lock().unwrap() += Duration::from_millis(ms))
    }

    /// Lecturas de momentary en orden: `true` hay, `false` falta.
    fn readings(pattern: &[bool]) -> Script {
        pattern.iter().fold(Script::new(), |s, &ok| {
            let fault = if ok { Fault::Pass } else { Fault::Hz(None) };
            s.push(RungId::Exact, Point::Momentary, fault)
        })
    }

    #[test]
    fn witness_survives_a_short_absence() {
        let (mut r, advance) = timed(readings(&[true, false]));
        play(&mut r, 16);
        advance(1_900);
        let v = r.engine.verdict();
        assert!(v.is_bit_perfect(), "{v:?}");
    }

    #[test]
    fn witness_is_lost_after_the_window_while_running() {
        let (mut r, advance) = timed(readings(&[true, false]));
        assert!(play(&mut r, 16).is_bit_perfect());
        advance(2_001);
        let v = r.engine.verdict();
        assert_eq!(v.severity(), Severity::Degraded);
        assert!(v.reasons().contains(&Reason::Unmeasured));
    }

    #[test]
    fn pause_and_a_stopped_stream_do_not_lose_the_witness() {
        let script = readings(&[true, false, false, false])
            .push(RungId::Exact, Point::DeviceStream, Fault::Pass)
            .push(RungId::Exact, Point::DeviceStream, Fault::Pass)
            .push(RungId::Exact, Point::DeviceStream, Fault::Hz(None));
        let (mut r, advance) = timed(script);
        play(&mut r, 16);
        r.engine.pause().unwrap();
        advance(5_000);
        assert!(r.engine.verdict().is_bit_perfect());
        r.engine.resume().unwrap();
        // La ventana arranca al volver, no en la última lectura.
        assert!(r.engine.verdict().is_bit_perfect());
        advance(5_000);
        // El flujo ya no está en Running: fin de tema.
        assert!(r.engine.verdict().is_bit_perfect());
    }

    #[test]
    fn a_lost_witness_never_turns_green_again_but_can_contradict() {
        let script = readings(&[true, false, true])
            .push(RungId::Exact, Point::Momentary, Fault::Hz(Some(48_000.0)));
        let (mut r, advance) = timed(script);
        play(&mut r, 16);
        advance(2_500);
        assert!(!r.engine.verdict().is_bit_perfect());
        let back = r.engine.verdict();
        assert_eq!(back.severity(), Severity::Degraded);
        let other = r.engine.verdict();
        assert_eq!(other.severity(), Severity::NotBitPerfect);
        assert!(other.reasons().contains(&Reason::Resampled));
    }

    /// Motor que cayó en `Shared`, con la evidencia que da el dispositivo y
    /// un servidor que además mide a esa misma tasa.
    fn shared(evidence: Fault) -> PathVerdict {
        let busy = Script::new().push(RungId::Exact, Point::Open, fail(SinkErrorKind::Busy));
        let mut r = rig(busy, Script::new());
        let caps = Caps {
            formats: vec![SampleFormat::S24_3Le],
            ..FakeCaps::q1(true)
        };
        let script = Script::new()
            .push(RungId::Shared, Point::DeviceHw, evidence)
            .push(RungId::Shared, Point::Momentary, evidence);
        r.engine.server = Box::new(Spy {
            inner: FakeSink::new(DevicePath("server".into()), caps, script),
            server: true,
            log: r.server_log.clone(),
        });
        play(&mut r, 24)
    }

    #[test]
    fn server_that_matches_paints_only_shared() {
        let v = shared(Fault::Hz(Some(44_100.0)));
        assert_eq!(v.reasons(), &[Reason::SharedServer]);
        assert_eq!(v.severity(), Severity::Degraded);
    }

    #[test]
    fn server_that_resamples_is_red_with_both_rates() {
        let v = shared(Fault::Hz(Some(48_000.0)));
        assert_eq!(v.severity(), Severity::NotBitPerfect);
        let f = v.findings().iter().find(|f| f.reason == Reason::Resampled).unwrap();
        assert_eq!(f.detail.as_deref(), Some("44100 → 48000 Hz"));
        assert!(v.reasons().contains(&Reason::SharedServer));
    }

    #[test]
    fn server_that_cannot_be_read_adds_unmeasured() {
        let v = shared(Fault::Hz(None));
        assert_eq!(v.reasons(), &[Reason::SharedServer, Reason::Unmeasured]);
        let u = v.findings().iter().find(|f| f.reason == Reason::Unmeasured).unwrap();
        assert_eq!(u.severity(), Severity::Degraded);
    }

    #[test]
    fn float_block_from_an_integer_source_is_declared() {
        let mut r = rig(Script::new(), Script::new());
        play(&mut r, 16);
        r.engine.write(&SourceBlock::F32(&[0.0, 0.0])).unwrap();
        assert!(r.engine.verdict().reasons().contains(&Reason::IntegerViaFloat));
    }

    #[test]
    fn dsd_is_never_silence_and_says_it_is_pcm() {
        let mut r = rig(Script::new(), Script::new());
        let dsd = Intent {
            file_rate: 176_400,
            dsd_rate: Some(2_822_400),
            ..intent(1)
        };
        let v = r.engine.play(&dsd, &FakeCaps::q1(true), &opted());
        assert_eq!(rung(&r), Some(RungId::Shared));
        r.engine.write(&SourceBlock::F32(&[0.0, 0.0])).unwrap();
        for v in [v, r.engine.verdict()] {
            assert_eq!(v.severity(), Severity::NotBitPerfect);
            assert!(v.reasons().contains(&Reason::DsdToPcm));
            assert!(!v.reasons().contains(&Reason::BitDepthPadded));
            assert!(!v.reasons().contains(&Reason::IntegerViaFloat));
            assert!(!v.reasons().contains(&Reason::IntegerViaFloatLossy));
        }
    }

    #[test]
    fn without_opt_in_hw_is_untouched_and_history_is_clean() {
        // Si se intentara Exact, este Busy quedaría en el historial.
        let script = Script::new().push(RungId::Exact, Point::Open, fail(SinkErrorKind::Busy));
        let mut r = rig(script, Script::new());
        let v = r.engine.play(&intent(24), &FakeCaps::q1(true), &Policy::default());
        assert_eq!(rung(&r), Some(RungId::Shared));
        assert!(r.exclusive_log.lock().unwrap().is_empty());
        assert!(v.history().is_empty());
    }

    #[test]
    fn rates_outside_the_device_end_in_the_server() {
        let mut r = rig(Script::new(), Script::new());
        let caps = Caps {
            rates: RateSet::default(),
            ..FakeCaps::q1(true)
        };
        r.engine.play(&intent(16), &caps, &opted());
        assert_eq!(rung(&r), Some(RungId::Shared));
        assert!(r.exclusive_log.lock().unwrap().is_empty());
    }

    fn count(c: &Arc<AtomicUsize>) -> usize {
        c.load(Ordering::SeqCst)
    }

    fn feed(r: &mut Rig) {
        r.engine.write(&SourceBlock::S24In32(&[0; 8])).unwrap();
    }

    #[test]
    fn flush_and_drain_never_prepare_again() {
        let script = Script::new().push(RungId::Exact, Point::WriteAfter, fail(SinkErrorKind::Xrun));
        let mut r = rig(script, Script::new());
        play(&mut r, 24);
        feed(&mut r);
        assert_eq!(r.engine.pending_frames(), Some(4));
        assert_eq!(r.engine.flush(), Ok(Flushed::Kept));
        assert_eq!(r.engine.pending_frames(), Some(0));
        feed(&mut r);
        r.engine.drain().unwrap();
        assert_eq!(r.engine.pending_frames(), Some(0));
        assert_eq!((count(&r.prepares[0]), count(&r.flushes[0])), (1, 1));
        assert_eq!(rung(&r), Some(RungId::Exact));
        // El corte de antes del seek sigue contando.
        assert!(r.engine.verdict().reasons().contains(&Reason::Xrun));
    }

    #[test]
    fn flush_while_paused_holds_and_stop_releases() {
        let mut r = rig(Script::new(), Script::new());
        play(&mut r, 24);
        feed(&mut r);
        r.engine.pause().unwrap();
        assert_eq!(r.engine.flush(), Ok(Flushed::Kept));
        assert!(r.held.load(Ordering::SeqCst));
        assert!(r.engine.write(&SourceBlock::S24In32(&[0; 8])).is_err());
        r.engine.resume().unwrap();
        feed(&mut r);
        r.engine.stop();
        assert!(!r.held.load(Ordering::SeqCst));
        assert!(r.engine.flush().is_err());
        assert!(r.engine.drain().is_err());
        assert_eq!(r.engine.pending_frames(), None);
    }

    #[test]
    fn failed_server_flush_reopens_and_keeps_pause_and_xruns() {
        let error = SinkError::new(SinkErrorKind::OpenFailed);
        let script = Script::new()
            .push(RungId::Exact, Point::Open, fail(SinkErrorKind::Busy));
        // El servidor falso ve el intento como exclusivo, con su escalón.
        let server = Script::new()
            .push(RungId::Shared, Point::WriteAfter, fail(SinkErrorKind::Xrun))
            .push(RungId::Shared, Point::Flush, Fault::Fail(error))
            .push(RungId::Shared, Point::Flush, Fault::Fail(error))
            .push(RungId::Shared, Point::Open, Fault::Pass)
            .push(RungId::Shared, Point::Open, Fault::Pass)
            .push(RungId::Shared, Point::Open, fail(SinkErrorKind::Busy));
        let mut r = rig(script, server);
        play(&mut r, 24);
        feed(&mut r);
        r.engine.pause().unwrap();
        assert_eq!(r.engine.flush(), Ok(Flushed::Reopened(error)));
        assert_eq!(count(&r.prepares[1]), 2);
        assert!(r.engine.write(&SourceBlock::S24In32(&[0; 8])).is_err());
        assert!(r.engine.verdict().reasons().contains(&Reason::Xrun));
        // Si tampoco abre, no queda ruta y el motivo queda a la vista.
        assert_eq!(r.engine.flush().unwrap_err().kind, SinkErrorKind::Busy);
        assert_eq!(rung(&r), None);
        assert!(r.engine.verdict().reasons().contains(&Reason::DeviceBusy));
    }

    #[test]
    fn flush_on_a_gone_dac_does_not_reopen() {
        let script = Script::new().push(RungId::Exact, Point::Flush, fail(SinkErrorKind::Gone));
        let mut r = rig(script, Script::new());
        play(&mut r, 24);
        assert_eq!(r.engine.flush().unwrap_err().kind, SinkErrorKind::Gone);
        assert_eq!(count(&r.prepares[0]), 1);
        assert_eq!(rung(&r), None);
        assert!(!r.held.load(Ordering::SeqCst));
        assert!(r.engine.verdict().reasons().contains(&Reason::DeviceGone));
    }
}
