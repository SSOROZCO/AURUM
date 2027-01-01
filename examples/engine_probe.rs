// examples/engine_probe.rs
//! El motor contra el Q1 real: `AlsaSink` como exclusivo y un `FakeSink` en
//! lugar del servidor. No usa la app. El servidor falso no suena.
//!
//!     cargo +stable run --example engine_probe -- hw:CARD=Q1,DEV=0

#[cfg(target_os = "linux")]
#[path = "../src/alsa_sink.rs"]
mod alsa_sink;
#[cfg(target_os = "linux")]
#[path = "../src/engine.rs"]
mod engine;
#[cfg(target_os = "linux")]
#[path = "../src/hal.rs"]
mod hal;
#[cfg(target_os = "linux")]
#[path = "../src/ladder.rs"]
mod ladder;
#[cfg(target_os = "linux")]
#[path = "../src/packer.rs"]
mod packer;
#[cfg(target_os = "linux")]
#[path = "../src/probe.rs"]
mod probe;
#[cfg(target_os = "linux")]
#[path = "../src/verdict.rs"]
mod verdict;

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("engine_probe es solo para Linux");
}

#[cfg(target_os = "linux")]
fn main() {
    let device = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "hw:CARD=Q1,DEV=0".to_string());
    linux::run(&device);
}

#[cfg(target_os = "linux")]
mod linux {
    use crate::alsa_sink::AlsaSink;
    use crate::engine::Engine;
    use crate::hal::{
        Attempt, DevicePath, FakeCaps, FakeSink, Intent, PcmSink, Policy, Prepared, Script,
        SinkError, Target, Written,
    };
    use crate::packer::{SampleBlock, SourceBlock};
    use crate::probe::SampleFormat;
    use crate::verdict::{Lang, PathVerdict, SourceDepth};
    use std::sync::{Arc, Mutex};
    use std::thread::sleep;
    use std::time::{Duration, Instant};

    const RATE: u32 = 44_100;
    const TONE_HZ: f64 = 440.0;
    /// -30 dBFS en 24 bits: suave.
    const AMPLITUDE: f64 = 0.0316 * 8_388_607.0;
    const CHUNK_FRAMES: usize = 1_024;

    /// Lo que se ve desde afuera del motor.
    #[derive(Default)]
    struct Seen {
        momentary: Option<f64>,
        prepares: Vec<Duration>,
    }

    /// Envuelve el sink real: cronometra `prepare` y guarda el último
    /// momentary que leyó el motor. No cambia nada.
    struct Tap {
        inner: AlsaSink,
        seen: Arc<Mutex<Seen>>,
    }

    impl PcmSink for Tap {
        fn device(&self) -> &DevicePath {
            self.inner.device()
        }
        fn prepare(&mut self, attempt: &Attempt) -> Result<Prepared, SinkError> {
            let started = Instant::now();
            let result = self.inner.prepare(attempt);
            let took = started.elapsed();
            println!(
                "  prepare {:?} {} {} Hz: {result:?} en {:.3} ms",
                attempt.rung,
                attempt.format.as_str(),
                attempt.rate,
                millis(took)
            );
            self.seen.lock().unwrap().prepares.push(took);
            result
        }
        fn write(&mut self, block: &SampleBlock<'_>) -> Result<Written, SinkError> {
            self.inner.write(block)
        }
        fn momentary_hz(&mut self) -> Option<f64> {
            let hz = self.inner.momentary_hz();
            self.seen.lock().unwrap().momentary = hz;
            hz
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
            let started = Instant::now();
            let result = self.inner.flush();
            println!("  flush: {result:?} en {:.3} ms", millis(started.elapsed()));
            result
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
    }

    /// `FakeSink` solo acepta destinos exclusivos: acá hace de servidor.
    struct FakeServer(FakeSink);

    impl PcmSink for FakeServer {
        fn device(&self) -> &DevicePath {
            self.0.device()
        }
        fn prepare(&mut self, attempt: &Attempt) -> Result<Prepared, SinkError> {
            let mut a = attempt.clone();
            a.target = Target::Exclusive(self.0.device().clone());
            let result = self.0.prepare(&a);
            println!("  prepare {:?} en el servidor FALSO: {result:?}", a.rung);
            result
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
        fn running(&mut self) -> bool {
            self.0.running()
        }
    }

    fn millis(d: Duration) -> f64 {
        d.as_secs_f64() * 1000.0
    }

    fn server() -> FakeServer {
        let caps = crate::hal::Caps {
            formats: crate::hal::Caps::uniform(
                &[
                    SampleFormat::S16Le,
                    SampleFormat::S24_3Le,
                    SampleFormat::S32Le,
                ],
                &FakeCaps::q1(false).formats[0].rates,
            ),
            ..FakeCaps::q1(false)
        };
        FakeServer(FakeSink::new(
            DevicePath("servidor-falso".into()),
            caps,
            Script::new(),
        ))
    }

    fn play(engine: &mut Engine) -> PathVerdict {
        let intent = Intent {
            channels: 2,
            file_rate: RATE,
            dsd_rate: None,
            depth: SourceDepth::Integer(24),
            lossy: false,
            narrowed: false,
        };
        let policy = Policy {
            exclusive: true,
            ..Policy::default()
        };
        engine.play(&intent, &FakeCaps::q1(true), &policy)
    }

