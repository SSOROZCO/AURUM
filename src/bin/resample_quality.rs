// Mide el conversor de rodio (UniformSourceIterator): lineal al subir,
// descarta muestras al bajar.
use rodio::Source;
use std::f64::consts::PI;
use std::num::NonZero;
use std::time::Duration;

const N: usize = 32768;
const AMP: f64 = 0.5;

struct Tone { freq: f64, rate: u32, pos: u64 }
impl Iterator for Tone {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        let t = self.pos as f64 / self.rate as f64;
        self.pos += 1;
        Some(((2.0 * PI * self.freq * t).sin() * AMP) as f32)
    }
}
impl Source for Tone {
    fn current_span_len(&self) -> Option<usize> { None }
    fn channels(&self) -> NonZero<u16> { NonZero::new(1).unwrap() }
    fn sample_rate(&self) -> NonZero<u32> { NonZero::new(self.rate).unwrap() }
    fn total_duration(&self) -> Option<Duration> { None }
}

fn fft(re: &mut [f64], im: &mut [f64]) {
    let n = re.len();
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 { j ^= bit; bit >>= 1; }
        j ^= bit;
        if i < j { re.swap(i, j); im.swap(i, j); }
    }
    let mut len = 2;
    while len <= n {
        let ang = -2.0 * PI / len as f64;
        let (wr, wi) = (ang.cos(), ang.sin());
        for i in (0..n).step_by(len) {
            let (mut cwr, mut cwi) = (1.0f64, 0.0f64);
            for k in 0..len / 2 {
                let (ur, ui) = (re[i + k], im[i + k]);
                let (vr, vi) = (re[i + k + len / 2], im[i + k + len / 2]);
                let (tr, ti) = (vr * cwr - vi * cwi, vr * cwi + vi * cwr);
                re[i + k] = ur + tr; im[i + k] = ui + ti;
                re[i + k + len / 2] = ur - tr; im[i + k + len / 2] = ui - ti;
                let nwr = cwr * wr - cwi * wi;
                cwi = cwr * wi + cwi * wr; cwr = nwr;
            }
        }
        len <<= 1;
    }
}

/// Convierte un tono (frecuencia ajustada a un bin exacto de la salida) y devuelve
/// el espectro de magnitud (Hann) y la frecuencia realmente usada.
fn convert(freq: f64, from: u32, to: u32) -> (Vec<f64>, f64, f64) {
    let bin_hz = to as f64 / N as f64;
    let freq = (freq / bin_hz).round() * bin_hz;
    let tone = Tone { freq, rate: from, pos: 0 };
    let conv = rodio::source::UniformSourceIterator::new(
        tone, NonZero::new(1u16).unwrap(), NonZero::new(to).unwrap());
    let samples: Vec<f32> = conv.skip(4096).take(N).collect();
    let mut re: Vec<f64> = samples.iter().enumerate().map(|(i, &s)| {
        s as f64 * (0.5 - 0.5 * (2.0 * PI * i as f64 / N as f64).cos())
    }).collect();
    let mut im = vec![0.0f64; N];
    fft(&mut re, &mut im);
    let mag = (0..N / 2).map(|i| (re[i] * re[i] + im[i] * im[i]).sqrt()).collect();
    (mag, freq, bin_hz)
}

fn peak(mag: &[f64], b: usize) -> f64 {
    mag[b.saturating_sub(1)..=(b + 1).min(mag.len() - 1)].iter().cloned().fold(0.0, f64::max)
}

/// Tono en banda: peor espurio en dB bajo la fundamental de salida.
fn spur(freq: f64, from: u32, to: u32) {
    let (mag, f, bin_hz) = convert(freq, from, to);
    let fb = (f / bin_hz).round() as usize;
    let fund = peak(&mag, fb);
    let (mut worst, mut wb) = (0.0f64, 0usize);
    for (i, &m) in mag.iter().enumerate().skip(3) {
        if i.abs_diff(fb) <= 4 { continue; }
        if m > worst { worst = m; wb = i; }
    }
    let refamp = AMP * N as f64 / 4.0;
    println!("{:>6.0} Hz  {:>5} -> {:>5}: ganancia {:+5.2} dB, peor espurio {:>6.1} dBc en {:>7.0} Hz",
        f, from, to, 20.0 * (fund / refamp).log10(), 20.0 * (worst / fund).log10(), wb as f64 * bin_hz);
}

/// Tono ultrasonico: nivel del alias que cae en la banda audible,
/// relativo a la amplitud del tono de ENTRADA.
fn alias(freq: f64, from: u32, to: u32) {
    let (mag, f, bin_hz) = convert(freq, from, to);
    let r = f % to as f64;
    let fa = if r > to as f64 / 2.0 { to as f64 - r } else { r };
    let fb = (fa / bin_hz).round() as usize;
    let lvl = 20.0 * (peak(&mag, fb) / (AMP * N as f64 / 4.0)).log10();
    let tag = if lvl < -90.0 { "OK" } else { "ALIASING" };
    println!("{:>6.0} Hz  {:>5} -> {:>5}: alias en {:>6.0} Hz a {:>6.1} dB del tono  [{}]",
        f, from, to, fa, lvl, tag);
}

fn main() {
    println!("-- Subir 44.1 -> 48 kHz (caso FLAC comun) --");
    for f in [1000.0, 10000.0, 15000.0, 19000.0] { spur(f, 44100, 48000); }
    println!("-- Bajar 96 -> 48 kHz, tonos en banda --");
    for f in [1000.0, 10000.0, 19000.0] { spur(f, 96000, 48000); }
    println!("-- Fuente 96 kHz con tonos ultrasonicos (aliasing al bajar a 48 kHz) --");
    for f in [30000.0, 40000.0, 45000.0] { alias(f, 96000, 48000); }
}
