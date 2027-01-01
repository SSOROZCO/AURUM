// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (C) 2026 Orozco Sergio Sebastián — https://github.com/SSOROZCO/AURUM
// Parte de AURUM. Hecho en Mendoza, Argentina. Mate, los Andes y buen oído.
// src/packer.rs
//! Empaquetador: el único punto de conversión de la cadena. Recibe bloques
//! del decodificador y arma la palabra exacta que pide el dispositivo.
//!
//! Convenciones de entrada: `S16` es la muestra tal cual; `S24In32` lleva los
//! 24 bits justificados a la derecha y con signo extendido; `S32` es palabra
//! completa (justificada a la izquierda). Solo `F32` es flotante.
//!
//! Entre enteros, a volumen máximo, no hay redondeo ni dither: ensanchar
//! rellena con ceros abajo y angostar descarta los bits bajos. El veredicto es
//! quien lo dice.
//!
//! Por debajo del máximo (o por encima) cada muestra se multiplica en `f64` y
//! se redondea una sola vez, al entero más cercano de la palabra de destino;
//! en empate, al par. Sin dither. Lo que se sale del rango se satura en el
//! extremo, nunca envuelve, y se cuenta.
#![allow(dead_code)]

use crate::hal::{SinkError, SinkErrorKind, Written};
use crate::probe::SampleFormat;
use crate::verdict::{SourceDepth, UNITY_TOLERANCE_DB};