    fn print_verdict(label: &str, engine: &Engine, v: &PathVerdict) {
        println!("--- veredicto: {label}");
        match engine.attempt() {
            Some(a) => println!(
                "escalón: {:?}, {} a {} Hz, {:?}",
                a.rung,
                a.format.as_str(),
                a.rate,
                a.target
            ),
            None => println!("escalón: ninguno (agotado)"),
        }
        println!("severidad: {:?}", v.severity());
        let reasons: Vec<&str> = v.reasons().into_iter().map(|r| r.code()).collect();
        println!("razones: {reasons:?}");
        println!("historial: {} entradas", v.history().len());
        println!("{}", v.render(Lang::Es));
    }

    /// Escribe `seconds` de tono. `frame` sigue entre llamadas para que la
    /// fase no salte.
    fn tone(engine: &mut Engine, seen: &Mutex<Seen>, frame: &mut u64, seconds: u32) {
        let total = (RATE * seconds) as usize;
        let started = Instant::now();
        let mut next = Duration::from_millis(500);
        let mut done = 0;
        while done < total {
            let frames = CHUNK_FRAMES.min(total - done);
            let block: Vec<i32> = (0..frames)
                .flat_map(|i| {
                    let t = (*frame + i as u64) as f64 / f64::from(RATE);
                    let v = (AMPLITUDE * (std::f64::consts::TAU * TONE_HZ * t).sin()) as i32;
                    [v, v]
                })
                .collect();
            let mut sent = 0;
            while sent < block.len() {
                match engine.write(&SourceBlock::S24In32(&block[sent..])) {
                    Ok(w) if w.samples > 0 => sent += w.samples,
                    Ok(_) => {
                        println!("write: no entró ninguna muestra");
                        return;
                    }
                    Err(e) => {
                        println!("write: {e:?}");
                        let v = engine.verdict();
                        print_verdict("tras el error de escritura", engine, &v);
                        return;
                    }
                }
            }
            done += frames;
            *frame += frames as u64;
            if started.elapsed() >= next || done == total {
                next += Duration::from_millis(500);
                let v = engine.verdict();
                let momentary = seen.lock().unwrap().momentary;
                print_verdict(
                    &format!(
                        "t={:.2}s cuadros={done} momentary={momentary:?}",
                        started.elapsed().as_secs_f64()
                    ),
                    engine,
                    &v,
                );
            }
        }
        println!(
            "escritos {done} cuadros en {:.3} s",
            started.elapsed().as_secs_f64()
        );
    }

    pub fn run(device: &str) {
        println!("dispositivo: {device}");
        let seen = Arc::new(Mutex::new(Seen::default()));
        let tap = Tap {
            inner: AlsaSink::new(DevicePath(device.to_string())),
            seen: Arc::clone(&seen),
        };
        let mut engine = Engine::new(Box::new(tap), Box::new(server()));
        let mut frame = 0;

        println!("\n== 1. play ==");
        let v = play(&mut engine);
        print_verdict("play", &engine, &v);
        if engine.attempt().is_some_and(|a| a.target == Target::Server) {
            println!("AVISO: ganó Shared. El servidor es falso: no va a sonar nada.");
        }

        println!("\n== 2. 3 segundos de tono a 440 Hz ==");
        tone(&mut engine, &seen, &mut frame, 3);

        println!("\n== 3. pausa 1 s, reanudar, 1 s más ==");
        match engine.pause() {
            Ok(()) => println!("pause: ok"),
            Err(e) => println!("pause: {e:?}"),
        }
        let v = engine.verdict();
        print_verdict("en pausa", &engine, &v);
        sleep(Duration::from_secs(1));
        match engine.resume() {
            Ok(()) => println!("resume: ok"),
            Err(e) => println!("resume: {e:?}"),
        }
        tone(&mut engine, &seen, &mut frame, 1);

        println!("\n== 4. flush sin reabrir, 1 s más ==");
        let before = seen.lock().unwrap().prepares.len();
        println!("pendientes antes: {:?}", engine.pending_frames());
        let flushed = engine.flush();
        println!("flush del motor: {flushed:?}");
        println!("pendientes después: {:?}", engine.pending_frames());
        tone(&mut engine, &seen, &mut frame, 1);
        let extra = seen.lock().unwrap().prepares.len() - before;
        println!("prepare llamados por el flush: {extra}");
        match engine.drain() {
            Ok(()) => println!("drain: ok, pendientes {:?}", engine.pending_frames()),
            Err(e) => println!("drain: {e:?}"),
        }

        println!("\n== 5. stop y play inmediato ==");
        let before = seen.lock().unwrap().prepares.len();
        let started = Instant::now();
        engine.stop();
        println!("stop volvió en {:.3} ms", millis(started.elapsed()));
        let started = Instant::now();
        let v = play(&mut engine);
        println!("segundo play volvió en {:.3} ms", millis(started.elapsed()));
        {
            let seen = seen.lock().unwrap();
            let first = seen.prepares.first();
            let second = seen.prepares.get(before);
            if let (Some(&first), Some(&second)) = (first, second) {
                println!(
                    "prepare sin cierre pendiente: {:.3} ms; con cierre pendiente: {:.3} ms; \
                     diferencia: {:.3} ms",
                    millis(first),
                    millis(second),
                    millis(second) - millis(first)
                );
            }
        }
        print_verdict("segundo play", &engine, &v);

        println!("\n== 6. stop final ==");
        let started = Instant::now();
        engine.stop();
        println!("stop volvió en {:.3} ms", millis(started.elapsed()));
        println!("fin");
    }
}
