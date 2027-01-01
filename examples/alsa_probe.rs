// examples/alsa_probe.rs
//! Harness ALSA mínimo para medir el hardware antes de escribir el sink real.
//! No usa el motor. Imprime crudo lo que pasa y no interpreta.
//!
//!     cargo +stable run --example alsa_probe -- hw:CARD=Q1,DEV=0

#[cfg(target_os = "linux")]
#[path = "../src/probe.rs"]
mod probe;

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("alsa_probe es solo para Linux");
}

#[cfg(target_os = "linux")]
fn main() {
    let device = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "hw:CARD=Q1,DEV=0".to_string());
    if let Err(e) = linux::run(&device) {
        println!("ABORTADO: {e}");
        std::process::exit(1);
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::probe;
    use alsa::Direction;
    use alsa::ValueOr;
    use alsa::pcm::{Access, Format, Frames, HwParams, PCM};
    use std::path::PathBuf;
    use std::thread::sleep;
    use std::time::{Duration, Instant};

    const RATE: u32 = 44_100;
    const CHANNELS: u32 = 2;
    const PERIOD: Frames = 1_024;
    const BUFFER: Frames = 8_192;
    const REOPEN_STEP: Duration = Duration::from_millis(10);
    const REOPEN_LIMIT: Duration = Duration::from_secs(10);

    /// Rutas de `/proc/asound` de la tarjeta abierta.
    struct Proc {
        stream: PathBuf,
        hw_params: PathBuf,
        status: PathBuf,
    }

    /// Siempre sin bloqueo: un `open` bloqueante sobre un `hw:` ocupado espera
    /// a que se libere en vez de devolver el error.
    fn open(device: &str) -> alsa::Result<PCM> {
        PCM::new(device, Direction::Playback, true)
    }

    pub fn run(device: &str) -> Result<(), String> {
        println!("dispositivo: {device}");

        println!("\n== 1. abrir y negociar ==");
        let pcm = open(device).map_err(|e| format!("open: {e} [errno {}]", e.errno()))?;
        println!("open: ok");
        let proc = proc_paths(&pcm);
        configure(&pcm)?;
        if let Some(p) = &proc {
            dump(&p.hw_params);
        }

        println!("\n== 2. 2 segundos de silencio ==");
        write_silence(&pcm, proc.as_ref(), 2)?;
        if let Some(p) = &proc {
            dump(&p.status);
        }

        println!("\n== 3. pausa y reanudación ==");
        match pcm.hw_params_current() {
            Ok(h) => println!("can_pause (hw_params): {}", h.can_pause()),
            Err(e) => println!("hw_params_current: {e}"),
        }
        println!("estado antes: {:?}", pcm.state());
        report("pause(true)", pcm.pause(true));
        println!("estado en pausa: {:?}", pcm.state());
        sleep(Duration::from_secs(1));
        println!("estado tras 1 s: {:?}", pcm.state());
        report("pause(false)", pcm.pause(false));
        println!("estado tras reanudar: {:?}", pcm.state());
        write_silence(&pcm, proc.as_ref(), 1)?;

        println!("\n== 4. segundo open con el primero retenido ==");
        println!("estado del primero: {:?}", pcm.state());
        if let Some(p) = &proc {
            dump(&p.status);
        }
        match open(device) {
            Ok(_second) => println!("el segundo open ABRIÓ: no hubo error"),
            Err(e) => println!("error: {e} [func {}, errno {}]", e.func(), e.errno()),
        }

        println!("\n== 5. cerrar y reabrir cada 10 ms ==");
        report("drop", pcm.drop());
        reopen(device, pcm);
        Ok(())
    }

    fn report(what: &str, result: alsa::Result<()>) {
        match result {
            Ok(()) => println!("{what}: ok"),
            Err(e) => println!("{what}: {e} [errno {}]", e.errno()),
        }
    }

    fn proc_paths(pcm: &PCM) -> Option<Proc> {
        let info = match pcm.info() {
            Ok(i) => i,
            Err(e) => {
                println!("info: {e}");
                return None;
            }
        };
        let (card, dev) = (info.get_card(), info.get_device());
        println!("tarjeta {card}, dispositivo {dev}");
        if card < 0 {
            println!("sin tarjeta: no hay /proc/asound que leer");
            return None;
        }
        let root = PathBuf::from(probe::PROC_ASOUND).join(format!("card{card}"));
        Some(Proc {
            stream: root.join(format!("stream{dev}")),
            hw_params: root.join(format!("pcm{dev}p/sub0/hw_params")),
            status: root.join(format!("pcm{dev}p/sub0/status")),
        })
    }

    fn dump(path: &std::path::Path) {
        println!("--- {}", path.display());
        match std::fs::read_to_string(path) {
            Ok(text) => print!("{text}"),
            Err(e) => println!("{e}"),
        }
        println!("---");
    }

    fn configure(pcm: &PCM) -> Result<(), String> {
        let step = |what: &str, e: alsa::Error| format!("{what}: {e} [errno {}]", e.errno());
        {
            let hwp = HwParams::any(pcm).map_err(|e| step("hw_params_any", e))?;
            hwp.set_rate_resample(false)
                .map_err(|e| step("set_rate_resample", e))?;
            hwp.set_access(Access::RWInterleaved)
                .map_err(|e| step("set_access", e))?;
            hwp.set_format(Format::S32LE)
                .map_err(|e| step("set_format S32_LE", e))?;
            hwp.set_channels(CHANNELS)
                .map_err(|e| step("set_channels", e))?;
            hwp.set_rate(RATE, ValueOr::Nearest)
                .map_err(|e| step("set_rate", e))?;
            hwp.set_period_size_near(PERIOD, ValueOr::Nearest)
                .map_err(|e| step("set_period_size_near", e))?;
            hwp.set_buffer_size_near(BUFFER)
                .map_err(|e| step("set_buffer_size_near", e))?;
            pcm.hw_params(&hwp).map_err(|e| step("hw_params", e))?;
        }

        let got = pcm
            .hw_params_current()
            .map_err(|e| step("hw_params_current", e))?;
        println!("{:<12} {:>10} {:>10}", "campo", "pedido", "obtenido");
        row(
            "formato",
            "S32_LE",
            got.get_format().map(|f| format!("{f:?}")),
        );
        row("tasa", RATE, got.get_rate());
        row("canales", CHANNELS, got.get_channels());
        row("period_size", PERIOD, got.get_period_size());
        row("buffer_size", BUFFER, got.get_buffer_size());
        row("periods", BUFFER / PERIOD, got.get_periods());

        // Arranca recién con el búfer lleno.
        let buffer = got.get_buffer_size().map_err(|e| step("buffer_size", e))?;
        let swp = pcm
            .sw_params_current()
            .map_err(|e| step("sw_params_current", e))?;
        swp.set_start_threshold(buffer)
            .map_err(|e| step("set_start_threshold", e))?;
        pcm.sw_params(&swp).map_err(|e| step("sw_params", e))?;
        println!("start_threshold: {:?}", swp.get_start_threshold());
        Ok(())
    }

    fn row<A: std::fmt::Display, B: std::fmt::Display>(
        name: &str,
        wanted: A,
        got: alsa::Result<B>,
    ) {
        let got = got.map_or_else(|e| e.to_string(), |v| v.to_string());
        println!("{name:<12} {wanted:>10} {got:>10}");
    }

    /// Escribe `seconds` de ceros. El ritmo lo marca el dispositivo.
    fn write_silence(pcm: &PCM, proc: Option<&Proc>, seconds: u32) -> Result<(), String> {
        let io = pcm.io_checked::<i32>().map_err(|e| format!("io: {e}"))?;
        let period = pcm
            .hw_params_current()
            .and_then(|h| h.get_period_size())
            .map_err(|e| format!("period_size: {e}"))?;
        let total = (RATE * seconds) as usize;
        let zeros = vec![0i32; period as usize * CHANNELS as usize];
        let started = Instant::now();
        let mut next_read = Duration::from_millis(250);
        let (mut done, mut errors) = (0usize, 0u32);

        while done < total {
            let frames = (total - done).min(period as usize);
            match io.writei(&zeros[..frames * CHANNELS as usize]) {
                Ok(n) => done += n,
                Err(e) if e.errno() == 11 => {
                    // EAGAIN: búfer lleno, se espera al dispositivo.
                    if let Err(e) = pcm.wait(Some(1000)) {
                        println!("wait: {e} [errno {}]", e.errno());
                    }
                }
                Err(e) => {
                    errors += 1;
                    println!(
                        "writei en cuadro {done}: {e} [errno {}], estado {:?}",
                        e.errno(),
                        pcm.state()
                    );
                    if errors > 5 {
                        return Err("demasiados errores de escritura".into());
                    }
                    report("recover", pcm.try_recover(e, true));
                }
            }
            if started.elapsed() >= next_read {
                next_read += Duration::from_millis(250);
                momentary(proc, started.elapsed(), done);
            }
            if started.elapsed() > Duration::from_secs(u64::from(seconds) + 5) {
                return Err(format!("el dispositivo no consume: {done}/{total} cuadros"));
            }
        }
        println!(
            "escritos {done} cuadros en {:.3} s, {errors} errores, estado {:?}",
            started.elapsed().as_secs_f64(),
            pcm.state()
        );
        Ok(())
    }

    /// La misma lectura que hace `probe.rs`, con la línea cruda al lado.
    fn momentary(proc: Option<&Proc>, at: Duration, frames: usize) {
        let Some(p) = proc else { return };
        let prefix = format!("t={:.2}s cuadros={frames}", at.as_secs_f64());
        match std::fs::read_to_string(&p.stream) {
            Ok(text) => {
                let raw: Vec<&str> = text
                    .lines()
                    .filter(|l| l.contains("Momentary freq"))
                    .map(str::trim)
                    .collect();
                println!(
                    "{prefix} momentary={:?} crudo={raw:?}",
                    probe::parse_momentary_freq(&text)
                );
            }
            Err(e) => println!("{prefix} {}: {e}", p.stream.display()),
        }
    }

    /// Cierra `held` y mide hasta que un `open` vuelve a funcionar.
    fn reopen(device: &str, held: PCM) {
        let started = Instant::now();
        drop(held);
        println!("close: {:.3} ms", millis(started));
        let mut attempts = 0u32;
        let mut last = String::new();
        loop {
            attempts += 1;
            match open(device) {
                Ok(_) => {
                    println!(
                        "abrió en el intento {attempts}: {:.3} ms desde el cierre",
                        millis(started)
                    );
                    return;
                }
                Err(e) => {
                    let text = format!("{e} [errno {}]", e.errno());
                    // Cada error distinto se imprime; los repetidos se cuentan.
                    if text != last {
                        println!("intento {attempts} ({:.3} ms): {text}", millis(started));
                        last = text;
                    }
                }
            }
            if started.elapsed() > REOPEN_LIMIT {
                println!("sin abrir tras {attempts} intentos; último error: {last}");
                return;
            }
            sleep(REOPEN_STEP);
        }
    }

    fn millis(since: Instant) -> f64 {
        since.elapsed().as_secs_f64() * 1000.0
    }
}
