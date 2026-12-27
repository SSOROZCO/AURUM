// src/packer.rs
//! Empaquetador: el único punto de conversión de la cadena. Recibe bloques
//! del decodificador y arma la palabra exacta que pide el dispositivo.
//!
//! Convenciones de entrada: `S16` es la muestra tal cual; `S24In32` lleva los
//! 24 bits justificados a la derecha y con signo extendido; `S32` es palabra
//! completa (justificada a la izquierda). Solo `F32` es flotante.
//!
//! Entre enteros no hay redondeo ni dither: ensanchar rellena con ceros abajo
//! y angostar descarta los bits bajos. El veredicto es quien lo dice.
#![allow(dead_code)]

use crate::hal::{SinkError, SinkErrorKind, Written};
use crate::probe::SampleFormat;
use crate::verdict::SourceDepth;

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

pub struct Packer {
    format: SampleFormat,
    depth: SourceDepth,
    b16: Vec<i16>,
    b32: Vec<i32>,
    bytes: Vec<u8>,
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
        })
    }

    pub fn format(&self) -> SampleFormat {
        self.format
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
            SourceBlock::F32(s) => {
                let bits = self.target_bits();
                let scale = (1u64 << (bits - 1)) as f64;
                s.iter()
                    .map(|&x| {
                        if !x.is_finite() {
                            return Err(pack_failed());
                        }
                        let v = (x as f64 * scale)
                            .round_ties_even()
                            .clamp(-scale, scale - 1.0);
                        Ok((v as i32) << (32 - bits))
                    })
                    .collect()
            }
        }
    }

    /// Único punto de conversión. Deja `out` apuntando al búfer propio.
    pub fn pack<'p>(
        &'p mut self,
        src: &SourceBlock<'_>,
        out: &mut SampleBlock<'p>,
    ) -> Result<Written, SinkError> {
        let wide = self.justify(src)?;
        let samples = wide.len();
        match self.format {
            SampleFormat::S16Le => {
                self.b16.clear();
                self.b16.extend(wide.iter().map(|&v| ((v >> 16) as i16).to_le()));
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
        assert_eq!(bytes(S16Le, 16, SourceBlock::S16(&[0x1234, -2])), [0x34, 0x12, 0xFE, 0xFF]);
    }

    #[test]
    fn s16_into_s32_pads_zeros_below() {
        assert_eq!(bytes(S32Le, 16, SourceBlock::S16(&[0x1234])), [0, 0, 0x34, 0x12]);
        assert_eq!(bytes(S32Le, 16, SourceBlock::S16(&[-1])), [0, 0, 0xFF, 0xFF]);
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
        let err = p.pack(&SourceBlock::S24In32(&[0x800000]), &mut out).unwrap_err();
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
            p.pack(&SourceBlock::F32(&[1.0, -1.0, 0.5]), &mut out).unwrap();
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
        assert_eq!(compare(&[1, 2, 3, 4, 5, 6], &[1, 2, 3, 4, 9, 6], 3), (1, Some(1)));
        assert_eq!(compare(&[1, 2], &[1, 2, 3, 4], 2), (1, Some(1)));
    }
}
