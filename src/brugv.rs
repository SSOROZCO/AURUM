// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (C) 2026 Orozco Sergio Sebastián — https://github.com/SSOROZCO/AURUM
// Parte de AURUM. Hecho en Mendoza, Argentina. Mate, los Andes y buen oído.
// BRÚGV: resampler polifasico racional L/M (Kaiser beta 12.3, ~120 dB).
// Misma receta de tabla que la etapa FIR de CRIBA.
use std::collections::VecDeque;
use std::f64::consts::PI;
use std::sync::Arc;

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

/// Coeficientes que costaria la tabla; para decidir fallback.
pub fn table_size(fin: u32, fout: u32) -> usize {
    let g = gcd(fin, fout);
    let l = (fout / g) as usize;
    let fmin = fin.min(fout) as f64;
    let fp = if fmin >= 88200.0 {
        0.45 * fmin
    } else {
        20000.0f64.min(0.45 * fmin)
    };
    let df = (fmin - 2.0 * fp).max(100.0);
    let taps = (((120.0 - 8.0) * fin as f64 / (14.36 * df)).ceil() as usize + 7) / 8 * 8;
    l * taps
}

pub(crate) struct Core {
    pub(crate) l: usize,
    pub(crate) m: usize,
    pub(crate) taps: usize,
    phases: Arc<[f32]>,
    hist: Vec<f32>,
    cap: usize,
    hpos: usize,
    out_n: u64,
    pub(crate) queue: VecDeque<f32>,
}
impl Core {
    pub(crate) fn new(fin: u32, fout: u32) -> Self {
        let g = gcd(fin, fout);
        let (l, m) = ((fout / g) as usize, (fin / g) as usize);
        let fmin = fin.min(fout) as f64;
        let fp = if fmin >= 88200.0 {
            0.45 * fmin
        } else {
            20000.0f64.min(0.45 * fmin)
        };
        let df = (fmin - 2.0 * fp).max(100.0);
        let beta = 0.1102 * (120.0 - 8.7);
        let i0_beta = i0(beta);
        let taps = (((120.0 - 8.0) * fin as f64 / (14.36 * df)).ceil() as usize + 7) / 8 * 8;
        let fc = (fmin / 2.0) / fin as f64;
        let half = taps as f64 / 2.0;
        let mut phases = Vec::with_capacity(l * taps);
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
                let w = i0(beta * (1.0 - r * r).max(0.0).sqrt()) / i0_beta;
                let c = 2.0 * fc * sinc * w;
                row[k] = c as f32;
                sum += c;
            }
            for v in row.iter_mut() {
                *v /= sum as f32;
            }
            phases.extend_from_slice(&row);
        }
        let cap = (taps * 2).next_power_of_two();
        Self {
            l,
            m,
            taps,
            phases: phases.into(),
            hist: vec![0.0; cap * 2],
            cap,
            hpos: 0,
            out_n: 0,
            queue: VecDeque::new(),
        }
    }
    pub(crate) fn share_from(first: &Core) -> Core {
        Core {
            l: first.l,
            m: first.m,
            taps: first.taps,
            phases: Arc::clone(&first.phases),
            hist: vec![0.0; first.cap * 2],
            cap: first.cap,
            hpos: 0,
            out_n: 0,
            queue: VecDeque::new(),
        }
    }
    pub(crate) fn reset(&mut self) {
        for v in self.hist.iter_mut() {
            *v = 0.0;
        }
        self.hpos = 0;
        self.out_n = 0;
        self.queue.clear();
    }
    pub(crate) fn push(&mut self, s: f32) {
        self.hist[self.hpos % self.cap] = s;
        self.hist[self.hpos % self.cap + self.cap] = s;
        self.hpos += 1;
        loop {
            let num = self.out_n * self.m as u64;
            let idx = (num / self.l as u64) as usize;
            if self.hpos <= idx + self.taps / 2 {
                break;
            }
            let phase = (num % self.l as u64) as usize;
            let start = (idx + self.cap - self.taps / 2) % self.cap;
            let row = &self.phases[phase * self.taps..(phase + 1) * self.taps];
            let hist = &self.hist[start..start + self.taps];
            let mut acc = [0.0f32; 8];
            for (h, c) in hist.chunks_exact(8).zip(row.chunks_exact(8)) {
                for i in 0..8 {
                    acc[i] += h[i] * c[i];
                }
            }
            let acc =
                ((acc[0] + acc[4]) + (acc[1] + acc[5])) + ((acc[2] + acc[6]) + (acc[3] + acc[7]));
            self.queue.push_back(acc);
            self.out_n += 1;
        }
    }
}
