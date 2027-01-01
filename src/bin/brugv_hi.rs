// Mide BRÚGV en la ruta del DSD: espurios a las tasas altas.
#[path = "../brugv.rs"]
mod brugv;
use std::f64::consts::PI;

const N: usize = 32768;
const AMP: f64 = 0.5;

struct Tone {
    freq: f64,
    rate: u32,
    pos: u64,
}
impl Iterator for Tone {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        let t = self.pos as f64 / self.rate as f64;
        self.pos += 1;
        Some(((2.0 * PI * self.freq * t).sin() * AMP) as f32)
    }
}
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

/// Convierte un tono (frecuencia ajustada a un bin exacto de la salida) y devuelve
/// el espectro de magnitud (Hann) y la frecuencia realmente usada.
fn convert(freq: f64, from: u32, to: u32) -> (Vec<f64>, f64, f64) {
    let bin_hz = to as f64 / N as f64;
    let freq = (freq / bin_hz).round() * bin_hz;
    let tone = Tone {
        freq,
        rate: from,
        pos: 0,
    };
    let mut core = brugv::Core::new(from, to);
    let mut samples: Vec<f32> = Vec::with_capacity(N + 4096);
    for v in tone {
        core.push(v);
        samples.extend(core.queue.drain(..));
        if samples.len() >= N + 4096 {
            break;
        }
    }
    let samples = &samples[4096..4096 + N];
    let mut re: Vec<f64> = samples
        .iter()
        .enumerate()
        .map(|(i, &s)| s as f64 * (0.5 - 0.5 * (2.0 * PI * i as f64 / N as f64).cos()))
        .collect();
    let mut im = vec![0.0f64; N];
    fft(&mut re, &mut im);
    let mag = (0..N / 2)
        .map(|i| (re[i] * re[i] + im[i] * im[i]).sqrt())
        .collect();
    (mag, freq, bin_hz)
}

fn peak(mag: &[f64], b: usize) -> f64 {
    mag[b.saturating_sub(1)..=(b + 1).min(mag.len() - 1)]
        .iter()
        .cloned()
        .fold(0.0, f64::max)
}

/// Tono en banda: peor espurio en dB bajo la fundamental de salida.
fn spur(freq: f64, from: u32, to: u32) {
    let (mag, f, bin_hz) = convert(freq, from, to);
    let fb = (f / bin_hz).round() as usize;
    let fund = peak(&mag, fb);
    let (mut worst, mut wb) = (0.0f64, 0usize);
    for (i, &m) in mag.iter().enumerate().skip(3) {
        if i.abs_diff(fb) <= 4 {
            continue;
        }
        if m > worst {
            worst = m;
            wb = i;
        }
    }
    let refamp = AMP * N as f64 / 4.0;
    println!(
        "{:>6.0} Hz  {:>5} -> {:>5}: ganancia {:+5.2} dB, peor espurio {:>6.1} dBc en {:>7.0} Hz",
        f,
        from,
        to,
        20.0 * (fund / refamp).log10(),
        20.0 * (worst / fund).log10(),
        wb as f64 * bin_hz
    );
}

fn main() {
    println!("-- BRUGV ruta DSD 88.2 -> 192 --");
    for f in [1000.0, 19000.0, 25000.0, 30000.0, 35000.0, 38500.0] {
        spur(f, 88200, 192000);
    }
    println!("-- BRUGV ruta DSD 88.2 -> 384 --");
    for f in [19000.0, 30000.0, 38500.0] {
        spur(f, 88200, 384000);
    }
}
