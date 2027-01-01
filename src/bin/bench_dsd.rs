#[path = "../dsd.rs"]
mod dsd;
use std::time::Instant;
fn main() {
    let path = std::env::args()
        .nth(1)
        .expect("uso: bench_dsd <archivo.dsf|dff> [segundos]");
    let secs: f64 = std::env::args()
        .nth(2)
        .and_then(|s| s.parse().ok())
        .unwrap_or(60.0);
    let mut stream =
        dsd::DsdStream::open(std::path::Path::new(&path), 48000).expect("no pude abrir");
    let target = (secs * 48000.0 * 2.0) as usize;
    let t = Instant::now();
    let mut n = 0usize;
    let mut sum = 0.0f64;
    let mut sumsq = 0.0f64;
    let mut peak = 0.0f32;
    while n < target {
        match stream.next() {
            Some(v) => {
                sum += v as f64;
                sumsq += (v as f64) * (v as f64);
                peak = peak.max(v.abs());
                n += 1;
            }
            None => break,
        }
    }
    let dt = t.elapsed().as_secs_f64();
    println!(
        "muestras: {}  audio: {:.1} s  tiempo: {:.3} s  velocidad: {:.1}x tiempo real",
        n,
        n as f64 / 96000.0,
        dt,
        (n as f64 / 96000.0) / dt
    );
    println!(
        "rms: {:.6}  suma: {:.6}  pico: {:.4}",
        (sumsq / n as f64).sqrt(),
        sum,
        peak
    );
}