#[derive(Clone, Copy, Debug)]
pub enum SourceBlock<'a> {
    S16(&'a [i16]),
    S24In32(&'a [i32]),
    S32(&'a [i32]),
    F32(&'a [f32]),
}

impl SourceBlock<'_> {
    pub fn len(&self) -> usize {
        match self {
            Self::S16(s) => s.len(),
            Self::S24In32(s) | Self::S32(s) => s.len(),
            Self::F32(s) => s.len(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SampleBlock<'a> {
    S16(&'a [i16]),
    S24In32(&'a [i32]),
    /// `S24_3LE`: tres bytes por muestra, el bajo primero.
    S24Packed(&'a [u8]),
    S32(&'a [i32]),
    Dsd(&'a [u8]),
}

impl SampleBlock<'_> {
    /// Muestras que trae el bloque (en DSD, bytes).
    pub fn samples(&self) -> usize {
        match self {
            Self::S16(s) => s.len(),
            Self::S24In32(s) | Self::S32(s) => s.len(),
            Self::S24Packed(s) => s.len() / 3,
            Self::Dsd(s) => s.len(),
        }
    }

    /// Los bytes tal como van a memoria del dispositivo.
    pub fn to_bytes(&self) -> Vec<u8> {
        match self {
            Self::S16(s) => s.iter().flat_map(|v| v.to_ne_bytes()).collect(),
            Self::S24In32(s) | Self::S32(s) => s.iter().flat_map(|v| v.to_ne_bytes()).collect(),
            Self::S24Packed(s) | Self::Dsd(s) => s.to_vec(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProbeReport {
    pub samples: usize,
    pub mismatches: usize,
    pub first_mismatch: Option<usize>,
    pub error: Option<SinkError>,
}

impl ProbeReport {
    /// Una rampa vacía no prueba nada: no pasa.
    pub fn passed(&self) -> bool {
        self.samples > 0 && self.mismatches == 0 && self.error.is_none()
    }
}

const S24_MIN: i32 = -(1 << 23);
const S24_MAX: i32 = (1 << 23) - 1;

fn pack_failed() -> SinkError {
    SinkError::new(SinkErrorKind::PackFailed)
}

/// Rampa de `steps` puntos entre el mínimo y el máximo de `bits` bits, en
/// entero justificado a la derecha.
pub fn ramp(bits: u32, steps: u32) -> Vec<i32> {
    let bits = bits.clamp(2, 32);
    let min = -(1i64 << (bits - 1));
    let span = (1i64 << bits) - 1;
    let last = steps.max(2) - 1;
    (0..=last)
        .map(|i| (min + span * i as i64 / last as i64) as i32)
        .collect()
}

/// Lleva `x`, en unidades del bit menos significativo de una palabra de
/// `bits` bits, a entero justificado a la izquierda. El `bool` dice si saturó.
fn quantize(x: f64, bits: u32) -> (i32, bool) {
    let half = (1u64 << (bits - 1)) as f64;
    let rounded = x.round_ties_even();
    let clipped = rounded < -half || rounded > half - 1.0;
    (
        (rounded.clamp(-half, half - 1.0) as i32) << (32 - bits),
        clipped,
    )
}

/// Cuenta las muestras que difieren, comparando de a `width` bytes.
fn compare(got: &[u8], expected: &[u8], width: usize) -> (usize, Option<usize>) {
    let count = got.len().max(expected.len()).div_ceil(width);
    let mut mismatches = 0;
    let mut first = None;
    for i in 0..count {
        let range = i * width..(i + 1) * width;
        if got.get(range.clone()) != expected.get(range) {
            mismatches += 1;
            first.get_or_insert(i);
        }
    }
    (mismatches, first)
}

/// Silencio DSD, ya en el orden de la salida. Medido en el Q1 Mark II. Los
/// ceros no sirven: en DSD son fondo de escala negativo.
pub const DSD_SILENCE: u8 = 0x55;

/// Marcadores DoP: alternan por cuadro, el mismo en todos los canales.
const DOP_MARKERS: [u8; 2] = [0x05, 0xFA];

/// El byte `i` del canal llevado a MSB primero; pasado el final, silencio.
fn dsd_byte(channel: &[u8], i: usize, msb_first: bool) -> u8 {
    match channel.get(i) {
        Some(&b) if msb_first => b,
        Some(&b) => b.reverse_bits(),
        None => DSD_SILENCE,
    }
}

fn dsd_frames(channels: &[&[u8]], per_frame: usize) -> usize {
    channels
        .iter()
        .map(|c| c.len())
        .max()
        .unwrap_or(0)
        .div_ceil(per_frame)
}

/// Canales ya separados a `DSD_U32_BE` entrelazado: cuatro bytes por canal y
/// cuadro, el más antiguo primero. El último cuadro se completa con silencio,
/// así que a mitad de tema cada canal tiene que venir en múltiplos de 4.
pub fn dsd_u32_be(channels: &[&[u8]], msb_first: bool) -> Vec<u8> {
    let frames = dsd_frames(channels, 4);
    let mut out = Vec::with_capacity(frames * channels.len() * 4);
    for frame in 0..frames {
        for channel in channels {
            out.extend((0..4).map(|i| dsd_byte(channel, frame * 4 + i, msb_first)));
        }
    }
    out
}

/// Canales ya separados a DoP en `S32_LE`: marcador en el byte alto, 16 bits
/// DSD debajo (el más antiguo arriba) y el byte bajo en cero. `first_frame`
/// es el número de cuadros ya emitidos, para que el marcador no se repita
/// entre bloques. A mitad de tema cada canal tiene que venir en múltiplos de 2.
pub fn dop_s32_le(channels: &[&[u8]], msb_first: bool, first_frame: u64) -> Vec<i32> {
    let frames = dsd_frames(channels, 2);
    let mut out = Vec::with_capacity(frames * channels.len());
    for frame in 0..frames {
        let marker = DOP_MARKERS[((first_frame + frame as u64) % 2) as usize];
        for channel in channels {
            let older = dsd_byte(channel, frame * 2, msb_first);
            let newer = dsd_byte(channel, frame * 2 + 1, msb_first);
            out.push(i32::from_be_bytes([marker, older, newer, 0]).to_le());
        }
    }
    out
}

pub struct Packer {
    format: SampleFormat,
    depth: SourceDepth,
    b16: Vec<i16>,
    b32: Vec<i32>,
    bytes: Vec<u8>,
    /// Factor lineal. `None`: volumen máximo, las muestras no se tocan.
    gain: Option<f64>,
    /// Posiciones del último bloque que saturaron, en orden.
    clipped: Vec<usize>,
    /// DSD nativo o DoP: las palabras ya vienen armadas y no se tocan.
    raw: bool,
}

impl Packer {
    /// Solo formatos PCM con ancho conocido: DSD no se convierte acá.
    pub fn new(format: SampleFormat, depth: SourceDepth) -> Result<Self, SinkError> {
        if format.bits().is_none() {
            return Err(SinkError::new(SinkErrorKind::FormatRejected));
        }
        Ok(Self {
            format,
            depth,
            b16: Vec::new(),
            b32: Vec::new(),
            bytes: Vec::new(),
            gain: None,
            clipped: Vec::new(),
            raw: false,
        })
    }

    /// Para palabras de `dsd_u32_be` o `dop_s32_le`: pasan tal cual, sin
    /// volumen ni conversión.
    pub fn raw(format: SampleFormat) -> Result<Self, SinkError> {
        if !matches!(format, SampleFormat::DsdU32Be | SampleFormat::S32Le) {
            return Err(SinkError::new(SinkErrorKind::FormatRejected));
        }
        Ok(Self {
            format,
            depth: SourceDepth::Integer(32),
            b16: Vec::new(),
            b32: Vec::new(),
            bytes: Vec::new(),
            gain: None,
            clipped: Vec::new(),
            raw: true,
        })
    }

    pub fn format(&self) -> SampleFormat {
        self.format
    }

    /// Volumen por software en dB; 0 es el máximo.
    pub fn set_volume(&mut self, db: f64) {
        self.gain = (db.abs() > UNITY_TOLERANCE_DB).then(|| 10f64.powf(db / 20.0));
    }

    /// Cuántas de las primeras `samples` muestras del último bloque saturaron.
    /// Así un bloque aceptado a medias y reenviado no se cuenta dos veces.
    pub fn clipped_before(&self, samples: usize) -> u64 {
        self.clipped.partition_point(|&i| i < samples) as u64
    }

    fn target_bits(&self) -> u32 {
        // `new` ya descartó los formatos sin ancho.
        self.format.bits().unwrap_or(32)
    }

    /// El bloque no puede ser más angosto que el origen (se habrían perdido
    /// bits antes de llegar) y una fuente flotante solo entra como `F32`.
    fn check_block(&self, src: &SourceBlock<'_>) -> Result<(), SinkError> {
        let width = match src {
            SourceBlock::S16(_) => 16,
            SourceBlock::S24In32(_) => 24,
            SourceBlock::S32(_) => 32,
            SourceBlock::F32(_) => return Ok(()),
        };
        if self.depth.is_float() || self.depth.bits() > width {
            return Err(pack_failed());
        }
        Ok(())
    }

    /// Cada muestra llevada a entero de 32 bits justificado a la izquierda.
    fn justify(&self, src: &SourceBlock<'_>) -> Result<Vec<i32>, SinkError> {
        self.check_block(src)?;
        match src {
            SourceBlock::S16(s) => Ok(s.iter().map(|&v| (v as i32) << 16).collect()),
            SourceBlock::S24In32(s) => s
                .iter()
                .map(|&v| {
                    if (S24_MIN..=S24_MAX).contains(&v) {
                        Ok(v << 8)
                    } else {
                        Err(pack_failed())
                    }
                })
                .collect(),
            SourceBlock::S32(s) => Ok(s.to_vec()),
            // `pack` atiende el flotante con volumen: se cuantiza una vez.
            SourceBlock::F32(s) => {
                let bits = self.target_bits();
                let scale = (1u64 << (bits - 1)) as f64;
                s.iter()
                    .map(|&x| {
                        if !x.is_finite() {
                            return Err(pack_failed());
                        }
                        Ok(quantize(x as f64 * scale, bits).0)
                    })
                    .collect()
            }
        }
    }

    /// Las muestras con el volumen aplicado, justificadas a la izquierda.
    fn attenuate(&mut self, src: &SourceBlock<'_>, gain: f64) -> Result<Vec<i32>, SinkError> {
        let bits = self.target_bits();
        // En unidades del destino. El entero parte de la palabra justificada.
        let values: Vec<f64> = match src {
            SourceBlock::F32(s) => {
                self.check_block(src)?;
                if s.iter().any(|x| !x.is_finite()) {
                    return Err(pack_failed());
                }
                let scale = (1u64 << (bits - 1)) as f64;
                s.iter().map(|&x| f64::from(x) * scale).collect()
            }
            _ => {
                let step = (1u64 << (32 - bits)) as f64;
                self.justify(src)?
                    .iter()
                    .map(|&v| f64::from(v) / step)
                    .collect()
            }
        };
        let mut out = Vec::with_capacity(values.len());
        for (i, value) in values.into_iter().enumerate() {
            let (word, clipped) = quantize(value * gain, bits);
            if clipped {
                self.clipped.push(i);
            }
            out.push(word);
        }
        Ok(out)
    }

    /// Único punto de conversión. Deja `out` apuntando al búfer propio.
    pub fn pack<'p>(
        &'p mut self,
        src: &SourceBlock<'_>,
        out: &mut SampleBlock<'p>,
    ) -> Result<Written, SinkError> {
        self.clipped.clear();
        if self.raw {
            let SourceBlock::S32(words) = src else {
                return Err(pack_failed());
            };
            if self.format == SampleFormat::DsdU32Be {
                self.bytes.clear();
                self.bytes
                    .extend(words.iter().flat_map(|w| w.to_ne_bytes()));
                *out = SampleBlock::Dsd(&self.bytes);
                return Ok(Written {
                    samples: self.bytes.len(),
                });
            }
            self.b32.clear();
            self.b32.extend_from_slice(words);
            *out = SampleBlock::S32(&self.b32);
            return Ok(Written {
                samples: words.len(),
            });
        }
        let wide = match self.gain {
            None => self.justify(src)?,
            Some(gain) => self.attenuate(src, gain)?,
        };
        let samples = wide.len();
        match self.format {
            SampleFormat::S16Le => {
                self.b16.clear();
                self.b16
                    .extend(wide.iter().map(|&v| ((v >> 16) as i16).to_le()));
                *out = SampleBlock::S16(&self.b16);
            }
            SampleFormat::S24Le => {
                self.b32.clear();
                // Desplazamiento aritmético: el byte alto queda con el signo.
                self.b32.extend(wide.iter().map(|&v| (v >> 8).to_le()));
                *out = SampleBlock::S24In32(&self.b32);
            }
            SampleFormat::S24_3Le => {
                self.bytes.clear();
                for &v in &wide {
                    self.bytes.extend_from_slice(&v.to_le_bytes()[1..]);
                }
                *out = SampleBlock::S24Packed(&self.bytes);
            }
            SampleFormat::S32Le => {
                self.b32.clear();
                self.b32.extend(wide.iter().map(|&v| v.to_le()));
                *out = SampleBlock::S32(&self.b32);
            }
            SampleFormat::S32Be => {
                self.b32.clear();
                self.b32.extend(wide.iter().map(|&v| v.to_be()));
                *out = SampleBlock::S32(&self.b32);
            }
            _ => return Err(pack_failed()),
        }
        Ok(Written { samples })
    }

    /// Los bytes que deberían salir, calculados por otro camino: aritmética
    /// sobre el valor y no los desplazamientos de `pack`.
    fn expected(&self, src: &SourceBlock<'_>) -> Result<Vec<u8>, SinkError> {
        self.check_block(src)?;
        let bits = self.target_bits();
        let rescale = |v: i64, from: u32| -> i64 {
            if bits >= from {
                v * (1i64 << (bits - from))
            } else {
                v.div_euclid(1i64 << (from - bits))
            }
        };
        let values: Vec<i64> = match src {
            SourceBlock::S16(s) => s.iter().map(|&v| rescale(v.into(), 16)).collect(),
            SourceBlock::S24In32(s) => s.iter().map(|&v| rescale(v.into(), 24)).collect(),
            SourceBlock::S32(s) => s.iter().map(|&v| rescale(v.into(), 32)).collect(),
            SourceBlock::F32(s) => {
                let scale = 2f64.powi(bits as i32 - 1);
                s.iter()
                    .map(|&x| {
                        (f64::from(x) * scale)
                            .round_ties_even()
                            .clamp(-scale, scale - 1.0) as i64
                    })
                    .collect()
            }
        };
        let mut out = Vec::new();
        for v in values {
            match self.format {
                SampleFormat::S16Le => out.extend_from_slice(&v.to_le_bytes()[..2]),
                SampleFormat::S24_3Le => out.extend_from_slice(&v.to_le_bytes()[..3]),
                SampleFormat::S24Le | SampleFormat::S32Le => {
                    out.extend_from_slice(&v.to_le_bytes()[..4])
                }
                SampleFormat::S32Be => out.extend_from_slice(&(v as i32).to_be_bytes()),
                _ => return Err(pack_failed()),
            }
        }
        Ok(out)
    }

    /// Empaqueta una rampa conocida y la compara byte a byte. Con un solo
    /// mismatch el intento no arranca.
    pub fn probe(&self, ramp: &SourceBlock<'_>) -> ProbeReport {
        let failed = |error| ProbeReport {
            samples: ramp.len(),
            mismatches: 0,
            first_mismatch: None,
            error: Some(error),
        };
        // Un empaquetador aparte: probar no toca los búferes de reproducción.
        let mut scratch = match Packer::new(self.format, self.depth) {
            Ok(p) => p,
            Err(e) => return failed(e),
        };
        let mut block = SampleBlock::S16(&[]);
        if let Err(e) = scratch.pack(ramp, &mut block) {
            return failed(e);
        }
        let got = block.to_bytes();
        let expected = match self.expected(ramp) {
            Ok(x) => x,
            Err(e) => return failed(e),
        };
        let width = match self.format {
            SampleFormat::S16Le => 2,
            SampleFormat::S24_3Le => 3,
            _ => 4,
        };
        let (mismatches, first_mismatch) = compare(&got, &expected, width);
        ProbeReport {
            samples: ramp.len(),
            mismatches,
            first_mismatch,
            error: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use SampleFormat::*;

    fn bytes(format: SampleFormat, depth: u32, src: SourceBlock<'_>) -> Vec<u8> {
        let mut p = Packer::new(format, SourceDepth::Integer(depth)).unwrap();
        let mut out = SampleBlock::S16(&[]);
        p.pack(&src, &mut out).unwrap();
        out.to_bytes()
    }

    #[test]
    fn s16_passes_through() {
        assert_eq!(
            bytes(S16Le, 16, SourceBlock::S16(&[0x1234, -2])),
            [0x34, 0x12, 0xFE, 0xFF]
        );
    }

    #[test]
    fn s16_into_s32_pads_zeros_below() {
        assert_eq!(
            bytes(S32Le, 16, SourceBlock::S16(&[0x1234])),
            [0, 0, 0x34, 0x12]
        );
        assert_eq!(
            bytes(S32Le, 16, SourceBlock::S16(&[-1])),
            [0, 0, 0xFF, 0xFF]
        );
    }

    #[test]
    fn s24_packed_is_three_bytes_low_first() {
        let got = bytes(S24_3Le, 24, SourceBlock::S24In32(&[0x123456, -2]));
        assert_eq!(got, [0x56, 0x34, 0x12, 0xFE, 0xFF, 0xFF]);
    }

    #[test]
    fn s24_in_32_extends_the_sign() {
        let got = bytes(S24Le, 24, SourceBlock::S24In32(&[-2, 0x7FFFFF]));
        assert_eq!(got, [0xFE, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x7F, 0x00]);
    }

    #[test]
    fn s24_into_s32_shifts_eight_bits() {
        let got = bytes(S32Le, 24, SourceBlock::S24In32(&[0x123456, S24_MIN]));
        assert_eq!(got, [0x00, 0x56, 0x34, 0x12, 0x00, 0x00, 0x00, 0x80]);
    }

    #[test]
    fn s32_be_swaps_bytes() {
        let got = bytes(S32Be, 32, SourceBlock::S32(&[0x12345678]));
        assert_eq!(got, [0x12, 0x34, 0x56, 0x78]);
    }

    #[test]
    fn narrowing_drops_the_low_bits() {
        let got = bytes(S16Le, 24, SourceBlock::S24In32(&[0x1234FF]));
        assert_eq!(got, [0x34, 0x12]);
    }

    #[test]
    fn s24_out_of_range_is_pack_failed() {
        let mut p = Packer::new(S32Le, SourceDepth::Integer(24)).unwrap();
        let mut out = SampleBlock::S16(&[]);
        let err = p
            .pack(&SourceBlock::S24In32(&[0x800000]), &mut out)
            .unwrap_err();
        assert_eq!(err.kind, SinkErrorKind::PackFailed);
    }

    #[test]
    fn block_narrower_than_source_is_pack_failed() {
        let mut p = Packer::new(S32Le, SourceDepth::Integer(24)).unwrap();
        let mut out = SampleBlock::S16(&[]);
        assert!(p.pack(&SourceBlock::S16(&[1]), &mut out).is_err());
    }

    #[test]
    fn float_full_scale_clamps_and_nan_fails() {
        let mut p = Packer::new(S16Le, SourceDepth::Float(32)).unwrap();
        {
            let mut out = SampleBlock::S16(&[]);
            p.pack(&SourceBlock::F32(&[1.0, -1.0, 0.5]), &mut out)
                .unwrap();
            assert_eq!(out, SampleBlock::S16(&[i16::MAX, i16::MIN, 16_384]));
        }
        let mut out = SampleBlock::S16(&[]);
        assert!(p.pack(&SourceBlock::F32(&[f32::NAN]), &mut out).is_err());
    }

    #[test]
    fn integer_via_float_up_to_24_bits_round_trips() {
        let ints = ramp(24, 1001);
        let floats: Vec<f32> = ints.iter().map(|&v| v as f32 / 8_388_608.0).collect();
        assert_eq!(
            bytes(S24_3Le, 24, SourceBlock::F32(&floats)),
            bytes(S24_3Le, 24, SourceBlock::S24In32(&ints))
        );
    }

    fn dop_bytes(words: &[i32]) -> Vec<u8> {
        SampleBlock::S32(words).to_bytes()
    }

    #[test]
    fn native_silence_stays_silence_from_an_msb_source() {
        let s = [DSD_SILENCE; 8];
        assert_eq!(dsd_u32_be(&[&s, &s], true), [0x55; 16]);
        // De una fuente LSB el mismo byte es otro patrón en el tiempo.
        assert_eq!(dsd_u32_be(&[&s, &s], false), [0xAA; 16]);
    }

    #[test]
    fn native_keeps_channel_byte_and_bit_order() {
        let l = [0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08];
        let r = [0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18];
        assert_eq!(
            dsd_u32_be(&[&l, &r], true),
            [
                1, 2, 3, 4, 0x11, 0x12, 0x13, 0x14, 5, 6, 7, 8, 0x15, 0x16, 0x17, 0x18
            ]
        );
        // LSB primero: se dan vuelta los bits de cada byte, no los bytes.
        assert_eq!(dsd_u32_be(&[&l[..4]], false), [0x80, 0x40, 0xC0, 0x20]);
    }

    #[test]
    fn native_tail_is_filled_with_dsd_silence() {
        assert_eq!(
            dsd_u32_be(&[&[1, 2, 3, 4, 5], &[9]], true),
            [
                1, 2, 3, 4, 9, 0x55, 0x55, 0x55, 5, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55
            ]
        );
        // El relleno no se invierte aunque la fuente sea LSB.
        assert_eq!(dsd_u32_be(&[&[0x01]], false), [0x80, 0x55, 0x55, 0x55]);
        assert!(dsd_u32_be(&[&[], &[]], true).is_empty());
    }

    #[test]
    fn dop_places_the_bits_under_alternating_markers() {
        let l = [0x01, 0x02, 0x03, 0x04];
        let r = [0x11, 0x12, 0x13, 0x14];
        assert_eq!(
            dop_bytes(&dop_s32_le(&[&l, &r], true, 0)),
            [
                0, 0x02, 0x01, 0x05, 0, 0x12, 0x11, 0x05, 0, 0x04, 0x03, 0xFA, 0, 0x14, 0x13, 0xFA,
            ]
        );
    }

    #[test]
    fn dop_marker_phase_crosses_blocks() {
        let data = [0x01, 0x02, 0x03, 0x04, 0x05, 0x06];
        let mut split = dop_s32_le(&[&data[..2]], false, 0);
        split.extend(dop_s32_le(&[&data[2..]], false, 1));
        assert_eq!(split, dop_s32_le(&[&data], false, 0));
        assert_eq!(
            dop_bytes(&split),
            [
                0, 0x40, 0x80, 0x05, 0, 0x20, 0xC0, 0xFA, 0, 0x60, 0xA0, 0x05
            ]
        );
    }

    #[test]
    fn dop_tail_is_filled_with_dsd_silence() {
        assert_eq!(
            dop_bytes(&dop_s32_le(&[&[1, 2, 3], &[]], true, 0)),
            [
                0, 2, 1, 0x05, 0, 0x55, 0x55, 0x05, 0, 0x55, 3, 0xFA, 0, 0x55, 0x55, 0xFA,
            ]
        );
    }

    #[test]
    fn a_raw_packer_copies_the_words_and_ignores_volume() {
        let words = [
            i32::from_ne_bytes([1, 2, 3, 4]),
            i32::from_ne_bytes([5, 6, 7, 8]),
        ];
        for format in [DsdU32Be, S32Le] {
            let mut p = Packer::raw(format).unwrap();
            p.set_volume(-20.0);
            let mut out = SampleBlock::S16(&[]);
            p.pack(&SourceBlock::S32(&words), &mut out).unwrap();
            assert_eq!(out.to_bytes(), [1, 2, 3, 4, 5, 6, 7, 8]);
            let mut other = SampleBlock::S16(&[]);
            assert!(p.pack(&SourceBlock::F32(&[0.0]), &mut other).is_err());
        }
        assert!(Packer::raw(S16Le).is_err());
    }

    #[test]
    fn dsd_format_has_no_packer() {
        assert!(Packer::new(DsdU32Le, SourceDepth::Integer(1)).is_err());
    }

    #[test]
    fn ramp_touches_both_ends() {
        let r = ramp(24, 100);
        assert_eq!((r[0], r[99]), (S24_MIN, S24_MAX));
        let r = ramp(32, 3);
        assert_eq!((r[0], r[2]), (i32::MIN, i32::MAX));
    }

    #[test]
    fn probe_passes_on_every_pcm_format() {
        let r = ramp(24, 4096);
        for format in [S16Le, S24Le, S24_3Le, S32Le, S32Be] {
            let p = Packer::new(format, SourceDepth::Integer(24)).unwrap();
            let report = p.probe(&SourceBlock::S24In32(&r));
            assert!(report.passed(), "{format:?}: {report:?}");
        }
    }

    #[test]
    fn probe_of_an_empty_ramp_does_not_pass() {
        let p = Packer::new(S32Le, SourceDepth::Integer(16)).unwrap();
        assert!(!p.probe(&SourceBlock::S16(&[])).passed());
    }

    #[test]
    fn compare_finds_a_single_wrong_byte() {
        assert_eq!(
            compare(&[1, 2, 3, 4, 5, 6], &[1, 2, 3, 4, 9, 6], 3),
            (1, Some(1))
        );
        assert_eq!(compare(&[1, 2], &[1, 2, 3, 4], 2), (1, Some(1)));
    }

    fn at_volume(
        format: SampleFormat,
        depth: SourceDepth,
        db: f64,
        src: SourceBlock<'_>,
    ) -> (Vec<u8>, u64) {
        let mut p = Packer::new(format, depth).unwrap();
        p.set_volume(db);
        let mut out = SampleBlock::S16(&[]);
        p.pack(&src, &mut out).unwrap();
        let bytes = out.to_bytes();
        (bytes, p.clipped_before(src.len()))
    }

    #[test]
    fn volume_at_max_is_bit_for_bit() {
        let r = ramp(32, 4097);
        for format in [S16Le, S24Le, S24_3Le, S32Le, S32Be] {
            let src = SourceBlock::S32(&r);
            let plain = bytes(format, 32, src);
            let at_max = at_volume(format, SourceDepth::Integer(32), 0.0, src);
            assert_eq!(at_max, (plain, 0), "{format:?}");
        }
    }

    #[test]
    fn volume_below_max_scales_and_rounds_to_the_target_word() {
        // La mitad exacta, para que las cuentas se vean.
        let half = 20.0 * 0.5f64.log10();
        let src = SourceBlock::S16(&[1000, -1000, 3, 5, -3]);
        let (got, clipped) = at_volume(S16Le, SourceDepth::Integer(16), half, src);
        // 1,5 → 2; 2,5 → 2; -1,5 → -2: al par en los empates.
        let expected: Vec<u8> = [500i16, -500, 2, 2, -2]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        assert_eq!((got, clipped), (expected, 0));
        // En una palabra más ancha no se pierde la mitad.
        let (got, _) = at_volume(
            S32Le,
            SourceDepth::Integer(16),
            half,
            SourceBlock::S16(&[3]),
        );
        assert_eq!(got, (3i32 << 15).to_le_bytes());
        // El flotante se escala antes de cuantizar.
        let src = SourceBlock::F32(&[0.5]);
        let (got, _) = at_volume(S16Le, SourceDepth::Float(32), half, src);
        assert_eq!(got, 8_192i16.to_le_bytes());
    }

    #[test]
    fn volume_edges_saturate_instead_of_wrapping() {
        let edges = [i32::MAX, i32::MIN, 0];
        let src = SourceBlock::S32(&edges);
        let (got, clipped) = at_volume(S32Le, SourceDepth::Integer(32), 6.0, src);
        let expected: Vec<u8> = edges.iter().flat_map(|v| v.to_le_bytes()).collect();
        assert_eq!((got, clipped), (expected, 2));
        // Al angostar, redondear el máximo hacia arriba tampoco envuelve.
        let (got, clipped) = at_volume(S16Le, SourceDepth::Integer(32), 0.02, src);
        assert_eq!(&got[..4], [0xFF, 0x7F, 0x00, 0x80]);
        assert_eq!(clipped, 2);
        // Silencio total: ni NaN ni desborde.
        let (got, clipped) = at_volume(S32Le, SourceDepth::Integer(32), f64::NEG_INFINITY, src);
        assert_eq!((got, clipped), (vec![0; 12], 0));
    }
}
