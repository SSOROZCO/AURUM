// Prototipo: resampler polifasico racional L/M generico (mono, offline/streaming)
// Misma receta que CRIBA: sinc * Kaiser, normalizado por fase.
use std::collections::VecDeque;
use std::f64::consts::PI;

fn i0(x: f64) -> f64 {
    let (mut sum, mut term, mut k) = (1.0f64, 1.0f64, 1.0f64);
    loop {
        term *= (x * x / 4.0) / (k * k);
        sum += term;
        if term < 1e-15 * sum {
            break;
        }
        k += 1.0;
    }
    sum
}
fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let t = b;
        b = a % b;
        a = t;
    }
    a
}

pub struct Resampler {
    l: usize,
    m: usize,
    taps: usize,
    phases: Vec<Vec<f32>>,
    hist: Vec<f32>,
    cap: usize,
    hpos: usize, // hpos = muestras de entrada recibidas
    out_n: u64,
    queue: VecDeque<f32>,
}
impl Resampler {
    pub fn new(fin: u32, fout: u32) -> Self {
        let g = gcd(fin, fout);
        let (l, m) = ((fout / g) as usize, (fin / g) as usize);
        let fmin = fin.min(fout) as f64;
        let fp = 20000.0f64.min(0.45 * fmin);
        let df = fmin - 2.0 * fp;
        let a_db = 120.0f64;
        let beta = 0.1102 * (a_db - 8.7);
        let mut taps = ((a_db - 8.0) * fin as f64 / (14.36 * df)).ceil() as usize;
        taps = (taps + 7) / 8 * 8;
        let fc = (fmin / 2.0) / fin as f64; // ciclos por muestra de entrada
        let half = taps as f64 / 2.0;
        let mut phases = Vec::with_capacity(l);
        for p in 0..l {
            let frac = p as f64 / l as f64;
            let mut row = vec![0.0f32; taps];
            let mut sum = 0.0f64;
            for k in 0..taps {
                let x = k as f64 - half - frac;
                let sinc = if x.abs() < 1e-9 {
                    1.0
                } else {
                    (2.0 * PI * fc * x).sin() / (2.0 * PI * fc * x)
                };
                let r = (k as f64 - frac - half) / half;
                let w = i0(beta * (1.0 - r * r).max(0.0).sqrt()) / i0(beta);
                let c = 2.0 * fc * sinc * w;
                row[k] = c as f32;
                sum += c;
            }
            for v in row.iter_mut() {
                *v /= sum as f32;
            }
            phases.push(row);
        }
        let cap = (taps * 2).next_power_of_two();
        println!(
            "  {} -> {} Hz: L={} M={} taps/fase={} coeficientes={}",
            fin,
            fout,
            l,
            m,
            taps,
            l * taps
        );
        Self {
            l,
            m,
            taps,
            phases,
            hist: vec![0.0; cap * 2],
            cap,
            hpos: 0,
            out_n: 0,
            queue: VecDeque::new(),
        }
    }
    pub fn push(&mut self, s: f32) {
        self.hist[self.hpos % self.cap] = s;
        self.hist[self.hpos % self.cap + self.cap] = s;
        self.hpos += 1;
        loop {
            let num = self.out_n * self.m as u64;
            let idx = (num / self.l as u64) as usize;
            let phase = (num % self.l as u64) as usize;
            // necesitamos entrada hasta idx + taps/2
            if self.hpos <= idx + self.taps / 2 {
                break;
            }
            let start = (idx + self.cap - self.taps / 2) % self.cap;
            let coeff = &self.phases[phase];
            let mut acc = 0.0f32;
            for k in 0..self.taps {
                acc += self.hist[start + k] * coeff[k];
            }
            self.queue.push_back(acc.clamp(-1.0, 1.0));
            self.out_n += 1;
        }
    }
    pub fn next_out(&mut self) -> Option<f32> {
        self.queue.pop_front()
    }
}

