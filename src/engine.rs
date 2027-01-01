// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (C) 2026 Orozco Sergio Sebastián — https://github.com/SSOROZCO/AURUM
// Parte de AURUM. Hecho en Mendoza, Argentina. Mate, los Andes y buen oído.
// src/engine.rs
//! BYLGJA, el motor de audio de AURUM: recorre la escalera sobre dos sinks y traduce sus reportes a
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
    Attempt, Caps, Intent, PcmSink, Policy, Prepared, RungId, ServerEvidence, SinkError,
    SinkErrorKind, Target, Written,
};
use crate::ladder::{dop_unconfirmed, ladder};
use crate::packer::{Packer, SampleBlock, SourceBlock, ramp};
use crate::verdict::{
    DsdOutput, Facts, Failure, PathVerdict, Reason, SourceDepth, assess, assess_exhausted,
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
    /// Lo que el sink ya contaba al reutilizarlo: es del tema anterior.
    xrun_base: u64,
    /// Muestras de este tema que el volumen saturó.
    clipped: u64,
    /// El tema se puso sobre el PCM que ya estaba abierto.
    reused: bool,
    dop_unconfirmed: bool,
}

/// Lo que decide si el PCM abierto sirve: destino (dispositivo), tasa, formato
/// y canales.
fn same_pcm(a: &Attempt, b: &Attempt) -> bool {
    a.target == b.target
        && a.rate == b.rate
        && a.format == b.format
        && a.channels == b.channels
        // Entrar o salir de DoP no se hace sobre el flujo abierto.
        && (a.rung == RungId::Dop) == (b.rung == RungId::Dop)
}

/// El escalón entrega los bits DSD: el origen manda las palabras armadas.
pub fn is_raw(rung: RungId) -> bool {
    matches!(rung, RungId::Native | RungId::Dop)
}

/// Empaquetador nuevo para este tema, probado a volumen máximo y ya con el
/// volumen pedido.
fn packer_for(attempt: &Attempt, intent: &Intent, policy: &Policy) -> Result<Packer, SinkError> {
    if is_raw(attempt.rung) {
        return Packer::raw(attempt.format);
    }
    let mut packer = Packer::new(attempt.format, intent.depth)?;
    probe(&packer, intent.depth)?;
    packer.set_volume(policy.dsp.volume_db);
    Ok(packer)
}

pub struct Engine {
    exclusive: Box<dyn PcmSink>,
    server: Box<dyn PcmSink>,
    active: Option<Active>,
    failures: Vec<Failure>,
    clock: Clock,
    /// Otro tiene `hw:` y no se buscó otra ruta.
    busy: bool,
    volume_cache: Option<(Instant, String, Option<f64>)>,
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
        SourceDepth::Integer(17..=24) => packer.probe(&SourceBlock::S24In32(&ramp(24, RAMP_STEPS))),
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
            busy: false,
            volume_cache: None,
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

    /// La última apertura de `hw:` dio `EBUSY`: no hay ruta y quien llama
    /// decide cuándo reintentar.
    pub fn dac_busy(&self) -> bool {
        self.busy
    }

    /// La ruta viva se armó sin `prepare`.
    pub fn reused(&self) -> bool {
        self.active.as_ref().is_some_and(|a| a.reused)
    }

