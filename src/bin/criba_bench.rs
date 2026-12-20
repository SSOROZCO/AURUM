#[path = "../dsd.rs"]
mod dsd;
use std::io::{Read, Seek, SeekFrom};
use std::time::Instant;

// CRIBA v1: popcount + 3 cajas en cascada -> 176.4 kHz, FIR polifasico 40 fases -> 48 kHz
struct Criba {
    // historial intermedio 176.4k, anillo de 128
    hist: [f32; 128],
    hpos: usize,
    // cajas en cascada a tasa de byte
    s_prev: i32, y1_prev: i32, y2_prev: i32,
    byte_count: usize,
    decim: usize, // bytes por muestra intermedia: DSD64=2, DSD128=4, DSD256=8
    acc: i32, acc_n: usize,
    phases: Vec<Vec<f32>>, // [40][64]
    phase: usize, // 0..40
    skip: usize,  // muestras intermedias a saltar segun 147/40
}
impl Criba {
    fn new(sr: usize) -> Self {
        let decim = sr / 176400 / 8;
        // FIR polifasico: corte 22 kHz a 176.4 kHz, Hamming, 64 taps por fase
        let mut phases = vec![vec![0.0f32; 64]; 40];
        let fc = 22000.0f64 / 176400.0;
        for p in 0..40 {
            let frac = p as f64 / 40.0;
            let mut sum = 0.0f64; let mut sumsq = 0.0f64;
            for k in 0..64 {
                let x = k as f64 - 32.0 + frac;
                let sinc = if x.abs() < 1e-9 { 1.0 } else { (2.0*std::f64::consts::PI*fc*x).sin() / (2.0*std::f64::consts::PI*fc*x) };
                let w = 0.54 - 0.46 * (2.0*std::f64::consts::PI*(k as f64+frac)/64.0).cos();
                let c = 2.0*fc*sinc*w;
                phases[p][k] = c as f32; sum += c;
            }
            for k in 0..64 { phases[p][k] /= sum as f32; }
        }
        Self { hist:[0.0;128], hpos:0, s_prev:0, y1_prev:0, y2_prev:0, byte_count:0,
               decim, acc:0, acc_n:0, phases, phase:0, skip:0 }
    }
    // alimenta un byte DSD, devuelve muestra 48k si toca
    fn push_byte(&mut self, b: u8) -> Option<f32> {
        let s = 2 * b.count_ones() as i32 - 8;
        self.acc += s; self.acc_n += 1;
        if self.acc_n < self.decim { return None; }
        // muestra a tasa de byte*decim = 176.4k * decim... normalizamos abajo
        let s = self.acc; self.acc = 0; self.acc_n = 0;
        let y1 = s + self.s_prev; self.s_prev = s;
        let y2 = y1 + self.y1_prev; self.y1_prev = y1;
        let y3 = y2 + self.y2_prev; self.y2_prev = y2;
        let norm = (8 * self.decim * 8) as f32;
        self.hist[self.hpos & 127] = y3 as f32 / norm;
        self.hpos += 1;
        self.byte_count += 1;
        if self.skip > 0 { self.skip -= 1; return None; }
        // salida 48k: avanzar 147/40 muestras intermedias
        let coeff = &self.phases[self.phase];
        let mut acc = 0.0f32;
        for k in 0..64 {
            let idx = (self.hpos + 128 - 64 + k) & 127;
            acc += self.hist[idx] * coeff[k];
        }
        self.phase += 27; // 147 = 3*40 + 27
        if self.phase >= 40 { self.phase -= 40; self.skip = 3; } else { self.skip = 2; }
        Some(acc * (26000.0/32768.0))
    }
}
fn main() {
    let path = std::env::args().nth(1).expect("uso: criba_bench <archivo> [segundos]");
    let secs: f64 = std::env::args().nth(2).and_then(|s| s.parse().ok()).unwrap_or(60.0);
    let info = dsd::parse_dsd_header(std::path::Path::new(&path)).expect("header");
    println!("sr={} dff={} block={}", info.sample_rate, info.is_dff, info.block_size);
    let mut f = std::fs::File::open(&path).unwrap();
    f.seek(SeekFrom::Start(info.data_offset)).unwrap();
    let mut cl = Criba::new(info.sample_rate);
    let mut cr = Criba::new(info.sample_rate);
    let target = (secs * 48000.0) as usize;
    let mut n = 0usize; let mut sum = 0.0f64; let mut sumsq = 0.0f64; let mut peak = 0.0f32;
    let t = Instant::now();
    let mut buf = vec![0u8; if info.is_dff { 65536 } else { info.block_size * 2 }];
    'outer: loop {
        let read = f.read(&mut buf).unwrap();
        if read == 0 { break; }
        if info.is_dff {
            for pair in buf[..read].chunks_exact(2) {
                if let Some(v) = cl.push_byte(pair[0]) { sum += v as f64; sumsq += (v as f64)*(v as f64); peak = peak.max(v.abs()); }
                if let Some(v) = cr.push_byte(pair[1]) { sum += v as f64; sumsq += (v as f64)*(v as f64); peak = peak.max(v.abs()); n += 1; if n >= target { break 'outer; } }
            }
        } else {
            let half = read / 2;
            for i in 0..half {
                if let Some(v) = cl.push_byte(buf[i]) { sum += v as f64; sumsq += (v as f64)*(v as f64); peak = peak.max(v.abs()); }
                if let Some(v) = cr.push_byte(buf[half + i]) { sum += v as f64; sumsq += (v as f64)*(v as f64); peak = peak.max(v.abs()); n += 1; if n >= target { break 'outer; } }
            }
        }
    }
    let dt = t.elapsed().as_secs_f64();
    println!("muestras/canal: {}  audio: {:.1} s  tiempo: {:.3} s  velocidad: {:.1}x tiempo real", n, n as f64/48000.0, dt, (n as f64/48000.0)/dt);
    println!("rms: {:.6}  suma: {:.6}  pico: {:.4}", (sumsq/(2.0*n as f64)).sqrt(), sum, peak);
}
