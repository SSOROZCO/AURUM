#[path = "../criba.rs"]
mod criba;
use criba::Criba;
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

fn interp(xs: &Vec<f64>, table: &Vec<Vec<f64>>, norms: &Vec<f64>, pos: f64) -> f64 {
    let center = pos.round() as isize;
    let di = ((pos - center as f64) * 40.0).round() as isize;
    let row = &table[(di + 20) as usize];
    let mut acc = 0.0f64;
    for k in 0..1024isize {
        let idx = center - 512 + k;
        if idx >= 0 && (idx as usize) < xs.len() {
            acc += xs[idx as usize] * row[k as usize];
        }
    }
    acc / norms[(di + 20) as usize]
}

fn eval(
    out: &Vec<f64>,
    xs: &Vec<f64>,
    table: &Vec<Vec<f64>>,
    norms: &Vec<f64>,
    start: usize,
    n: usize,
    offset: f64,
) -> (f64, f64) {
    let (mut sxy, mut syy, mut sxx) = (0.0f64, 0.0f64, 0.0f64);
    for m in 0..n {
        let pos = (start + m) as f64 * 176400.0 / 48000.0 + offset;
        let a = out[start + m];
        let b = interp(xs, table, norms, pos);
        sxy += a * b;
        syy += b * b;
        sxx += a * a;
    }
    let gain = sxy / syy;
    ((sxx - gain * sxy).max(0.0) / n as f64, gain)
}

fn main() {
    // tabla de coeficientes: 41 fracciones x 1024 taps, una sola vez
    let fc = 24000.0 / 176400.0;
    let i0_12 = i0(12.0);
    let mut table = Vec::new();
    let mut norms = Vec::new();
    for di in -20isize..=20 {
        let delta = di as f64 / 40.0;
        let mut row = Vec::with_capacity(1024);
        let mut norm = 0.0f64;
        for k in 0..1024isize {
            let d = delta - (k - 512) as f64;
            let sinc = if d.abs() < 1e-9 {
                1.0
            } else {
                (2.0 * PI * fc * d).sin() / (2.0 * PI * fc * d)
            };
            let r = d / 512.0;
            let w = i0(12.0 * (1.0 - r * r).max(0.0).sqrt()) / i0_12;
            let coef = 2.0 * fc * sinc * w;
            row.push(coef);
            norm += coef;
        }
        table.push(row);
        norms.push(norm);
    }

    let sr = 5644800usize;
    for &freq in &[1000.0f64, 10000.0, 19000.0] {
        let n_out = 65536usize;
        let start = 8192usize;
        let n_bytes = (n_out + start + 4096) * sr / 48000 / 8;
        let mut bytes = Vec::with_capacity(n_bytes);
        let (mut i1, mut i2, mut y) = (0.0f64, 0.0f64, 1.0f64);
        let mut t = 0usize;
        for _ in 0..n_bytes {
            let mut byte = 0u8;
            for b in 0..8 {
                let x = 0.5 * (2.0 * PI * freq * t as f64 / sr as f64).sin();
                i1 += x - y;
                i2 += i1 - y;
                y = if i2 >= 0.0 { 1.0 } else { -1.0 };
                if y > 0.0 {
                    byte |= 1u8 << b;
                }
                t += 1;
            }
            bytes.push(byte);
        }
        let mut c = Criba::new(sr, false);
        let mut out = Vec::new();
        for &b in &bytes {
            if let Some(v) = c.push_byte(b) {
                out.push(v as f64);
            }
        }
        let decim = sr / 176400;
        let mut integ = vec![0i64; 5];
        let mut prev = vec![0i64; 5];
        let mut xs = Vec::new();
        let mut cnt = 0usize;
        for &b in &bytes {
            for i in 0..8 {
                let x: i64 = if (b >> i) & 1 == 1 { 1 } else { -1 };
                integ[0] += x;
                for s in 1..5 {
                    integ[s] += integ[s - 1];
                }
                cnt += 1;
                if cnt < decim {
                    continue;
                }
                cnt = 0;
                let mut v = integ[4];
                for s in 0..5 {
                    let d = v - prev[s];
                    prev[s] = v;
                    v = d;
                }
                xs.push(v as f64 / (decim as f64).powi(5));
            }
        }
        // busqueda gruesa de lag, ventana corta
        let mut best = (f64::MAX, 0.0f64);
        for lag in -140isize..=0 {
            let (resid, _) = eval(&out, &xs, &table, &norms, start, 2048, lag as f64);
            if resid < best.0 {
                best = (resid, lag as f64);
            }
        }
        // refinamiento fraccionario
        let base = best.1;
        for fi in 0..40 {
            let offset = base + fi as f64 / 40.0;
            let (resid, _) = eval(&out, &xs, &table, &norms, start, 2048, offset);
            if resid < best.0 {
                best = (resid, offset);
            }
        }
        // evaluacion completa, una sola vez
        let (resid, gain) = eval(&out, &xs, &table, &norms, start, n_out, best.1);
        let sig: f64 = out[start..start + n_out].iter().map(|v| v * v).sum::<f64>() / n_out as f64;
        println!(
            "{:>6.0} Hz  error CRIBA vs referencia f64: {:7.1} dB   offset {:.3} ganancia {:.4}",
            freq,
            10.0 * (resid / sig).log10(),
            best.1,
            gain
        );
    }
}