    /// Recorre la escalera: gana el primero que prepara. Si el primer escalón
    /// pide el mismo PCM que ya está abierto, se reutiliza sin `prepare`; lo
    /// encolado del tema anterior se descarta. Historial y cortes empiezan de
    /// cero en los dos caminos.
    pub fn play(&mut self, intent: &Intent, caps: &Caps, policy: &Policy) -> PathVerdict {
        self.busy = false;
        let attempts = ladder(intent, caps, policy, self.exclusive.device());
        let mut reuse_failed = None;
        if let (Some(first), Some(live)) = (attempts.first(), &self.active)
            && same_pcm(&live.attempt, first)
        {
            match self.reuse(first.clone(), intent, caps, policy) {
                Ok(()) => return self.verdict(),
                Err(cause) => reuse_failed = Some(cause),
            }
        }
        self.stop();
        if let Some(cause) = reuse_failed {
            eprintln!("engine: no se pudo reutilizar el PCM ({cause:?}); preparo de nuevo");
            self.failures.push(Failure {
                reason: Reason::ReuseFailed,
                detail: cause.to_failure().and_then(|f| f.detail),
            });
        }
        for attempt in attempts {
            let sink = match attempt.target {
                Target::Exclusive(_) => &mut self.exclusive,
                Target::Server => &mut self.server,
            };
            let result = packer_for(&attempt, intent, policy)
                .and_then(|packer| Ok((sink.prepare(&attempt)?, packer)));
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
                        xrun_base: 0,
                        clipped: 0,
                        reused: false,
                        dop_unconfirmed: dop_unconfirmed(intent, caps, policy),
                    });
                    break;
                }
                Err(error) => {
                    self.failures.extend(error.to_failure());
                    // Un escalón exclusivo solo existe con opt-in. Con el DAC
                    // tomado no se baja a compartido a escondidas.
                    if matches!(attempt.target, Target::Exclusive(_)) && error.busy_elsewhere() {
                        self.busy = true;
                        break;
                    }
                }
            }
        }
        self.verdict()
    }

    /// Pone el tema nuevo sobre el PCM abierto. Si falla, suelta el sink y
    /// quien llama prepara.
    fn reuse(
        &mut self,
        attempt: Attempt,
        intent: &Intent,
        caps: &Caps,
        policy: &Policy,
    ) -> Result<(), SinkError> {
        let packer = packer_for(&attempt, intent, policy)?;
        let old = self.active.take().ok_or_else(no_route)?;
        let sink = match attempt.target {
            Target::Exclusive(_) => &mut self.exclusive,
            Target::Server => &mut self.server,
        };
        let ready = sink
            .flush()
            .and_then(|()| if old.paused { sink.resume() } else { Ok(()) });
        if let Err(cause) = ready {
            // El activo ya no está: se suelta acá, antes de que nadie vuelva a
            // preparar contra este dispositivo.
            sink.stop();
            return Err(cause);
        }
        self.failures.clear();
        self.active = Some(Active {
            attempt,
            prepared: old.prepared,
            packer,
            intent: intent.clone(),
            policy: policy.clone(),
            native_dsd: caps.native_dsd,
            paused: false,
            witness: Witness::default(),
            through_float: false,
            carried_xruns: 0,
            xrun_base: sink.xruns(),
            clipped: 0,
            reused: true,
            dop_unconfirmed: dop_unconfirmed(intent, caps, policy),
        });
        Ok(())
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
        let dsd_output = match active.attempt.rung {
            _ if !dsd => DsdOutput::None,
            RungId::Native => DsdOutput::Native,
            RungId::Dop => DsdOutput::Dop,
            _ => DsdOutput::Pcm,
        };
        let raw = is_raw(active.attempt.rung);
        // El PCM que sale de un DSD no tiene "bits de origen": comparar contra
        // el bit del DSD inventaría un relleno con ceros.
        let source_depth = match active.attempt.format.bits() {
            Some(bits) if dsd => SourceDepth::Integer(bits),
            _ => active.intent.depth,
        };
        let server_volume_percent =
            Self::server_volume(&mut self.volume_cache, server_node.as_deref());
        assess(&Facts {
            exclusive,
            // Al servidor lo señala `exclusive`; no es además un plugin.
            hw_device: !exclusive || sink.device().0.starts_with("hw:"),
            carrier_rate,
            // En nativo y DoP la portadora es la tasa del origen.
            file_rate: if raw { asked } else { active.intent.file_rate },
            dsd_rate: active.intent.dsd_rate,
            source_depth,
            negotiated_rate,
            measured_rate,
            written_format,
            dsd_source: dsd,
            dsd_output,
            native_dsd_available: active.native_dsd,
            dop_unconfirmed: active.dop_unconfirmed,
            software_volume_db: dsp.volume_db,
            replay_gain: dsp.replay_gain,
            replay_gain_db: dsp.replay_gain_db,
            dsp_active: dsp.crossfade,
            eq_bands: dsp.eq_bands,
            rate_degraded: false,
            rate_unstable: false,
            xruns: active.carried_xruns + sink.xruns().saturating_sub(active.xrun_base),
            clipped_samples: active.clipped,
            lossy_codec: active.intent.lossy,
            source_narrowed: active.intent.narrowed,
            failures: self.failures.clone(),
            witness_lost: active.witness.lost,
            server_volume_percent,
            server_node,
            source_through_float: active.through_float && !dsd,
        })
    }

    /// Volumen del nodo compartido, medido como mucho cada tres segundos:
    /// `pw-dump` no es gratis y el veredicto se pide cada segundo.
    fn server_volume(
        cache: &mut Option<(Instant, String, Option<f64>)>,
        node: Option<&str>,
    ) -> Option<f64> {
        let node = node?;
        if let Some((at, name, percent)) = &*cache
            && name == node
            && at.elapsed() < Duration::from_secs(3)
        {
            return *percent;
        }
        let percent = crate::nodes::read_volume_percent(node);
        *cache = Some((Instant::now(), node.to_string(), percent));
        percent
    }

    pub fn write(&mut self, src: &SourceBlock<'_>) -> Result<Written, SinkError> {
        let active = self.active.as_mut().ok_or_else(no_route)?;
        let sink = match active.attempt.target {
            Target::Exclusive(_) => &mut self.exclusive,
            Target::Server => &mut self.server,
        };
        let mut block = SampleBlock::S16(&[]);
        active.packer.pack(src, &mut block)?;
        // `SampleBlock::Dsd` cuenta bytes; quien llama cuenta palabras.
        let unit = if matches!(block, SampleBlock::Dsd(_)) {
            4
        } else {
            1
        };
        match sink.write(&block) {
            Ok(written) => {
                let written = Written {
                    samples: written.samples / unit,
                };
                active.clipped += active.packer.clipped_before(written.samples);
                active.through_float |= matches!(src, SourceBlock::F32(_));
                Ok(written)
            }
            Err(error) => Err(self.fail_route(error)),
        }
    }

    /// Volumen en caliente: lo aplica el empaquetador y lo dice el veredicto.
    /// La ruta activa es `hw:`. No depende del veredicto: con volumen bajo o
    /// en pausa el dispositivo sigue tomado.
    pub fn holds_exclusive(&self) -> bool {
        self.active
            .as_ref()
            .is_some_and(|a| matches!(a.attempt.target, Target::Exclusive(_)))
    }

    /// En nativo y DoP no hay volumen que aplicar ni que declarar: quien
    /// llama tiene que volver a cargar el tema.
    pub fn set_volume(&mut self, db: f64) {
        if let Some(active) = &mut self.active
            && !is_raw(active.attempt.rung)
        {
            active.packer.set_volume(db);
            active.policy.dsp.volume_db = db;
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
        active.carried_xruns += sink.xruns().saturating_sub(active.xrun_base);
        // `prepare` pone el contador del sink en cero.
        active.xrun_base = 0;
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
            Err(error) => {
                self.busy = !server && error.busy_elsewhere();
                Err(self.end_route(error))
            }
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
    use crate::hal::DopRates;
    use crate::hal::{DevicePath, FakeCaps, FakeSink, Fault, Point, RateSet, RungId, Script};
    use crate::probe::SampleFormat;
    use crate::verdict::DsdOutput;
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
        /// Bytes del último bloque que le llegó.
        wire: Arc<Mutex<Vec<u8>>>,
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
            *self.wire.lock().unwrap() = block.to_bytes();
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
        /// Lo último escrito en cualquiera de los dos.
        wire: Arc<Mutex<Vec<u8>>>,
    }

    fn rig(exclusive: Script, server: Script) -> Rig {
        let device = DevicePath("hw:CARD=Q1,DEV=0".into());
        let ex = FakeSink::new(device, FakeCaps::q1(true), exclusive);
        let held = ex.held();
        let server_caps = Caps {
            formats: Caps::uniform(
                &[
                    SampleFormat::S16Le,
                    SampleFormat::S24_3Le,
                    SampleFormat::S32Le,
                ],
                &FakeCaps::q1(false).formats[0].rates,
            ),
            ..FakeCaps::q1(false)
        };
        let sv = FakeSink::new(DevicePath("server".into()), server_caps, server);
        let exclusive_log = Log::default();
        let server_log = Log::default();
        let prepares = [ex.prepares(), sv.prepares()];
        let flushes = [ex.flushes(), sv.flushes()];
        let wire: Arc<Mutex<Vec<u8>>> = Arc::default();
        let spy = |inner, server, log| {
            Box::new(Spy {
                inner,
                server,
                log,
                wire: wire.clone(),
            })
        };
        let engine = Engine::new(
            spy(ex, false, exclusive_log.clone()),
            spy(sv, true, server_log.clone()),
        );
        Rig {
            engine,
            exclusive_log,
            server_log,
            held,
            prepares,
            flushes,
            wire,
        }
    }

    fn intent(bits: u32) -> Intent {
        Intent {
            channels: 2,
            file_rate: 44_100,
            dsd_rate: None,
            depth: SourceDepth::Integer(bits),
            lossy: false,
            narrowed: false,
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

    fn ebusy() -> Fault {
        Fault::Fail(SinkError::with_errno(SinkErrorKind::Busy, 16))
    }

    #[test]
    fn a_dac_taken_by_another_stops_the_ladder() {
        let script = Script::new().push(RungId::Exact, Point::Open, ebusy());
        let mut r = rig(script, Script::new());
        let v = play(&mut r, 24);
        assert!(r.engine.dac_busy());
        assert_eq!(rung(&r), None);
        assert!(r.server_log.lock().unwrap().is_empty());
        assert!(!r.engine.holds_exclusive());
        assert!(v.reasons().contains(&Reason::DeviceBusy));
        // El reintento entra cuando el otro suelta.
        assert!(play(&mut r, 24).is_bit_perfect());
        assert!(!r.engine.dac_busy());
    }

    #[test]
    fn everything_else_still_falls_to_shared() {
        for kind in [
            SinkErrorKind::Gone,
            SinkErrorKind::RateRejected,
            SinkErrorKind::Busy,
        ] {
            let script = Script::new().push(RungId::Exact, Point::Open, fail(kind));
            let mut r = rig(script, Script::new());
            play(&mut r, 24);
            assert_eq!(rung(&r), Some(RungId::Shared), "{kind:?}");
            assert!(!r.engine.dac_busy());
        }
        // Sin opt-in `hw:` ni se intenta.
        let script = Script::new().push(RungId::Exact, Point::Open, ebusy());
        let mut r = rig(script, Script::new());
        r.engine
            .play(&intent(24), &FakeCaps::q1(true), &Policy::default());
        assert_eq!(rung(&r), Some(RungId::Shared));
        assert!(!r.engine.dac_busy());
    }

    #[test]
    fn a_dac_taken_while_reopening_is_also_flagged() {
        let error = SinkError::new(SinkErrorKind::OpenFailed);
        let script = Script::new()
            .push(RungId::Exact, Point::Open, Fault::Pass)
            .push(RungId::Exact, Point::Open, ebusy())
            .push(RungId::Exact, Point::Flush, Fault::Fail(error));
        let mut r = rig(script, Script::new());
        play(&mut r, 24);
        assert!(r.engine.flush().is_err());
        assert!(r.engine.dac_busy());
        assert_eq!(rung(&r), None);
    }

    #[test]
    fn holding_the_device_is_about_the_route_not_the_verdict() {
        let mut r = rig(Script::new(), Script::new());
        assert!(!r.engine.holds_exclusive());
        play(&mut r, 24);
        r.engine.set_volume(-6.0);
        r.engine.pause().unwrap();
        assert!(!r.engine.verdict().is_bit_perfect());
        assert!(r.engine.holds_exclusive());
        r.engine.stop();
        assert!(!r.engine.holds_exclusive());
        r.engine
            .play(&intent(24), &FakeCaps::q1(true), &Policy::default());
        assert!(!r.engine.holds_exclusive());
    }

    #[test]
    fn volume_changes_on_the_fly_are_declared() {
        let mut r = rig(Script::new(), Script::new());
        r.engine
            .play(&intent(24), &FakeCaps::q1(true), &Policy::default());
        let declared = |v: PathVerdict| {
            v.findings()
                .iter()
                .any(|f| f.reason == Reason::SoftwareVolume)
        };
        r.engine.set_volume(-6.0);
        assert!(declared(r.engine.verdict()));
        r.engine.set_volume(0.0);
        assert!(!declared(r.engine.verdict()));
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
        let script =
            Script::new().push(RungId::Exact, Point::WriteAfter, fail(SinkErrorKind::Xrun));
        let mut r = rig(script, Script::new());
        assert!(play(&mut r, 24).is_bit_perfect());
        r.engine.write(&SourceBlock::S24In32(&[1, 2])).unwrap();
        r.engine.write(&SourceBlock::S24In32(&[3, 4])).unwrap();
        let v = r.engine.verdict();
        assert_eq!(v.severity(), Severity::NotBitPerfect);
        let xrun = v
            .findings()
            .iter()
            .find(|f| f.reason == Reason::Xrun)
            .unwrap();
        assert_eq!(xrun.detail.as_deref(), Some("1"));
    }

    #[test]
    fn exhausted_ladder_reports_every_failure() {
        let script = Script::new().push(RungId::Exact, Point::Open, fail(SinkErrorKind::Busy));
        let server =
            Script::new().push(RungId::Shared, Point::Open, fail(SinkErrorKind::OpenFailed));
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
        let script =
            Script::new().push(RungId::Exact, Point::WriteAfter, fail(SinkErrorKind::Gone));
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
        (r, move |ms| {
            *now.lock().unwrap() += Duration::from_millis(ms)
        })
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
    fn exclusive_is_green_from_the_readback_without_any_momentary() {
        let (mut r, advance) = timed(readings(&[false, false]));
        assert!(play(&mut r, 16).is_bit_perfect());
        advance(5_000);
        let v = r.engine.verdict();
        assert_eq!(rung(&r), Some(RungId::Exact));
        assert!(v.is_bit_perfect(), "{v:?}");
        // Verde, pero se dice que no hubo medición.
        assert!(v.reasons().contains(&Reason::Unmeasured));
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
        let script = readings(&[true, false, true]).push(
            RungId::Exact,
            Point::Momentary,
            Fault::Hz(Some(48_000.0)),
        );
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
            formats: Caps::uniform(
                &[SampleFormat::S24_3Le],
                &FakeCaps::q1(true).formats[0].rates,
            ),
            ..FakeCaps::q1(true)
        };
        let script = Script::new()
            .push(RungId::Shared, Point::DeviceHw, evidence)
            .push(RungId::Shared, Point::Momentary, evidence);
        r.engine.server = Box::new(Spy {
            inner: FakeSink::new(DevicePath("server".into()), caps, script),
            server: true,
            log: r.server_log.clone(),
            wire: r.wire.clone(),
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
        let f = v
            .findings()
            .iter()
            .find(|f| f.reason == Reason::Resampled)
            .unwrap();
        assert_eq!(f.detail.as_deref(), Some("44100 → 48000 Hz"));
        assert!(v.reasons().contains(&Reason::SharedServer));
    }

    #[test]
    fn server_that_cannot_be_read_adds_unmeasured() {
        let v = shared(Fault::Hz(None));
        assert_eq!(v.reasons(), &[Reason::SharedServer, Reason::Unmeasured]);
        let u = v
            .findings()
            .iter()
            .find(|f| f.reason == Reason::Unmeasured)
            .unwrap();
        assert_eq!(u.severity(), Severity::Degraded);
    }

    #[test]
    fn float_block_from_an_integer_source_is_declared() {
        let mut r = rig(Script::new(), Script::new());
        play(&mut r, 16);
        r.engine.write(&SourceBlock::F32(&[0.0, 0.0])).unwrap();
        assert!(
            r.engine
                .verdict()
                .reasons()
                .contains(&Reason::IntegerViaFloat)
        );
    }

    fn dsd_intent() -> Intent {
        Intent {
            file_rate: 88_200,
            dsd_rate: Some(2_822_400),
            ..intent(32)
        }
    }

    fn dsd_caps() -> Caps {
        Caps {
            native_dsd: true,
            native_rates: vec![88_200],
            dop: DopRates {
                confirmed: vec![2_822_400],
                rejected: Vec::new(),
            },
            ..FakeCaps::q1(true)
        }
    }

    /// El sink exclusivo del banco no sabe de DSD: se le ponen las capacidades.
    fn dsd_rig(script: Script) -> Rig {
        let mut r = rig(Script::new(), Script::new());
        let device = DevicePath("hw:CARD=Q1,DEV=0".into());
        r.engine.exclusive = Box::new(Spy {
            inner: FakeSink::new(device, dsd_caps(), script),
            server: false,
            log: r.exclusive_log.clone(),
            wire: r.wire.clone(),
        });
        r
    }

    fn play_dsd(r: &mut Rig) -> PathVerdict {
        r.engine.play(&dsd_intent(), &dsd_caps(), &opted())
    }

    #[test]
    fn a_failed_native_falls_to_dop_and_is_remembered() {
        let script =
            Script::new().push(RungId::Native, Point::Open, fail(SinkErrorKind::OpenFailed));
        let mut r = dsd_rig(script);
        let v = play_dsd(&mut r);
        assert_eq!(rung(&r), Some(RungId::Dop));
        assert_eq!(v.history().len(), 1);
        assert_eq!(v.history()[0].reason, Reason::DeviceOpenFailed);
        assert!(!v.reasons().contains(&Reason::DsdToPcm));
        assert!(!v.reasons().contains(&Reason::Resampled));
        assert!(r.server_log.lock().unwrap().is_empty());
    }

    #[test]
    fn a_busy_dac_on_native_tries_nothing_else() {
        let mut r = dsd_rig(Script::new().push(RungId::Native, Point::Open, ebusy()));
        play_dsd(&mut r);
        assert!(r.engine.dac_busy());
        assert_eq!(rung(&r), None);
        assert_eq!(r.exclusive_log.lock().unwrap().len(), 1);
        assert!(r.server_log.lock().unwrap().is_empty());
    }

    #[test]
    fn native_words_reach_the_sink_as_bytes_and_come_back_as_words() {
        let script = Script::new().push(RungId::Native, Point::PartialWrite, Fault::Partial(1));
        let mut r = dsd_rig(script);
        play_dsd(&mut r);
        assert_eq!(rung(&r), Some(RungId::Native));
        let words = [0x0102_0304, 0x0506_0708, 0x090A_0B0C, 0x0D0E_0F10];
        // Entra un cuadro: dos palabras, ocho bytes.
        let written = r.engine.write(&SourceBlock::S32(&words)).unwrap();
        assert_eq!(written.samples, 2);
        assert_eq!(r.engine.pending_frames(), Some(1));
        let written = r.engine.write(&SourceBlock::S32(&words[2..])).unwrap();
        assert_eq!(written.samples, 2);
        assert_eq!(r.engine.pending_frames(), Some(2));
    }

    #[test]
    fn native_is_green_and_never_claims_a_volume_it_did_not_apply() {
        let mut r = dsd_rig(Script::new());
        let v = play_dsd(&mut r);
        assert!(v.is_bit_perfect(), "{v:?}");
        r.engine.set_volume(-6.0);
        r.engine.write(&SourceBlock::S32(&[1, 2])).unwrap();
        assert_eq!(
            *r.wire.lock().unwrap(),
            SampleBlock::S32(&[1, 2]).to_bytes()
        );
        assert!(
            !r.engine
                .verdict()
                .reasons()
                .contains(&Reason::SoftwareVolume)
        );
    }

    #[test]
    fn dop_and_pcm_do_not_share_the_open_stream() {
        let mut r = dsd_rig(Script::new());
        let caps = Caps {
            native_rates: Vec::new(),
            ..dsd_caps()
        };
        r.engine.play(&dsd_intent(), &caps, &opted());
        assert_eq!(rung(&r), Some(RungId::Dop));
        let pcm = Intent {
            file_rate: 176_400,
            ..intent(24)
        };
        r.engine.play(&pcm, &caps, &opted());
        assert_eq!(rung(&r), Some(RungId::Exact));
        assert!(!r.engine.reused());
    }

    #[test]
    fn dsd_is_never_silence_and_says_it_is_pcm() {
        let mut r = rig(Script::new(), Script::new());
        let dsd = Intent {
            file_rate: 176_400,
            dsd_rate: Some(2_822_400),
            ..intent(1)
        };
        // Un DAC sin DSD nativo.
        let caps = Caps {
            native_rates: Vec::new(),
            ..FakeCaps::q1(true)
        };
        let v = r.engine.play(&dsd, &caps, &opted());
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
        let v = r
            .engine
            .play(&intent(24), &FakeCaps::q1(true), &Policy::default());
        assert_eq!(rung(&r), Some(RungId::Shared));
        assert!(r.exclusive_log.lock().unwrap().is_empty());
        assert!(v.history().is_empty());
    }

    #[test]
    fn a_format_that_stops_short_does_not_cause_truncation() {
        let mut r = rig(Script::new(), Script::new());
        let rates = |hz: &[u32]| RateSet::discrete(hz);
        let mut caps = FakeCaps::q1(true);
        caps.formats = Caps::uniform(&[SampleFormat::S24_3Le], &rates(&[96_000]));
        caps.formats.extend(Caps::uniform(
            &[SampleFormat::S16Le, SampleFormat::S32Le],
            &rates(&[96_000, 192_000]),
        ));
        r.engine.exclusive = Box::new(Spy {
            inner: FakeSink::new(
                DevicePath("hw:CARD=Q1,DEV=0".into()),
                caps.clone(),
                Script::new(),
            ),
            server: false,
            log: r.exclusive_log.clone(),
            wire: r.wire.clone(),
        });
        let high = Intent {
            file_rate: 192_000,
            ..intent(24)
        };
        let v = r.engine.play(&high, &caps, &opted());
        assert_eq!(rung(&r), Some(RungId::Exact));
        assert!(v.is_bit_perfect(), "{v:?}");
        assert!(v.history().is_empty());
    }

    #[test]
    fn rates_outside_the_device_end_in_the_server() {
        let mut r = rig(Script::new(), Script::new());
        let caps = Caps {
            formats: Caps::uniform(&[SampleFormat::S32Le], &RateSet::default()),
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
        let script =
            Script::new().push(RungId::Exact, Point::WriteAfter, fail(SinkErrorKind::Xrun));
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
        let script = Script::new().push(RungId::Exact, Point::Open, fail(SinkErrorKind::Busy));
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

    fn start(r: &mut Rig, intent: &Intent, policy: &Policy) -> PathVerdict {
        r.engine.play(intent, &FakeCaps::q1(true), policy)
    }

    fn at(db: f64) -> Policy {
        let mut p = opted();
        p.dsp.volume_db = db;
        p
    }

    #[test]
    fn same_four_reuses_the_pcm_without_prepare() {
        let mut r = rig(Script::new(), Script::new());
        play(&mut r, 16);
        feed(&mut r);
        // Otra profundidad, mismo PCM: S32 en el DAC.
        let v = play(&mut r, 24);
        assert_eq!((count(&r.prepares[0]), count(&r.flushes[0])), (1, 1));
        assert_eq!(r.engine.pending_frames(), Some(0));
        assert!(v.is_bit_perfect(), "{v:?}");
        // El empaquetador es el del tema nuevo.
        r.engine
            .write(&SourceBlock::S24In32(&[0x123456, 0]))
            .unwrap();
        assert_eq!(&r.wire.lock().unwrap()[..4], [0x00, 0x56, 0x34, 0x12]);
    }

    #[test]
    fn a_new_rate_prepares() {
        let mut r = rig(Script::new(), Script::new());
        play(&mut r, 24);
        let mut next = intent(24);
        next.file_rate = 48_000;
        start(&mut r, &next, &opted());
        assert_eq!((count(&r.prepares[0]), count(&r.flushes[0])), (2, 0));
    }

    #[test]
    fn a_new_format_prepares() {
        // Por servidor el formato sigue al archivo: S16 y S24_3.
        let mut r = rig(Script::new(), Script::new());
        start(&mut r, &intent(16), &Policy::default());
        start(&mut r, &intent(24), &Policy::default());
        assert_eq!((count(&r.prepares[1]), count(&r.flushes[1])), (2, 0));
    }

    #[test]
    fn new_channels_prepare() {
        let mut r = rig(Script::new(), Script::new());
        play(&mut r, 24);
        let mut next = intent(24);
        next.channels = 1;
        start(&mut r, &next, &opted());
        assert_eq!((count(&r.prepares[0]), count(&r.flushes[0])), (2, 0));
    }

    #[test]
    fn a_new_device_prepares() {
        // Misma tasa, formato y canales; cambia solo el destino.
        let mut r = rig(Script::new(), Script::new());
        play(&mut r, 32);
        start(&mut r, &intent(32), &Policy::default());
        assert_eq!((count(&r.prepares[1]), count(&r.flushes[1])), (1, 0));
        assert!(!r.held.load(Ordering::SeqCst));
        play(&mut r, 32);
        assert_eq!((count(&r.prepares[0]), count(&r.flushes[0])), (2, 0));
    }

    #[test]
    fn reuse_inherits_neither_history_nor_xruns() {
        let script = Script::new()
            .push(RungId::Exact, Point::Open, fail(SinkErrorKind::Busy))
            .push(RungId::Exact, Point::Open, Fault::Pass)
            .push(RungId::Exact, Point::WriteAfter, fail(SinkErrorKind::Xrun));
        let mut r = rig(script, Script::new());
        // Primer tema: Exact ocupado. El segundo entra; el tercero reutiliza.
        assert!(!play(&mut r, 24).history().is_empty());
        play(&mut r, 24);
        feed(&mut r);
        assert!(r.engine.verdict().reasons().contains(&Reason::Xrun));
        let v = play(&mut r, 24);
        assert_eq!(count(&r.flushes[0]), 1);
        assert!(v.history().is_empty());
        assert!(!v.reasons().contains(&Reason::Xrun));
    }

    #[test]
    fn a_failed_reuse_is_declared_and_prepares() {
        let error = SinkError::new(SinkErrorKind::OpenFailed);
        let script = Script::new().push(RungId::Exact, Point::Flush, Fault::Fail(error));
        let mut r = rig(script, Script::new());
        play(&mut r, 24);
        let v = play(&mut r, 24);
        assert_eq!(count(&r.prepares[0]), 2);
        assert_eq!(rung(&r), Some(RungId::Exact));
        assert_eq!(v.history()[0].reason, Reason::ReuseFailed);
        feed(&mut r);
        // El siguiente ya no lo arrastra.
        assert!(play(&mut r, 24).history().is_empty());
    }

    #[test]
    fn reuse_leaves_the_pause_and_restarts_the_witness() {
        let (mut r, advance) = timed(readings(&[true, false, true]));
        play(&mut r, 24);
        advance(2_001);
        assert!(!r.engine.verdict().is_bit_perfect());
        r.engine.pause().unwrap();
        let v = play(&mut r, 24);
        assert_eq!(count(&r.flushes[0]), 1);
        assert!(v.is_bit_perfect(), "{v:?}");
        feed(&mut r);
    }

    #[test]
    fn volume_at_max_reaches_the_device_untouched() {
        let mut r = rig(Script::new(), Script::new());
        let v = start(&mut r, &intent(24), &at(0.0));
        r.engine
            .write(&SourceBlock::S24In32(&[0x7F_FFFF, -0x80_0000]))
            .unwrap();
        assert_eq!(
            *r.wire.lock().unwrap(),
            [0, 0xFF, 0xFF, 0x7F, 0, 0, 0, 0x80]
        );
        assert!(v.is_bit_perfect(), "{v:?}");
    }

    #[test]
    fn volume_below_max_scales_and_is_painted() {
        let mut r = rig(Script::new(), Script::new());
        start(&mut r, &intent(24), &at(0.0));
        // Cambia solo el volumen: se reutiliza y se aplica.
        let v = start(&mut r, &intent(24), &at(20.0 * 0.5f64.log10()));
        assert_eq!(count(&r.flushes[0]), 1);
        r.engine
            .write(&SourceBlock::S24In32(&[1000, -1000]))
            .unwrap();
        let expected: Vec<u8> = [500i32 << 8, -500 << 8]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        assert_eq!(*r.wire.lock().unwrap(), expected);
        assert_eq!(v.severity(), Severity::NotBitPerfect);
        let f = v
            .findings()
            .iter()
            .find(|f| f.reason == Reason::SoftwareVolume)
            .unwrap();
        assert_eq!(f.detail.as_deref(), Some("-6.0 dB"));
    }

    #[test]
    fn clipping_is_declared_once_across_partial_writes() {
        let script = Script::new().push(RungId::Exact, Point::PartialWrite, Fault::Partial(1));
        let mut r = rig(script, Script::new());
        start(&mut r, &intent(24), &at(6.0));
        let block = [0x7F_FFFF; 4];
        let first = r.engine.write(&SourceBlock::S24In32(&block)).unwrap();
        assert_eq!(first.samples, 2);
        r.engine
            .write(&SourceBlock::S24In32(&block[first.samples..]))
            .unwrap();
        let v = r.engine.verdict();
        let f = v
            .findings()
            .iter()
            .find(|f| f.reason == Reason::VolumeClipped)
            .unwrap();
        assert_eq!(f.detail.as_deref(), Some("4"));
    }

    /// Retiene de verdad: a diferencia de `FakeSink`, su `prepare` no suelta
    /// lo propio y da `Busy` si nadie llamó antes a `stop`.
    struct Holding {
        inner: Spy,
        held: bool,
    }

    impl PcmSink for Holding {
        fn device(&self) -> &DevicePath {
            self.inner.device()
        }
        fn prepare(&mut self, attempt: &Attempt) -> Result<Prepared, SinkError> {
            if self.held {
                return Err(SinkError::new(SinkErrorKind::Busy));
            }
            let prepared = self.inner.prepare(attempt)?;
            self.held = true;
            Ok(prepared)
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
            self.held = false;
            self.inner.stop()
        }
        fn xruns(&self) -> u64 {
            self.inner.xruns()
        }
    }

    #[test]
    fn a_failed_reuse_releases_the_device_before_preparing() {
        // Los dos pasos que pueden fallar: `flush`, y `resume` si había pausa.
        for (point, paused) in [(Point::Flush, false), (Point::Resume, true)] {
            let error = SinkError::new(SinkErrorKind::OpenFailed);
            let script = Script::new().push(RungId::Exact, point, Fault::Fail(error));
            let mut r = rig(Script::new(), Script::new());
            let caps = FakeCaps::q1(true);
            r.engine.exclusive = Box::new(Holding {
                inner: Spy {
                    inner: FakeSink::new(DevicePath("hw:CARD=Q1,DEV=0".into()), caps, script),
                    server: false,
                    log: r.exclusive_log.clone(),
                    wire: r.wire.clone(),
                },
                held: false,
            });
            play(&mut r, 24);
            if paused {
                r.engine.pause().unwrap();
            }
            let v = play(&mut r, 24);
            assert_eq!(rung(&r), Some(RungId::Exact), "{point:?}");
            assert_eq!(v.history().len(), 1, "{point:?}");
            assert_eq!(v.history()[0].reason, Reason::ReuseFailed, "{point:?}");
            assert_eq!(r.exclusive_log.lock().unwrap().len(), 2, "{point:?}");
            assert!(r.server_log.lock().unwrap().is_empty(), "{point:?}");
        }
    }

    #[test]
    fn unconfirmed_dop_plays_criba_and_says_so_and_confirmed_dop_can_be_green() {
        let without_native = |dop| Caps {
            native_dsd: false,
            native_rates: Vec::new(),
            dop,
            ..dsd_caps()
        };
        let mut r = dsd_rig(Script::new());
        let v = r.engine.play(
            &dsd_intent(),
            &without_native(DopRates::default()),
            &opted(),
        );
        assert_eq!(rung(&r), Some(RungId::Shared));
        assert_eq!(v.dsd_path(), DsdOutput::Pcm);
        assert!(v.reasons().contains(&Reason::DopUnconfirmed));
        // Con volumen iba por CRIBA igual: no se avisa.
        r.engine.set_volume(-6.0);
        assert!(
            !r.engine
                .verdict()
                .reasons()
                .contains(&Reason::DopUnconfirmed)
        );
        assert!(r.exclusive_log.lock().unwrap().is_empty());

        let confirmed = DopRates {
            confirmed: vec![2_822_400],
            rejected: Vec::new(),
        };
        let v = r
            .engine
            .play(&dsd_intent(), &without_native(confirmed), &opted());
        assert_eq!(rung(&r), Some(RungId::Dop));
        assert_eq!(v.dsd_path(), DsdOutput::Dop);
        assert!(v.is_bit_perfect(), "{v:?}");
    }
}