// ---- banco de medicion (mismo criterio que resample_quality) ----
const N: usize = 32768;
fn fft(re: &mut [f64], im: &mut [f64]) {
    let n = re.len();
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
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
                re[i + k] = ur + tr;
                im[i + k] = ui + ti;
                re[i + k + len / 2] = ur - tr;
                im[i + k + len / 2] = ui - ti;
                let nwr = cwr * wr - cwi * wi;
                cwi = cwr * wi + cwi * wr;
                cwr = nwr;
            }
        }
        len <<= 1;
    }
}
fn convert(freq: f64, fin: u32, fout: u32) -> (Vec<f64>, f64, f64) {
    let bin_hz = fout as f64 / N as f64;
    let freq = (freq / bin_hz).round() * bin_hz;
    let mut rs = Resampler::new(fin, fout);
    let need_in = (N + 8192) * fin as usize / fout as usize + 4096;
    let mut out: Vec<f32> = Vec::new();
    for i in 0..need_in {
        let t = i as f64 / fin as f64;
        rs.push(((2.0 * PI * freq * t).sin() * 0.5) as f32);
        while let Some(s) = rs.next_out() {
            out.push(s);
        }
    }
    let samples = &out[4096..4096 + N];
    let mut re: Vec<f64> = samples
        .iter()
        .enumerate()
        .map(|(i, &s)| s as f64 * (0.5 - 0.5 * (2.0 * PI * i as f64 / N as f64).cos()))
        .collect();
    let mut im = vec![0.0f64; N];
    fft(&mut re, &mut im);
    (
        (0..N / 2)
            .map(|i| (re[i] * re[i] + im[i] * im[i]).sqrt())
            .collect(),
        freq,
        bin_hz,
    )
}
fn peak(mag: &[f64], b: usize) -> f64 {
    mag[b.saturating_sub(1)..=(b + 1).min(mag.len() - 1)]
        .iter()
        .cloned()
        .fold(0.0, f64::max)
}
fn spur(freq: f64, fin: u32, fout: u32) {
    let (mag, f, bin_hz) = convert(freq, fin, fout);
    let fb = (f / bin_hz).round() as usize;
    let fund = peak(&mag, fb);
    let (mut worst, mut wb) = (0.0f64, 0usize);
    for (i, &mm) in mag.iter().enumerate().skip(3) {
        if i.abs_diff(fb) <= 4 {
            continue;
        }
        if mm > worst {
            worst = mm;
            wb = i;
        }
    }
    println!(
        "{:>6.0} Hz  {:>6} -> {:>5}: ganancia {:+6.3} dB, peor espurio {:>7.1} dBc en {:>7.0} Hz",
        f,
        fin,
        fout,
        20.0 * (fund / (0.5 * N as f64 / 4.0)).log10(),
        20.0 * (worst / fund).log10(),
        wb as f64 * bin_hz
    );
}
fn alias(freq: f64, fin: u32, fout: u32) {
    let (mag, f, bin_hz) = convert(freq, fin, fout);
    let r = f % fout as f64;
    let fa = if r > fout as f64 / 2.0 {
        fout as f64 - r
    } else {
        r
    };
    let lvl = 20.0 * (peak(&mag, (fa / bin_hz).round() as usize) / (0.5 * N as f64 / 4.0)).log10();
    println!(
        "{:>6.0} Hz  {:>6} -> {:>5}: alias en {:>6.0} Hz a {:>7.1} dB del tono",
        f, fin, fout, fa, lvl
    );
}
fn main() {
    println!("-- Prototipo polifasico 44.1 -> 48 kHz --");
    for f in [1000.0, 10000.0, 15000.0, 19000.0, 20000.0] {
        spur(f, 44100, 48000);
    }
    println!("-- Prototipo 96 -> 48 kHz --");
    for f in [1000.0, 19000.0] {
        spur(f, 96000, 48000);
    }
    for f in [30000.0, 40000.0, 45000.0] {
        alias(f, 96000, 48000);
    }
    println!("-- Prototipo 176.4 -> 48 kHz (la etapa de CRIBA, sin CIC) --");
    for f in [1000.0, 19000.0] {
        spur(f, 176400, 48000);
    }
}
