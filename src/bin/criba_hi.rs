#[path = "../criba.rs"]
mod criba;
use criba::Criba;
use std::f64::consts::PI;

const N: usize = 65536;
const SETTLE: usize = 4096;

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
            let (mut cr, mut ci) = (1.0f64, 0.0f64);
            for k in 0..len / 2 {
                let (ur, ui) = (re[i + k], im[i + k]);
                let (xr, xi) = (re[i + k + len / 2], im[i + k + len / 2]);
                let (vr, vi) = (xr * cr - xi * ci, xr * ci + xi * cr);
                re[i + k] = ur + vr;
                im[i + k] = ui + vi;
                re[i + k + len / 2] = ur - vr;
                im[i + k + len / 2] = ui - vi;
                let ncr = cr * wr - ci * wi;
                ci = cr * wi + ci * wr;
                cr = ncr;
            }
        }
        len <<= 1;
    }
}

/// Modulador sigma-delta de 2º orden -> bytes DSD -> CRIBA. Devuelve N muestras a 48 kHz.
fn run(sr: usize, tones: &[(f64, f64)]) -> Vec<f64> {
    let mut c = Criba::new_hi(sr, false);
    let total = N + SETTLE;
    let mut out = Vec::with_capacity(total);
    let (mut i1, mut i2, mut y) = (0.0f64, 0.0f64, 1.0f64);
    let mut t = 0usize;
    loop {
        let mut byte = 0u8;
        for b in 0..8 {
            let time = t as f64 / sr as f64;
            let x: f64 = tones
                .iter()
                .map(|&(f, a)| a * (2.0 * PI * f * time).sin())
                .sum();
            i1 += x - y;
            i2 += i1 - y;
            y = if i2 >= 0.0 { 1.0 } else { -1.0 };
            if y > 0.0 {
                byte |= 1u8 << b;
            }
            t += 1;
        }
        if let Some(v) = c.push_byte(byte) {
            out.push(v as f64);
            if out.len() >= total {
                break;
            }
        }
    }
    out.split_off(SETTLE)
}

/// Espectro de potencia (ventana Hann), mitad positiva.
fn spectrum(x: &[f64]) -> Vec<f64> {
    let n = x.len();
    let mut re = vec![0.0; n];
    let mut im = vec![0.0; n];
    for i in 0..n {
        let w = 0.5 - 0.5 * (2.0 * PI * i as f64 / n as f64).cos();
        re[i] = x[i] * w;
    }
    fft(&mut re, &mut im);
    (0..n / 2).map(|k| re[k] * re[k] + im[k] * im[k]).collect()
}

fn bin_of(f: f64) -> usize {
    (f * N as f64 / 88200.0).round() as usize
}
fn freq_of(k: usize) -> f64 {
    k as f64 * 88200.0 / N as f64
}
fn db(x: f64) -> f64 {
    20.0 * x.max(1e-30).log10()
}

fn amp_at(p: &[f64], k: usize) -> f64 {
    let s: f64 = (k - 3..=k + 3).map(|j| p[j]).sum();
    (4.0 * s / (N as f64 * 0.375 * N as f64)).sqrt()
}

fn main() {
    let dsd: usize = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(128);
    let sr = 44100 * dsd;
    println!(
        "CRIBA HI quality: DSD{} ({} Hz) -> 88.2 kHz, FFT {} puntos\n",
        dsd, sr, N
    );

    println!("== Banda pasante (tono -6 dBFS) ==");
    let mut g1 = 1.0f64;
    for (i, &f) in [
        1000.0f64, 10000.0, 19000.0, 25000.0, 30000.0, 35000.0, 38500.0,
    ]
    .iter()
    .enumerate()
    {
        let k = bin_of(f);
        let fc = freq_of(k);
        let y = run(sr, &[(fc, 0.5)]);
        let p = spectrum(&y);
        let a = amp_at(&p, k);
        if i == 0 {
            g1 = a / 0.5;
        }
        let sig: f64 = (k - 3..=k + 3).map(|j| p[j]).sum();
        let (lo, hi) = (bin_of(20.0), bin_of(40000.0));
        let mut noise = 0.0f64;
        let mut spur = 0.0f64;
        for j in lo..=hi {
            if j + 3 >= k && j <= k + 3 {
                continue;
            }
            noise += p[j];
            if p[j] > spur {
                spur = p[j];
            }
        }
        let sinad = 10.0 * (sig / noise.max(1e-30)).log10();
        let spur_dbc = 10.0 * (spur.max(1e-30) / p[k]).log10();
        let ok = if sinad > 90.0 { "OK" } else { "REVISAR" };
        println!(
            "{:>7.0} Hz  ganancia {:+6.2} dB  SINAD {:6.1} dB  espuria mayor {:6.1} dBc  [{}]",
            fc,
            db(a / 0.5 / g1),
            sinad,
            spur_dbc,
            ok
        );
    }

    println!("\n== Rechazo de aliasing (tono ultrasonico amp 0.3 -> aparece en ~5 kHz?) ==");
    let k = bin_of(5000.0);
    let fo = freq_of(k);
    let casos: [(&str, f64); 5] = [
        ("88.2k - f", 88200.0 - fo),
        ("88.2k + f", 88200.0 + fo),
        ("176.4k - f", 176400.0 - fo),
        ("176.4k + f", 176400.0 + fo),
        ("352.8k - f", 352800.0 - fo),
    ];
    for (name, fsrc) in casos.iter() {
        let y = run(sr, &[(*fsrc, 0.3)]);
        let p = spectrum(&y);
        let rej = db(amp_at(&p, k) / (0.3 * g1));
        let ok = if rej < -90.0 { "OK" } else { "ALIASING" };
        println!(
            "{:>11} ({:>8.0} Hz)  alias en 5 kHz: {:7.1} dB  [{}]",
            name, fsrc, rej, ok
        );
    }
}
