// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (C) 2026 Orozco Sergio Sebastián — https://github.com/SSOROZCO/AURUM
// Parte de AURUM. Hecho en Mendoza, Argentina. Mate, los Andes y buen oído.
// CRIBA: CIC orden 5 por momentos de byte (diezma a 176.4 kHz)
//        + FIR polifasico Kaiser beta 11, 192 taps, 40 fases -> 48 kHz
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
#[inline(always)]
fn dot192(h: &[f32], c: &[f32]) -> f32 {
    let mut a = [0.0f32; 8];
    for (hh, cc) in h.chunks_exact(8).zip(c.chunks_exact(8)) {
        for l in 0..8 {
            a[l] += hh[l] * cc[l];
        }
    }
    ((a[0] + a[4]) + (a[1] + a[5])) + ((a[2] + a[6]) + (a[3] + a[7]))
}
#[derive(Clone)]
pub struct Criba {
    hist: [f32; 1024],
    hpos: usize,
    integ: [i64; 5],
    comb_prev: [i64; 5],
    byte_count: usize,
    decim_bytes: usize, // DSD64=2, DSD128=4, DSD256=8
    gain: f32,
    msb_first: bool,
    moments: [[i32; 5]; 256],
    phases: [[f32; 192]; 40],
    phase: usize,
    skip: usize,
    hi: bool, // true: salida 88.2 kHz (FIR corta en 39.7 kHz)
}
impl Criba {
    pub fn new(sr: usize, msb_first: bool) -> Self {
        Self::with_rate(sr, msb_first, false)
    }
    pub fn new_hi(sr: usize, msb_first: bool) -> Self {
        Self::with_rate(sr, msb_first, true)
    }
    fn with_rate(sr: usize, msb_first: bool, hi: bool) -> Self {
        let decim_bits = sr / 176400;
        // momentos: S_k(byte) = suma_i x_i * C(8-i+k-2, k-1), x_i = +/-1, i=0 primer bit
        let comb = |n: i32, k: i32| -> i32 {
            if k < 0 || k > n {
                return 0;
            }
            let (mut r, mut i) = (1i32, 0i32);
            while i < k {
                r = r * (n - i) / (i + 1);
                i += 1;
            }
            r
        };
        let mut moments = [[0i32; 5]; 256];
        for b in 0..256usize {
            for i in 0..8i32 {
                let x: i32 = if (b >> i) & 1 == 1 { 1 } else { -1 };
                for k in 1..=5i32 {
                    moments[b][(k - 1) as usize] += x * if k == 1 {
                        1
                    } else {
                        comb(8 - i + k - 2, k - 1)
                    };
                }
            }
        }
        let mut phases = [[0.0f32; 192]; 40];
        let fc = if hi {
            39690.0f64 / 176400.0
        } else {
            24000.0f64 / 176400.0
        };
        for p in 0..40 {
            if hi && p > 0 {
                break;
            } // modo alto usa solo la fase 0
            let frac = p as f64 / 40.0;
            let mut sum = 0.0f64;
            for k in 0..192 {
                let x = k as f64 - 96.0 - frac;
                let sinc = if x.abs() < 1e-9 {
                    1.0
                } else {
                    (2.0 * std::f64::consts::PI * fc * x).sin()
                        / (2.0 * std::f64::consts::PI * fc * x)
                };
                let r = ((k as f64 - frac) - 96.0) / 96.0;
                let w = i0(11.0 * (1.0 - r * r).max(0.0).sqrt()) / i0(11.0);
                let c = if hi {
                    // respuesta deseada: inversa exacta del CIC5 hasta fc,
                    // coeficiente por integral numerica (trapecio, 1024 pasos)
                    let r_cic = decim_bits as f64;
                    let m = 1024usize;
                    let df = fc / m as f64;
                    let mut acc = 0.0f64;
                    for i in 0..=m {
                        let f = df * i as f64;
                        let th = 2.0 * std::f64::consts::PI * f;
                        let h = if f < 1e-12 {
                            1.0
                        } else {
                            ((th / 2.0).sin() / (r_cic * (th / (2.0 * r_cic)).sin())).powi(5)
                        };
                        let wgt = if i == 0 || i == m { 0.5 } else { 1.0 };
                        acc += wgt * (1.0 / h) * (th * x).cos();
                    }
                    2.0 * acc * df * w
                } else {
                    2.0 * fc * sinc * w
                };
                phases[p][k] = c as f32;
                sum += c;
            }
            for k in 0..192 {
                phases[p][k] /= sum as f32;
            }
            if hi {
                continue;
            } // ya compensado exacto en el diseno
            // compensacion de la caida del CIC5: c' = c - (5/24) c''
            let row = phases[p];
            for k in 0..192 {
                let prev = if k == 0 { 0.0 } else { row[k - 1] };
                let next = if k == 191 { 0.0 } else { row[k + 1] };
                phases[p][k] = row[k] - (5.0 / 24.0) * (prev - 2.0 * row[k] + next);
            }
        }
        Self {
            hist: [0.0; 1024],
            hpos: 0,
            integ: [0; 5],
            comb_prev: [0; 5],
            byte_count: 0,
            decim_bytes: decim_bits / 8,
            gain: (decim_bits as i64).pow(5) as f32,
            msb_first,
            moments,
            phases,
            phase: 0,
            skip: 0,
            hi,
        }
    }
    pub fn push_byte(&mut self, b: u8) -> Option<f32> {
        let b = if self.msb_first { b.reverse_bits() } else { b };
        let s = self.moments[b as usize];
        let i = self.integ;
        self.integ = [
            i[0].wrapping_add(s[0] as i64),
            i[1].wrapping_add(i[0].wrapping_mul(8))
                .wrapping_add(s[1] as i64),
            i[2].wrapping_add(i[1].wrapping_mul(8))
                .wrapping_add(i[0].wrapping_mul(36))
                .wrapping_add(s[2] as i64),
            i[3].wrapping_add(i[2].wrapping_mul(8))
                .wrapping_add(i[1].wrapping_mul(36))
                .wrapping_add(i[0].wrapping_mul(120))
                .wrapping_add(s[3] as i64),
            i[4].wrapping_add(i[3].wrapping_mul(8))
                .wrapping_add(i[2].wrapping_mul(36))
                .wrapping_add(i[1].wrapping_mul(120))
                .wrapping_add(i[0].wrapping_mul(330))
                .wrapping_add(s[4] as i64),
        ];
        self.byte_count = self.byte_count.wrapping_add(1);
        if self.byte_count < self.decim_bytes {
            return None;
        }
        self.byte_count = 0;
        let mut y = self.integ[4];
        for st in 0..5 {
            let d = y.wrapping_sub(self.comb_prev[st]);
            self.comb_prev[st] = y;
            y = d;
        }
        let v = y as f32 / self.gain;
        self.hist[self.hpos & 511] = v;
        self.hist[(self.hpos & 511) + 512] = v;
        self.hpos = self.hpos.wrapping_add(1);
        if self.skip > 0 {
            self.skip -= 1;
            return None;
        }
        let coeff = &self.phases[if self.hi { 0 } else { self.phase }];
        let start = (self.hpos & 511) + 512 - 192;
        let acc = dot192(&self.hist[start..start + 192], coeff);
        if self.hi {
            self.skip = 1;
        } else {
            self.phase += 27;
            if self.phase >= 40 {
                self.phase -= 40;
                self.skip = 3;
            } else {
                self.skip = 2;
            }
        }
        Some(acc * (26000.0 / 32768.0))
    }
}
