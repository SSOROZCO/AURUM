// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (C) 2026 Orozco Sergio Sebastián — https://github.com/SSOROZCO/AURUM
// Parte de AURUM. Hecho en Mendoza, Argentina. Mate, los Andes y buen oído.
// src/resample.rs
//! BRÚGV por bloques. El filtro y sus coeficientes son el `Core`
//! de `brugv.rs`; acá solo cambia cómo entra y sale el audio.
//!
//! - Tasas iguales: el bloque sale tal cual entró, del mismo tipo.
//! - Si no, sale `F32`. La salida no está corrida: el cuadro de salida `n`
//!   corresponde al instante `n * M / L` de la entrada.
//! - La latencia es de espera: hace falta media ventana de entrada de más
//!   antes de que salga cada cuadro.
//! - Nada se asigna después de `new`.
#![allow(dead_code)]

use crate::brugv::{Core, table_size};
use crate::packer::SourceBlock;

/// El mismo tope con el que la app descarta BRÚGV.
pub const MAX_COEFFICIENTS: usize = 262_144;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResampleError {
    ZeroRate,
    ZeroChannels,
    /// El máximo de cuadros por bloque es cero.
    ZeroBlock,
    /// La razón pide una tabla demasiado grande.
    TooLarge {
        coefficients: usize,
    },
    PartialFrame,
    BlockTooBig {
        frames: usize,
        max: usize,
    },
    /// Ya se vació la cola: falta `reset`.
    Finished,
}

pub struct Resampler {
    input_rate: u32,
    output_rate: u32,
    channels: usize,
    max_input: usize,
    /// Uno por canal. Vacío es bypass.
    cores: Vec<Core>,
    out: Vec<f32>,
    consumed: u64,
    produced: u64,
    finished: bool,
}

impl Resampler {
    pub fn new(
        input_rate: u32,
        output_rate: u32,
        channels: usize,
        max_input_frames: usize,
    ) -> Result<Self, ResampleError> {
        if input_rate == 0 || output_rate == 0 {
            return Err(ResampleError::ZeroRate);
        }
        if channels == 0 {
            return Err(ResampleError::ZeroChannels);
        }
        if max_input_frames == 0 {
            return Err(ResampleError::ZeroBlock);
        }
        let mut this = Self {
            input_rate,
            output_rate,
            channels,
            max_input: max_input_frames,
            cores: Vec::new(),
            out: Vec::new(),
            consumed: 0,
            produced: 0,
            finished: false,
        };
        if input_rate == output_rate {
            return Ok(this);
        }
        let coefficients = table_size(input_rate, output_rate);
        if coefficients > MAX_COEFFICIENTS {
            return Err(ResampleError::TooLarge { coefficients });
        }
        let first = Core::new(input_rate, output_rate);
        this.cores = (1..channels).map(|_| Core::share_from(&first)).collect();
        this.cores.push(first);
        let (l, m) = (this.cores[0].l, this.cores[0].m);
        for core in &mut this.cores {
            core.queue.reserve(l / m + 2);
        }
        // La cola empuja `taps` cuadros: el búfer tiene que alcanzar también.
        let frames = max_input_frames.max(this.cores[0].taps);
        this.out = Vec::with_capacity(((frames * l).div_ceil(m) + 2) * channels);
        Ok(this)
    }

    pub fn input_rate(&self) -> u32 {
        self.input_rate
    }

    pub fn output_rate(&self) -> u32 {
        self.output_rate
    }

    pub fn is_bypass(&self) -> bool {
        self.cores.is_empty()
    }

    /// (L, M) reducidos: salen L cuadros por cada M que entran.
    pub fn ratio(&self) -> (usize, usize) {
        self.cores.first().map_or((1, 1), |c| (c.l, c.m))
    }

    pub fn latency_input_frames(&self) -> usize {
        self.cores.first().map_or(0, |c| c.taps / 2)
    }

    pub fn latency_output_frames(&self) -> usize {
        let (l, m) = self.ratio();
        (self.latency_input_frames() * l).div_ceil(m)
    }

    /// Cuadros de salida que corresponden a `input` cuadros de entrada.
    fn outputs_for(&self, input: u64) -> u64 {
        let (l, m) = self.ratio();
        (u128::from(input) * l as u128).div_ceil(m as u128) as u64
    }

