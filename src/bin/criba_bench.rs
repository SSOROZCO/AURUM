#[path = "../dsd.rs"]
mod dsd;
use std::io::{Read, Seek, SeekFrom};
use std::time::Instant;

#[path = "../criba.rs"]
mod criba;
use criba::Criba;
fn main() {
    let path = std::env::args()
        .nth(1)
        .expect("uso: criba_bench <archivo> [segundos]");
    let secs: f64 = std::env::args()
        .nth(2)
        .and_then(|s| s.parse().ok())
        .unwrap_or(60.0);
    let info = dsd::parse_dsd_header(std::path::Path::new(&path)).expect("header");
    println!(
        "sr={} dff={} block={}",
        info.sample_rate, info.is_dff, info.block_size
    );
    let mut f = std::fs::File::open(&path).unwrap();
    f.seek(SeekFrom::Start(info.data_offset)).unwrap();
    let mut cl = Criba::new(info.sample_rate, info.is_dff);
    let mut cr = Criba::new(info.sample_rate, info.is_dff);
    let target = (secs * 48000.0) as usize;
    let mut n = 0usize;
    let mut sum = 0.0f64;
    let mut sumsq = 0.0f64;
    let mut peak = 0.0f32;
    let t = Instant::now();
    let mut buf = vec![
        0u8;
        if info.is_dff {
            65536
        } else {
            info.block_size * 2
        }
    ];
    'outer: loop {
        let read = f.read(&mut buf).unwrap();
        if read == 0 {
            break;
        }
        if info.is_dff {
            for pair in buf[..read].chunks_exact(2) {
                if let Some(v) = cl.push_byte(pair[0]) {
                    sum += v as f64;
                    sumsq += (v as f64) * (v as f64);
                    peak = peak.max(v.abs());
                }
                if let Some(v) = cr.push_byte(pair[1]) {
                    sum += v as f64;
                    sumsq += (v as f64) * (v as f64);
                    peak = peak.max(v.abs());
                    n += 1;
                    if n >= target {
                        break 'outer;
                    }
                }
            }
        } else {
            let half = read / 2;
            for i in 0..half {
                if let Some(v) = cl.push_byte(buf[i]) {
                    sum += v as f64;
                    sumsq += (v as f64) * (v as f64);
                    peak = peak.max(v.abs());
                }
                if let Some(v) = cr.push_byte(buf[half + i]) {
                    sum += v as f64;
                    sumsq += (v as f64) * (v as f64);
                    peak = peak.max(v.abs());
                    n += 1;
                    if n >= target {
                        break 'outer;
                    }
                }
            }
        }
    }
    let dt = t.elapsed().as_secs_f64();
    println!(
        "muestras/canal: {}  audio: {:.1} s  tiempo: {:.3} s  velocidad: {:.1}x tiempo real",
        n,
        n as f64 / 48000.0,
        dt,
        (n as f64 / 48000.0) / dt
    );
    println!(
        "rms: {:.6}  suma: {:.6}  pico: {:.4}",
        (sumsq / (2.0 * n as f64)).sqrt(),
        sum,
        peak
    );
}