    /// Cuántos cuadros va a entregar `flush` ahora.
    pub fn tail_frames(&self) -> u64 {
        if self.is_bypass() || self.finished || self.consumed == 0 {
            return 0;
        }
        self.outputs_for(self.consumed + self.latency_input_frames() as u64) - self.produced
    }

    /// Mete un cuadro y junta lo que salga, todos los canales a la par.
    fn push_frame(&mut self, sample: impl Fn(usize) -> f32) {
        for (c, core) in self.cores.iter_mut().enumerate() {
            core.push(sample(c));
        }
        let ready = self.cores[0].queue.len();
        for _ in 0..ready {
            for core in &mut self.cores {
                // Todos recibieron lo mismo: tienen la misma cantidad.
                self.out.extend(core.queue.pop_front());
            }
        }
        self.produced += ready as u64;
    }

    fn feed<T: Copy>(&mut self, samples: &[T], to_f32: impl Fn(T) -> f32) {
        for frame in samples.chunks_exact(self.channels) {
            self.push_frame(|c| to_f32(frame[c]));
        }
    }

    /// Un bloque intercalado. El resultado puede venir vacío mientras el
    /// filtro junta su primera media ventana: un bloque vacío no se escribe.
    pub fn process<'a>(
        &'a mut self,
        block: SourceBlock<'a>,
    ) -> Result<SourceBlock<'a>, ResampleError> {
        if self.finished {
            return Err(ResampleError::Finished);
        }
        if block.len() % self.channels != 0 {
            return Err(ResampleError::PartialFrame);
        }
        let frames = block.len() / self.channels;
        if self.is_bypass() {
            self.consumed += frames as u64;
            self.produced += frames as u64;
            return Ok(block);
        }
        if frames > self.max_input {
            return Err(ResampleError::BlockTooBig {
                frames,
                max: self.max_input,
            });
        }
        self.out.clear();
        match block {
            SourceBlock::S16(s) => self.feed(s, |v| f32::from(v) / 32_768.0),
            SourceBlock::S24In32(s) => self.feed(s, |v| v as f32 / 8_388_608.0),
            SourceBlock::S32(s) => self.feed(s, |v| v as f32 / 2_147_483_648.0),
            SourceBlock::F32(s) => self.feed(s, |v| v),
        }
        self.consumed += frames as u64;
        Ok(SourceBlock::F32(&self.out))
    }

    /// Fin del tema: entrega la cola del filtro. `None` si no hay nada.
    pub fn flush(&mut self) -> Option<SourceBlock<'_>> {
        let tail = self.tail_frames();
        self.finished = true;
        if tail == 0 {
            return None;
        }
        self.out.clear();
        for _ in 0..self.cores[0].taps {
            self.push_frame(|_| 0.0);
        }
        Some(SourceBlock::F32(&self.out))
    }

    /// Para un salto o un tema nuevo de las mismas tasas. No recalcula nada.
    pub fn reset(&mut self) {
        for core in &mut self.cores {
            core.reset();
        }
        self.out.clear();
        self.consumed = 0;
        self.produced = 0;
        self.finished = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::PI;

    const RATIOS: [(u32, u32); 4] = [
        (44_100, 48_000),
        (96_000, 48_000),
        (192_000, 96_000),
        (48_000, 44_100),
    ];

    fn floats(block: SourceBlock<'_>) -> Vec<f32> {
        match block {
            SourceBlock::F32(s) => s.to_vec(),
            other => panic!("{other:?}"),
        }
    }

    fn bits(samples: &[f32]) -> Vec<u32> {
        samples.iter().map(|v| v.to_bits()).collect()
    }

    /// Estéreo determinista, distinto en cada canal.
    fn noise(frames: usize) -> Vec<f32> {
        (0..frames * 2)
            .map(|i| ((i * 7_919 + 13) % 20_011) as f32 / 20_011.0 - 0.5)
            .collect()
    }

    /// Entrada en bloques de los tamaños dados, en ronda, y la cola.
    fn run(r: &mut Resampler, input: &[f32], sizes: &[usize]) -> Vec<f32> {
        let mut out = Vec::new();
        let mut at = 0;
        for &size in sizes.iter().cycle() {
            if at >= input.len() {
                break;
            }
            let end = (at + size * 2).min(input.len());
            out.extend(floats(
                r.process(SourceBlock::F32(&input[at..end])).unwrap(),
            ));
            at = end;
        }
        if let Some(tail) = r.flush() {
            out.extend(floats(tail));
        }
        out
    }

    fn whole(fin: u32, fout: u32, input: &[f32]) -> Vec<f32> {
        let mut r = Resampler::new(fin, fout, 2, input.len() / 2).unwrap();
        run(&mut r, input, &[input.len() / 2])
    }

    #[test]
    fn equal_rates_hand_back_the_very_same_block() {
        let mut r = Resampler::new(48_000, 48_000, 2, 1).unwrap();
        assert!(r.is_bypass());
        let s16 = [i16::MIN, i16::MAX, 1, -1];
        let s32 = [i32::MIN, i32::MAX, 1, -1];
        match r.process(SourceBlock::S16(&s16)).unwrap() {
            SourceBlock::S16(got) => assert!(std::ptr::eq(got, &s16[..])),
            other => panic!("{other:?}"),
        }
        match r.process(SourceBlock::S32(&s32)).unwrap() {
            SourceBlock::S32(got) => assert!(std::ptr::eq(got, &s32[..])),
            other => panic!("{other:?}"),
        }
        assert_eq!((r.tail_frames(), r.latency_input_frames()), (0, 0));
        assert!(r.flush().is_none());
    }

    #[test]
    fn uneven_blocks_give_the_same_bits_as_one() {
        let input = noise(3_000);
        for (fin, fout) in RATIOS {
            let mut r = Resampler::new(fin, fout, 2, 1_000).unwrap();
            let split = run(&mut r, &input, &[1, 7, 1_000, 3, 64, 0, 511]);
            assert_eq!(
                bits(&split),
                bits(&whole(fin, fout, &input)),
                "{fin}->{fout}"
            );
        }
    }

    /// Huella FNV-1a de los bits de cada muestra.
    fn fingerprint(samples: &[f32]) -> u64 {
        samples.iter().fold(0xcbf2_9ce4_8422_2325, |h, v| {
            (h ^ u64::from(v.to_bits())).wrapping_mul(0x100_0000_01b3)
        })
    }

    /// Valores tomados del conversor anterior antes de borrarlo, con la misma
    /// entrada: (entrada, salida, muestras, huella).
    #[test]
    fn matches_the_reference_values_bit_for_bit() {
        let input = noise(2_000);
        for (fin, fout, len, want) in [
            (44_100, 48_000, 4442, 0x4165_0239_e0f4_e844),
            (96_000, 48_000, 2048, 0x5be5_f544_18b0_261b),
            (192_000, 96_000, 2080, 0x3b85_101b_4565_f362),
            (48_000, 44_100, 3756, 0x448a_ec6d_e4a3_b749),
        ] {
            let out = whole(fin, fout, &input);
            assert_eq!((out.len(), fingerprint(&out)), (len, want), "{fin}->{fout}");
        }
    }

    #[test]
    fn the_tail_is_declared_and_delivered() {
        let input = noise(1_000);
        for (fin, fout) in RATIOS {
            let mut r = Resampler::new(fin, fout, 2, 1_000).unwrap();
            let body = floats(r.process(SourceBlock::F32(&input)).unwrap()).len() as u64 / 2;
            let declared = r.tail_frames();
            let tail = floats(r.flush().unwrap()).len() as u64 / 2;
            assert_eq!(declared, tail);
            let (l, m) = r.ratio();
            let span = 1_000 + r.latency_input_frames();
            assert_eq!(body + tail, (span * l).div_ceil(m) as u64);
            assert!(r.flush().is_none());
        }
    }

    #[test]
    fn reset_leaves_no_trace_of_the_previous_track() {
        let (a, b) = (noise(500), vec![0.25; 600]);
        let mut r = Resampler::new(44_100, 48_000, 2, 500).unwrap();
        run(&mut r, &a, &[500]);
        assert_eq!(
            r.process(SourceBlock::F32(&b)).unwrap_err(),
            ResampleError::Finished
        );
        r.reset();
        assert_eq!(
            bits(&run(&mut r, &b, &[100])),
            bits(&whole(44_100, 48_000, &b))
        );
        // Un salto a mitad de tema, sin haber vaciado la cola.
        r.reset();
        r.process(SourceBlock::F32(&a)).unwrap();
        r.reset();
        assert_eq!(
            bits(&run(&mut r, &b, &[100])),
            bits(&whole(44_100, 48_000, &b))
        );
    }

    /// Un tono de 0,5 en los dos canales, ya sin el arranque del filtro.
    /// Devuelve (salida, índice del primer cuadro).
    fn tone(fin: u32, fout: u32, hz: f64) -> (Vec<f64>, usize) {
        let input: Vec<f32> = (0..8_000)
            .flat_map(|n| {
                let v = (0.5 * (2.0 * PI * hz * f64::from(n) / f64::from(fin)).sin()) as f32;
                [v, v]
            })
            .collect();
        let mut r = Resampler::new(fin, fout, 2, 8_000).unwrap();
        let out = floats(r.process(SourceBlock::F32(&input)).unwrap());
        let skip = 2 * r.latency_output_frames() + 1;
        let left = out.chunks(2).skip(skip).map(|f| f64::from(f[0])).collect();
        (left, skip)
    }

    fn rms(samples: impl Iterator<Item = f64> + Clone) -> f64 {
        let n = samples.clone().count() as f64;
        (samples.map(|v| v * v).sum::<f64>() / n).sqrt()
    }

    #[test]
    fn a_tone_keeps_its_level_and_stays_clean() {
        for (fin, fout) in RATIOS {
            for hz in [997.0, 15_000.0] {
                let (out, first) = tone(fin, fout, hz);
                let ideal: Vec<f64> = (first..first + out.len())
                    .map(|n| 0.5 * (2.0 * PI * hz * n as f64 / f64::from(fout)).sin())
                    .collect();
                let level = rms(ideal.iter().copied());
                let gain = 20.0 * (rms(out.iter().copied()) / level).log10();
                let error = rms(out.iter().zip(&ideal).map(|(a, b)| a - b));
                let residual = 20.0 * (error / level).log10();
                assert!(gain.abs() < 0.001, "{fin}->{fout} {hz}: {gain} dB");
                // Ganancia, fase y espurios juntos.
                assert!(residual < -105.0, "{fin}->{fout} {hz}: {residual} dB");
            }
        }
    }

    #[test]
    fn a_tone_above_the_transition_band_is_removed() {
        // Por debajo de `tasa de salida - 20 kHz` (o 0,55) el rechazo es menor.
        for (fin, fout, hz) in [(96_000, 48_000, 30_000.0), (192_000, 96_000, 60_000.0)] {
            let (out, _) = tone(fin, fout, hz);
            let level = 20.0 * (rms(out.iter().copied()) / (0.5 / 2f64.sqrt())).log10();
            assert!(level < -100.0, "{fin}->{fout} {hz}: {level} dB");
        }
    }

    #[test]
    fn integer_blocks_are_scaled_to_full_scale_one() {
        let s16: Vec<i16> = (0..800).map(|i| (i * 81 - 32_000) as i16).collect();
        let s24: Vec<i32> = s16.iter().map(|&v| i32::from(v) << 8).collect();
        let s32: Vec<i32> = s16.iter().map(|&v| i32::from(v) << 16).collect();
        let f: Vec<f32> = s16.iter().map(|&v| f32::from(v) / 32_768.0).collect();
        let go = |block: SourceBlock<'_>| {
            let mut r = Resampler::new(96_000, 48_000, 2, 400).unwrap();
            bits(&floats(r.process(block).unwrap()))
        };
        let want = go(SourceBlock::F32(&f));
        assert_eq!(go(SourceBlock::S16(&s16)), want);
        assert_eq!(go(SourceBlock::S24In32(&s24)), want);
        assert_eq!(go(SourceBlock::S32(&s32)), want);
    }

    #[test]
    fn impossible_requests_are_declared() {
        let error = |a, b, c, d| Resampler::new(a, b, c, d).err().unwrap();
        assert_eq!(error(0, 48_000, 2, 1), ResampleError::ZeroRate);
        assert_eq!(error(44_100, 0, 2, 1), ResampleError::ZeroRate);
        assert_eq!(error(44_100, 48_000, 0, 1), ResampleError::ZeroChannels);
        assert_eq!(error(44_100, 48_000, 2, 0), ResampleError::ZeroBlock);
        assert!(matches!(
            error(44_101, 48_000, 2, 1),
            ResampleError::TooLarge { .. }
        ));
        let mut r = Resampler::new(44_100, 48_000, 2, 4).unwrap();
        assert_eq!(r.ratio(), (160, 147));
        assert_eq!(
            r.process(SourceBlock::F32(&[0.0])).unwrap_err(),
            ResampleError::PartialFrame
        );
        assert_eq!(
            r.process(SourceBlock::F32(&[0.0; 10])).unwrap_err(),
            ResampleError::BlockTooBig { frames: 5, max: 4 }
        );
    }
}
