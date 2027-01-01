// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (C) 2026 Orozco Sergio Sebastián — https://github.com/SSOROZCO/AURUM
// Parte de AURUM. Hecho en Mendoza, Argentina. Mate, los Andes y buen oído.
// src/decode.rs
//! Decodificación con Symphonia. Entrega bloques en el tipo entero
//! propio del archivo; solo los códecs con pérdida (y el WAV flotante) salen
//! en `F32`.
//!
//! Reglas:
//! - Entre enteros no hay conversión con pérdida: si una muestra trae más
//!   bits de los que el archivo declara, es un error y no se recorta.
//! - No se inventan muestras. Un paquete roto se saltea y se cuenta; el hueco
//!   no se rellena con silencio.
//! - MP3, AAC y Vorbis: Symphonia solo entrega `f32`. Se declaran `lossy`,
//!   `Float(32)` y `through_float`.
//! - Sin recorte gapless: en los códecs con pérdida sale también el relleno
//!   del codificador.
#![allow(dead_code)]

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::time::Duration;

use symphonia::core::audio::{AudioBufferRef, Signal};
use symphonia::core::codecs::{
    CODEC_TYPE_AAC, CODEC_TYPE_ADPCM_IMA_WAV, CODEC_TYPE_ADPCM_MS, CODEC_TYPE_ALAC,
    CODEC_TYPE_FLAC, CODEC_TYPE_MP3, CODEC_TYPE_NULL, CODEC_TYPE_PCM_ALAW, CODEC_TYPE_PCM_F32LE,
    CODEC_TYPE_PCM_F64LE, CODEC_TYPE_PCM_MULAW, CODEC_TYPE_PCM_S16BE, CODEC_TYPE_PCM_S16LE,
    CODEC_TYPE_PCM_S24BE, CODEC_TYPE_PCM_S24LE, CODEC_TYPE_PCM_S32BE, CODEC_TYPE_PCM_S32LE,
    CODEC_TYPE_PCM_U8, CODEC_TYPE_VORBIS, CodecParameters, Decoder, DecoderOptions,
};
use symphonia::core::errors::Error as Symphonia;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;

use crate::hal::Intent;
use crate::packer::SourceBlock;
use crate::verdict::{Lang, SourceDepth};

/// Tantos paquetes rotos seguidos ya no son un tema con un defecto.
const MAX_BAD_IN_A_ROW: u32 = 64;

/// En los códecs con pérdida un paquete depende de los anteriores: al saltar
/// se empieza este margen antes y se descarta. Sin él, Vorbis cae después del
/// destino.
const LOSSY_PREROLL: u64 = 16_384;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// No se pudo abrir o leer el archivo.
    Open(String),
    /// DSD: es de CRIBA, no de acá.
    Dsd,
    Unsupported(String),
    Corrupt(String),
    /// El audio termina antes de lo que declara el archivo.
    Truncated {
        expected: u64,
        got: u64,
    },
    /// La tasa o los canales cambian a mitad del archivo.
    FormatChanged,
    SeekOutOfRange {
        frame: u64,
        total: u64,
    },
    Seek(String),
}

impl DecodeError {
    pub fn describe(&self, lang: Lang) -> String {
        let es = lang == Lang::Es;
        let pick = |a: &str, b: &str| if es { a.to_string() } else { b.to_string() };
        match self {
            Self::Open(e) => format!(
                "{}: {e}",
                pick(
                    "no se pudo abrir el archivo",
                    "the file could not be opened"
                )
            ),
            Self::Dsd => pick(
                "el archivo es DSD; este decodificador es solo PCM",
                "this is a DSD file; this decoder handles PCM only",
            ),
            Self::Unsupported(e) => {
                format!("{}: {e}", pick("formato no admitido", "unsupported format"))
            }
            Self::Corrupt(e) => format!("{}: {e}", pick("archivo dañado", "damaged file")),
            Self::Truncated { expected, got } => {
                if es {
                    format!("el archivo está cortado: declara {expected} cuadros y llega a {got}")
                } else {
                    format!(
                        "the file is truncated: it declares {expected} frames and ends at {got}"
                    )
                }
            }
            Self::FormatChanged => pick(
                "el formato cambia a mitad del archivo",
                "the format changes partway through the file",
            ),
            Self::SeekOutOfRange { frame, total } => {
                if es {
                    format!("posición fuera del tema: cuadro {frame} de {total}")
                } else {
                    format!("position out of range: frame {frame} of {total}")
                }
            }
            Self::Seek(e) => format!("{}: {e}", pick("no se pudo saltar", "seeking failed")),
        }
    }
}

/// Lo que el archivo dice de sí mismo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamInfo {
    pub rate: u32,
    pub channels: u32,
    pub depth: SourceDepth,
    pub lossy: bool,
    /// El códec solo entrega flotante: las muestras no son las del origen.
    pub through_float: bool,
    /// Float de 64 bits en el archivo, entregado en 32.
    pub narrowed: bool,
    /// `None` si el contenedor no lo dice. En un MP3 sin cabecera Xing,
    /// Symphonia lo estima.
    pub total_frames: Option<u64>,
}

impl StreamInfo {
    pub fn duration(&self) -> Option<Duration> {
        self.total_frames
            .map(|n| Duration::from_secs_f64(n as f64 / f64::from(self.rate)))
    }
}

/// Dónde quedó un salto.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Seeked {
    /// El primer cuadro que va a entregar `next_block`.
    pub frame: u64,
    /// Cuadros decodificados y tirados para llegar ahí desde el paquete.
    pub discarded: u64,
}

/// Cómo se saca el bloque de lo que entrega Symphonia.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Layout {
    S16,
    S24,
    S32,
    F32,
}

#[derive(Default)]
struct Buffers {
    s16: Vec<i16>,
    s32: Vec<i32>,
    f32: Vec<f32>,
}

impl Buffers {
    fn clear(&mut self) {
        self.s16.clear();
        self.s32.clear();
        self.f32.clear();
    }

    /// Intercala un búfer planar. Los de FLAC y ALAC vienen justificados a la
    /// izquierda en 32 bits; los PCM, en el ancho de su contenedor.
    fn fill(&mut self, decoded: &AudioBufferRef<'_>, layout: Layout) -> Result<(), DecodeError> {
        self.clear();
        let frames = decoded.frames();
        let channels = decoded.spec().channels.count();
        macro_rules! each {
            ($buf:expr, |$v:ident| $body:expr) => {
                for i in 0..frames {
                    for c in 0..channels {
                        let $v = $buf.chan(c)[i];
                        $body;
                    }
                }
            };
        }
        match (decoded, layout) {
            (AudioBufferRef::S16(b), Layout::S16) => each!(b, |v| self.s16.push(v)),
            (AudioBufferRef::U8(b), Layout::S16) => {
                each!(b, |v| self.s16.push((i16::from(v) - 128) << 8))
            }
            (AudioBufferRef::S24(b), Layout::S24) => each!(b, |v| self.s32.push(v.inner())),
            (AudioBufferRef::S32(b), Layout::S32) => each!(b, |v| self.s32.push(v)),
            (AudioBufferRef::S32(b), Layout::S16) => {
                let mut low = 0;
                each!(b, |v| {
                    low |= v & 0xFFFF;
                    self.s16.push((v >> 16) as i16)
                });
                exact(low)?;
            }
            (AudioBufferRef::S32(b), Layout::S24) => {
                let mut low = 0;
                each!(b, |v| {
                    low |= v & 0xFF;
                    self.s32.push(v >> 8)
                });
                exact(low)?;
            }
            (AudioBufferRef::F32(b), Layout::F32) => each!(b, |v| self.f32.push(v)),
            (AudioBufferRef::F64(b), Layout::F32) => each!(b, |v| self.f32.push(v as f32)),
            _ => {
                return Err(DecodeError::Unsupported(
                    "el decodificador entregó un tipo de muestra inesperado".into(),
                ));
            }
        }
        Ok(())
    }

    fn block(&self, layout: Layout, from: usize) -> SourceBlock<'_> {
        match layout {
            Layout::S16 => SourceBlock::S16(&self.s16[from..]),
            Layout::S24 => SourceBlock::S24In32(&self.s32[from..]),
            Layout::S32 => SourceBlock::S32(&self.s32[from..]),
            Layout::F32 => SourceBlock::F32(&self.f32[from..]),
        }
    }
}

fn exact(discarded_bits: i32) -> Result<(), DecodeError> {
    if discarded_bits == 0 {
        Ok(())
    } else {
        Err(DecodeError::Corrupt(
            "las muestras traen más bits de los que el archivo declara".into(),
        ))
    }
}

/// Profundidad declarada, tipo de entrega y si hay pérdida. Lo que no está en
/// la lista se rechaza.
fn describe_codec(p: &CodecParameters) -> Result<(SourceDepth, Layout, bool), DecodeError> {
    let unknown = || DecodeError::Unsupported("el archivo no dice su profundidad".into());
    let integer = |bits: u32| {
        let layout = match bits {
            1..=16 => Layout::S16,
            17..=24 => Layout::S24,
            25..=32 => Layout::S32,
            _ => return Err(unknown()),
        };
        Ok((SourceDepth::Integer(bits), layout, false))
    };
    // En PCM manda el contenedor para el tipo, y los bits válidos para la
    // profundidad (WAV extensible con 20 en 24, por ejemplo).
    let pcm = |layout: Layout, container: u32| {
        let bits = p.bits_per_sample.unwrap_or(container).min(container);
        Ok((SourceDepth::Integer(bits), layout, false))
    };
    match p.codec {
        CODEC_TYPE_PCM_U8 => pcm(Layout::S16, 8),
        CODEC_TYPE_PCM_S16LE | CODEC_TYPE_PCM_S16BE => pcm(Layout::S16, 16),
        CODEC_TYPE_PCM_S24LE | CODEC_TYPE_PCM_S24BE => pcm(Layout::S24, 24),
        CODEC_TYPE_PCM_S32LE | CODEC_TYPE_PCM_S32BE => pcm(Layout::S32, 32),
        // El de 64 se convierte a 32: lo declara `narrowed`.
        CODEC_TYPE_PCM_F32LE | CODEC_TYPE_PCM_F64LE => {
            Ok((SourceDepth::Float(32), Layout::F32, false))
        }
        // Con nombre, para que la pantalla diga qué no se admite.
        CODEC_TYPE_ADPCM_MS | CODEC_TYPE_ADPCM_IMA_WAV => {
            Err(DecodeError::Unsupported("ADPCM".into()))
        }
        CODEC_TYPE_PCM_ALAW => Err(DecodeError::Unsupported("A-law".into())),
        CODEC_TYPE_PCM_MULAW => Err(DecodeError::Unsupported("µ-law".into())),
        CODEC_TYPE_FLAC => integer(p.bits_per_sample.ok_or_else(unknown)?),
        // La profundidad de ALAC está en el sexto byte de su "magic cookie".
        CODEC_TYPE_ALAC => {
            let cookie = p.extra_data.as_deref().and_then(|c| c.get(5));
            integer(u32::from(*cookie.ok_or_else(unknown)?))
        }
        CODEC_TYPE_MP3 | CODEC_TYPE_AAC | CODEC_TYPE_VORBIS => {
            Ok((SourceDepth::Float(32), Layout::F32, true))
        }
        other => Err(DecodeError::Unsupported(format!("códec {other}"))),
    }
}

fn is_dsd(path: &Path, head: &[u8]) -> bool {
    let by_name = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("dsf") || e.eq_ignore_ascii_case("dff"));
    by_name || head.starts_with(b"DSD ") || head.starts_with(b"FRM8")
}

pub struct TrackDecoder {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn Decoder>,
    track_id: u32,
    info: StreamInfo,
    layout: Layout,
    /// Marca de tiempo del contenedor por cuadro: (numerador, denominador).
    ticks: (u64, u64),
    buffers: Buffers,
    /// Cuadros del búfer que todavía no se entregaron, desde este.
    pending: Option<usize>,
    /// Cuadro que sigue al último decodificado.
    position: u64,
    bad_packets: u64,
    lost_frames: u64,
    finished: bool,
    /// Un salto fallido deja el lector en un punto desconocido.
    broken: Option<DecodeError>,
}

impl std::fmt::Debug for TrackDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TrackDecoder")
            .field("info", &self.info)
            .finish()
    }
}

impl TrackDecoder {
    /// Abre y decodifica el primer bloque: tasa y canales salen del audio y
    /// no de la cabecera, y un archivo que no decodifica falla acá.
    pub fn open(path: &Path) -> Result<Self, DecodeError> {
        let io = |e: std::io::Error| DecodeError::Open(e.to_string());
        let mut head = Vec::new();
        File::open(path)
            .map_err(io)?
            .take(4)
            .read_to_end(&mut head)
            .map_err(io)?;
        if is_dsd(path, &head) {
            return Err(DecodeError::Dsd);
        }
        let file = File::open(path).map_err(io)?;
        let source = MediaSourceStream::new(Box::new(file), Default::default());
        let mut hint = Hint::new();
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }
        let format = symphonia::default::get_probe()
            .format(
                &hint,
                source,
                &FormatOptions::default(),
                &MetadataOptions::default(),
            )
            .map_err(|e| DecodeError::Unsupported(e.to_string()))?
            .format;
        let track = format
            .tracks()
            .iter()
            .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
            .ok_or_else(|| DecodeError::Unsupported("no hay una pista de audio".into()))?;
        let params = track.codec_params.clone();
        let track_id = track.id;
        let (depth, layout, lossy) = describe_codec(&params)?;
        let decoder = symphonia::default::get_codecs()
            .make(&params, &DecoderOptions::default())
            .map_err(|e| DecodeError::Unsupported(e.to_string()))?;
        let mut this = Self {
            format,
            decoder,
            track_id,
            info: StreamInfo {
                rate: 0,
                channels: 0,
                depth,
                lossy,
                through_float: lossy,
                narrowed: params.codec == CODEC_TYPE_PCM_F64LE,
                total_frames: None,
            },
            layout,
            ticks: (1, 1),
            buffers: Buffers::default(),
            pending: None,
            position: 0,
            bad_packets: 0,
            lost_frames: 0,
            finished: false,
            broken: None,
        };
        if this.decode_next()?.is_none() {
            return Err(DecodeError::Corrupt(
                "no hay audio que se pueda decodificar".into(),
            ));
        }
        // Marcas de tiempo a cuadros. Sin base declarada ya son cuadros.
        if let Some(tb) = params.time_base {
            this.ticks = (
                u64::from(tb.numer) * u64::from(this.info.rate),
                u64::from(tb.denom),
            );
        }
        this.info.total_frames = params
            .n_frames
            .filter(|&n| n > 0)
            .map(|n| this.frames_at(n));
        Ok(this)
    }

    pub fn info(&self) -> &StreamInfo {
        &self.info
    }

    pub fn intent(&self) -> Intent {
        Intent {
            channels: self.info.channels,
            file_rate: self.info.rate,
            dsd_rate: None,
            depth: self.info.depth,
            lossy: self.info.lossy,
            narrowed: self.info.narrowed,
        }
    }

    /// Paquetes que no se pudieron decodificar y se saltearon.
    pub fn bad_packets(&self) -> u64 {
        self.bad_packets
    }

    /// Cuadros que faltan entre paquetes, según sus marcas de tiempo.
    pub fn lost_frames(&self) -> u64 {
        self.lost_frames
    }

    /// Cuadro donde empieza el próximo bloque. Un hueco por paquetes perdidos
    /// solo se conoce al decodificar lo que sigue: tras `next_block`, el
    /// bloque entregado termina acá.
    pub fn position(&self) -> u64 {
        match self.pending {
            Some(from) => {
                let samples = self.buffers.block(self.layout, 0).len();
                let held = samples / self.info.channels as usize;
                self.position - (held - from) as u64
            }
            None => self.position,
        }
    }

    fn frames_at(&self, ts: u64) -> u64 {
        let (num, den) = self.ticks;
        (u128::from(ts) * u128::from(num) / u128::from(den.max(1))) as u64
    }

    fn ticks_at(&self, frame: u64) -> u64 {
        let (num, den) = self.ticks;
        (u128::from(frame) * u128::from(den) / u128::from(num.max(1))) as u64
    }

    /// Deja el próximo paquete con audio en el búfer y dice cuántos cuadros
    /// trae. `None` es el fin.
    fn decode_next(&mut self) -> Result<Option<u64>, DecodeError> {
        let mut bad_in_a_row = 0;
        loop {
            let packet = match self.format.next_packet() {
                Ok(p) => p,
                // Así avisa Symphonia el fin; si fue antes de lo declarado lo
                // decide `next_block`.
                Err(Symphonia::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    return Ok(None);
                }
                Err(Symphonia::IoError(e)) => return Err(DecodeError::Open(e.to_string())),
                Err(e) => return Err(DecodeError::Corrupt(e.to_string())),
            };
            if packet.track_id() != self.track_id {
                continue;
            }
            let decoded = match self.decoder.decode(&packet) {
                Ok(d) => d,
                Err(Symphonia::DecodeError(e)) => {
                    self.bad_packets += 1;
                    bad_in_a_row += 1;
                    eprintln!("decode: paquete salteado: {e}");
                    if bad_in_a_row > MAX_BAD_IN_A_ROW {
                        return Err(DecodeError::Corrupt(e.to_string()));
                    }
                    continue;
                }
                Err(e) => return Err(DecodeError::Corrupt(e.to_string())),
            };
            let frames = decoded.frames() as u64;
            if frames == 0 {
                continue;
            }
            let rate = decoded.spec().rate;
            let channels = decoded.spec().channels.count() as u32;
            if rate == 0 || channels == 0 {
                return Err(DecodeError::Corrupt("tasa o canales en cero".into()));
            }
            let first = self.info.rate == 0;
            if first {
                (self.info.rate, self.info.channels) = (rate, channels);
            } else if (rate, channels) != (self.info.rate, self.info.channels) {
                return Err(DecodeError::FormatChanged);
            }
            self.buffers.fill(&decoded, self.layout)?;
            // En el primer paquete la base de tiempo todavía no está puesta.
            let start = if first {
                0
            } else {
                self.frames_at(packet.ts())
            };
            if !first && start > self.position {
                self.lost_frames += start - self.position;
                self.position = start;
            }
            self.position += frames;
            self.pending = Some(0);
            return Ok(Some(frames));
        }
    }

    /// El próximo bloque intercalado. `Ok(None)` es el fin limpio del archivo.
    pub fn next_block(&mut self) -> Result<Option<SourceBlock<'_>>, DecodeError> {
        if let Some(error) = &self.broken {
            return Err(error.clone());
        }
        if self.pending.is_none() {
            if !self.finished && self.decode_next()?.is_some() {
                // Quedó en `pending`.
            } else {
                self.finished = true;
                // En los códecs con pérdida el total puede ser estimado.
                return match self.info.total_frames {
                    Some(expected) if !self.info.lossy && self.position < expected => {
                        Err(DecodeError::Truncated {
                            expected,
                            got: self.position,
                        })
                    }
                    _ => Ok(None),
                };
            }
        }
        let from = self.pending.take().unwrap_or(0) * self.info.channels as usize;
        Ok(Some(self.buffers.block(self.layout, from)))
    }

    pub fn seek_time(&mut self, at: Duration) -> Result<Seeked, DecodeError> {
        self.seek((at.as_secs_f64() * f64::from(self.info.rate)) as u64)
    }

    /// Salta a un cuadro sin reabrir. El contenedor cae en el paquete que lo
    /// contiene, o antes; lo que sobra se decodifica y se tira.
    pub fn seek(&mut self, frame: u64) -> Result<Seeked, DecodeError> {
        if let Some(total) = self.info.total_frames
            && frame > total
        {
            return Err(DecodeError::SeekOutOfRange { frame, total });
        }
        let preroll = if self.info.lossy { LOSSY_PREROLL } else { 0 };
        let to = SeekTo::TimeStamp {
            ts: self.ticks_at(frame.saturating_sub(preroll)),
            track_id: self.track_id,
        };
        self.pending = None;
        self.finished = false;
        let landed = match self.format.seek(SeekMode::Accurate, to) {
            Ok(s) => self.frames_at(s.actual_ts),
            Err(e) => {
                // El total exacto no siempre es un destino que se pueda leer.
                if self.info.total_frames == Some(frame) {
                    self.broken = None;
                    self.finished = true;
                    self.position = frame;
                    return Ok(Seeked {
                        frame,
                        discarded: 0,
                    });
                }
                let error = DecodeError::Seek(e.to_string());
                self.broken = Some(error.clone());
                return Err(error);
            }
        };
        self.broken = None;
        self.decoder.reset();
        // La posición la fija la marca del primer paquete que salga.
        self.position = 0;
        let lost = self.lost_frames;
        let mut discarded = 0;
        loop {
            let Some(held) = self.decode_next()? else {
                // Sin más paquetes: el destino era el final.
                self.finished = true;
                if discarded == 0 {
                    self.position = landed;
                }
                return Ok(Seeked {
                    frame: self.position,
                    discarded,
                });
            };
            // Un salto no es audio perdido.
            self.lost_frames = lost;
            if self.position <= frame {
                discarded += held;
                self.pending = None;
                continue;
            }
            let start = self.position - held;
            let skip = frame.saturating_sub(start);
            discarded += skip;
            self.pending = Some(skip as usize);
            return Ok(Seeked {
                frame: start + skip,
                discarded,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct Temp(PathBuf);

    impl Temp {
        fn new(name: &str, bytes: &[u8]) -> Self {
            let path =
                std::env::temp_dir().join(format!("aurum-decode-{}-{name}", std::process::id()));
            std::fs::write(&path, bytes).unwrap();
            Self(path)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    const RATE: u32 = 44_100;

    /// WAV estéreo con `data` ya armada. `tag` 1 es PCM, 3 flotante, 6 A-law.
    fn wav(tag: u16, bits: u16, data: &[u8]) -> Vec<u8> {
        let align = 2 * bits / 8;
        let mut out = b"RIFF".to_vec();
        out.extend((36 + data.len() as u32).to_le_bytes());
        out.extend(b"WAVEfmt ");
        out.extend(16u32.to_le_bytes());
        out.extend(tag.to_le_bytes());
        out.extend(2u16.to_le_bytes());
        out.extend(RATE.to_le_bytes());
        out.extend((RATE * u32::from(align)).to_le_bytes());
        out.extend(align.to_le_bytes());
        out.extend(bits.to_le_bytes());
        out.extend(b"data");
        out.extend((data.len() as u32).to_le_bytes());
        out.extend(data);
        out
    }

    /// Muestras de `bits` bits que recorren todo el rango, extremos incluidos.
    fn samples(bits: u32, frames: usize) -> Vec<i32> {
        let max = (1i64 << (bits - 1)) - 1;
        (0..frames * 2)
            .map(|i| match i {
                0 => max as i32,
                1 => (-max - 1) as i32,
                _ => ((i as i64 * 7_919_113) % (2 * max) - max) as i32,
            })
            .collect()
    }

    fn pcm_bytes(samples: &[i32], bits: u16) -> Vec<u8> {
        let width = usize::from(bits / 8);
        samples
            .iter()
            .flat_map(|v| v.to_le_bytes()[..width].to_vec())
            .collect()
    }

    fn crc(data: &[u8], poly: u32, width: u32) -> u32 {
        let top = 1 << (width - 1);
        data.iter().fold(0, |mut c, &b| {
            c ^= u32::from(b) << (width - 8);
            for _ in 0..8 {
                c = if c & top != 0 {
                    (c << 1) ^ poly
                } else {
                    c << 1
                };
            }
            c & ((1u32 << width) - 1)
        })
    }

    const BLOCK: usize = 4_096;

    /// FLAC estéreo con subtramas "verbatim": sin comprimir, pero válido.
    fn flac(bits: u16, samples: &[i32]) -> Vec<u8> {
        let frames = samples.len() / 2;
        let mut out = b"fLaC".to_vec();
        out.extend([0x80, 0, 0, 34]);
        out.extend((BLOCK as u16).to_be_bytes());
        out.extend((BLOCK as u16).to_be_bytes());
        out.extend([0; 6]);
        let packed: u64 =
            (u64::from(RATE) << 44) | (1 << 41) | (u64::from(bits - 1) << 36) | frames as u64;
        out.extend(packed.to_be_bytes());
        out.extend([0; 16]);
        for (number, block) in samples.chunks(BLOCK * 2).enumerate() {
            let mut frame = vec![0xFF, 0xF8, 0x70];
            let size = if bits == 16 { 0b100 } else { 0b110 };
            frame.push(0x10 | (size << 1));
            frame.push(number as u8);
            frame.extend((block.len() as u16 / 2 - 1).to_be_bytes());
            frame.push(crc(&frame, 0x07, 8) as u8);
            for channel in 0..2 {
                frame.push(0x02);
                for v in block.iter().skip(channel).step_by(2) {
                    let width = usize::from(bits / 8);
                    frame.extend(&v.to_be_bytes()[4 - width..]);
                }
            }
            let tail = crc(&frame, 0x8005, 16) as u16;
            frame.extend(tail.to_be_bytes());
            out.extend(frame);
        }
        out
    }

    /// Todo lo que queda, como enteros en la escala del bloque.
    fn read_all(d: &mut TrackDecoder) -> Vec<i32> {
        let mut out = Vec::new();
        while let Some(block) = d.next_block().unwrap() {
            match block {
                SourceBlock::S16(s) => out.extend(s.iter().map(|&v| i32::from(v))),
                SourceBlock::S24In32(s) | SourceBlock::S32(s) => out.extend_from_slice(s),
                SourceBlock::F32(s) => out.extend(s.iter().map(|&v| v.to_bits() as i32)),
            }
        }
        out
    }

    fn round_trip(name: &str, bytes: Vec<u8>, bits: u32, expected: &[i32]) {
        let file = Temp::new(name, &bytes);
        let mut d = TrackDecoder::open(&file.0).unwrap();
        let info = *d.info();
        assert_eq!((info.rate, info.channels), (RATE, 2));
        assert_eq!(info.depth, SourceDepth::Integer(bits));
        assert!(!info.lossy && !info.through_float);
        assert_eq!(info.total_frames, Some(expected.len() as u64 / 2));
        assert_eq!(read_all(&mut d), expected);
        assert_eq!((d.bad_packets(), d.lost_frames()), (0, 0));
    }

    #[test]
    fn wav_16_is_exact_sample_by_sample() {
        let s = samples(16, 5_000);
        round_trip("16.wav", wav(1, 16, &pcm_bytes(&s, 16)), 16, &s);
        let file = Temp::new("16t.wav", &wav(1, 16, &pcm_bytes(&s, 16)));
        let mut d = TrackDecoder::open(&file.0).unwrap();
        assert!(matches!(d.next_block().unwrap(), Some(SourceBlock::S16(_))));
        assert_eq!(d.intent().depth, SourceDepth::Integer(16));
        let secs = d.info().duration().unwrap().as_secs_f64();
        assert!((secs - 5_000.0 / f64::from(RATE)).abs() < 1e-6);
    }

    #[test]
    fn wav_24_is_exact_sample_by_sample() {
        let s = samples(24, 5_000);
        round_trip("24.wav", wav(1, 24, &pcm_bytes(&s, 24)), 24, &s);
        let file = Temp::new("24t.wav", &wav(1, 24, &pcm_bytes(&s, 24)));
        let mut d = TrackDecoder::open(&file.0).unwrap();
        assert!(matches!(
            d.next_block().unwrap(),
            Some(SourceBlock::S24In32(_))
        ));
    }

    #[test]
    fn wav_32_and_float_keep_their_own_type() {
        let s = samples(32, 100);
        round_trip("32.wav", wav(1, 32, &pcm_bytes(&s, 32)), 32, &s);
        let floats = [0.5f32, -1.0, 0.25, 1.0e-7];
        let data: Vec<u8> = floats.iter().flat_map(|v| v.to_le_bytes()).collect();
        let file = Temp::new("f.wav", &wav(3, 32, &data));
        let mut d = TrackDecoder::open(&file.0).unwrap();
        assert_eq!(d.info().depth, SourceDepth::Float(32));
        // Flotante de origen: no es una conversión del decodificador.
        assert!(!d.info().through_float);
        match d.next_block().unwrap() {
            Some(SourceBlock::F32(got)) => assert_eq!(got, floats),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn wav_f64_is_converted_and_flagged() {
        let doubles = [0.5f64, -1.0, 0.25, 0.1];
        let data: Vec<u8> = doubles.iter().flat_map(|v| v.to_le_bytes()).collect();
        let file = Temp::new("f64.wav", &wav(3, 64, &data));
        let mut d = TrackDecoder::open(&file.0).unwrap();
        assert!(d.info().narrowed && d.intent().narrowed);
        assert_eq!(d.info().depth, SourceDepth::Float(32));
        match d.next_block().unwrap() {
            Some(SourceBlock::F32(got)) => assert_eq!(got, doubles.map(|v| v as f32)),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn unsupported_wav_variants_are_named_in_both_languages() {
        // Etiqueta WAV, bits y nombre: A-law y µ-law.
        for (tag, name) in [(6u16, "A-law"), (7, "µ-law")] {
            // Symphonia pide el `fmt ` de 18 bytes, con la extensión vacía.
            let mut bytes = wav(tag, 8, &[0; 64]);
            bytes[4] += 2;
            bytes[16] = 18;
            bytes.splice(36..36, [0, 0]);
            let file = Temp::new(&format!("{tag}.wav"), &bytes);
            let error = TrackDecoder::open(&file.0).unwrap_err();
            assert_eq!(
                error.describe(Lang::Es),
                format!("formato no admitido: {name}")
            );
            assert_eq!(
                error.describe(Lang::En),
                format!("unsupported format: {name}")
            );
        }
        // IMA ADPCM necesita la extensión de `fmt ` con muestras por bloque.
        let mut adpcm = b"RIFF".to_vec();
        adpcm.extend((40u32 + 1_024).to_le_bytes());
        adpcm.extend(b"WAVEfmt ");
        adpcm.extend(20u32.to_le_bytes());
        for v in [0x11u16, 2] {
            adpcm.extend(v.to_le_bytes());
        }
        adpcm.extend(RATE.to_le_bytes());
        adpcm.extend((RATE * 512 / 505).to_le_bytes());
        for v in [512u16, 4, 2, 505] {
            adpcm.extend(v.to_le_bytes());
        }
        adpcm.extend(b"data");
        adpcm.extend(1_024u32.to_le_bytes());
        adpcm.extend([0; 1_024]);
        let file = Temp::new("adpcm.wav", &adpcm);
        let error = TrackDecoder::open(&file.0).unwrap_err();
        assert_eq!(error.describe(Lang::Es), "formato no admitido: ADPCM");
        assert_eq!(error.describe(Lang::En), "unsupported format: ADPCM");
    }

    #[test]
    fn wav_8_is_delivered_as_s16() {
        let file = Temp::new("8.wav", &wav(1, 8, &[0, 128, 255, 129]));
        let mut d = TrackDecoder::open(&file.0).unwrap();
        assert_eq!(d.info().depth, SourceDepth::Integer(8));
        assert_eq!(read_all(&mut d), [-32_768, 0, 32_512, 256]);
    }

    #[test]
    fn flac_16_is_exact_sample_by_sample() {
        let s = samples(16, 10_000);
        round_trip("16.flac", flac(16, &s), 16, &s);
    }

    #[test]
    fn flac_24_is_exact_sample_by_sample() {
        let s = samples(24, 10_000);
        round_trip("24.flac", flac(24, &s), 24, &s);
    }

    /// Salta a varios puntos, también hacia atrás y después del fin.
    fn check_seeks(name: &str, bytes: Vec<u8>, s: &[i32]) {
        let file = Temp::new(name, &bytes);
        let mut d = TrackDecoder::open(&file.0).unwrap();
        read_all(&mut d);
        let mut discarded_any = false;
        for target in [5_000u64, 1, 9_999, 4_096, 0] {
            let seeked = d.seek(target).unwrap();
            assert_eq!(seeked.frame, target, "{name}");
            discarded_any |= seeked.discarded > 0;
            assert!(seeked.discarded <= target);
            assert_eq!(
                read_all(&mut d),
                &s[target as usize * 2..],
                "{name} {target}"
            );
        }
        assert!(discarded_any, "{name}");
        d.seek_time(Duration::from_millis(100)).unwrap();
        assert_eq!(read_all(&mut d), &s[4_410 * 2..]);
        assert_eq!(d.lost_frames(), 0);
    }

    #[test]
    fn wav_seek_lands_on_the_exact_frame() {
        let s = samples(24, 10_000);
        check_seeks("seek.wav", wav(1, 24, &pcm_bytes(&s, 24)), &s);
    }

    #[test]
    fn flac_seek_lands_on_the_exact_frame() {
        let s = samples(16, 10_000);
        check_seeks("seek.flac", flac(16, &s), &s);
    }

    #[test]
    fn seek_to_the_end_or_past_it() {
        let s = samples(16, 1_000);
        let file = Temp::new("end.wav", &wav(1, 16, &pcm_bytes(&s, 16)));
        let mut d = TrackDecoder::open(&file.0).unwrap();
        d.seek(1_000).unwrap();
        assert!(d.next_block().unwrap().is_none());
        let past = d.seek(1_001).unwrap_err();
        assert_eq!(
            past,
            DecodeError::SeekOutOfRange {
                frame: 1_001,
                total: 1_000
            }
        );
        // Un destino rechazado no estropea el decodificador.
        d.seek(999).unwrap();
        assert_eq!(read_all(&mut d), &s[1_998..]);
    }

    #[test]
    fn end_of_file_is_clean_and_stays() {
        let s = samples(16, 100);
        let file = Temp::new("eof.wav", &wav(1, 16, &pcm_bytes(&s, 16)));
        let mut d = TrackDecoder::open(&file.0).unwrap();
        assert_eq!(read_all(&mut d).len(), 200);
        for _ in 0..3 {
            assert!(d.next_block().unwrap().is_none());
        }
    }

    #[test]
    fn a_missing_file_is_a_declared_error() {
        let error = TrackDecoder::open(Path::new("/no/existe.flac")).unwrap_err();
        assert!(matches!(error, DecodeError::Open(_)), "{error:?}");
        assert!(error.describe(Lang::Es).starts_with("no se pudo abrir"));
        assert!(error.describe(Lang::En).starts_with("the file could not"));
    }

    #[test]
    fn garbage_and_broken_headers_are_errors() {
        let header_only = wav(1, 16, &[])[..20].to_vec();
        for (name, bytes) in [
            ("empty.wav", Vec::new()),
            ("text.flac", b"esto no es audio".repeat(100)),
            ("header.wav", header_only),
            ("nodata.wav", wav(1, 16, &[])),
        ] {
            let file = Temp::new(name, &bytes);
            assert!(TrackDecoder::open(&file.0).is_err(), "{name}");
        }
    }

    #[test]
    fn dsd_is_refused_by_name_and_by_content() {
        for (name, bytes) in [
            ("a.dsf", b"cualquier cosa".to_vec()),
            ("b.DFF", Vec::new()),
            ("c.wav", b"DSD \x1c\0\0\0".to_vec()),
            ("d.flac", b"FRM8\0\0\0\0".to_vec()),
        ] {
            let file = Temp::new(name, &bytes);
            let error = TrackDecoder::open(&file.0).unwrap_err();
            assert_eq!(error, DecodeError::Dsd, "{name}");
        }
    }

    #[test]
    fn a_truncated_file_is_not_a_clean_end() {
        let s = samples(16, 5_000);
        let mut bytes = wav(1, 16, &pcm_bytes(&s, 16));
        bytes.truncate(bytes.len() - 4_000);
        let file = Temp::new("cut.wav", &bytes);
        let mut d = TrackDecoder::open(&file.0).unwrap();
        let mut got = 0;
        let error = loop {
            match d.next_block() {
                Ok(Some(block)) => got += block.len() / 2,
                Ok(None) => panic!("fin limpio en un archivo cortado"),
                Err(e) => break e,
            }
        };
        assert_eq!(
            error,
            DecodeError::Truncated {
                expected: 5_000,
                got: got as u64
            }
        );
    }

    #[test]
    fn a_damaged_flac_frame_is_counted_and_playback_goes_on() {
        let s = samples(16, BLOCK * 4);
        let mut bytes = flac(16, &s);
        // Un byte en medio de la segunda trama.
        let frame = (bytes.len() - 42) / 4;
        bytes[42 + frame + frame / 2] ^= 0xFF;
        let file = Temp::new("damaged.flac", &bytes);
        let mut d = TrackDecoder::open(&file.0).unwrap();
        let got = read_all(&mut d);
        assert!(d.bad_packets() + d.lost_frames() > 0);
        // Sigue hasta el final, sin relleno.
        assert!(got.len() < s.len());
        assert_eq!(&got[..BLOCK * 2], &s[..BLOCK * 2]);
        assert_eq!(&got[got.len() - BLOCK * 2..], &s[BLOCK * 6..]);
    }

    /// Cuadros del próximo bloque estéreo.
    fn next_frames(d: &mut TrackDecoder) -> u64 {
        d.next_block().unwrap().map_or(0, |b| b.len() as u64 / 2)
    }

    #[test]
    fn position_follows_what_was_delivered() {
        let s = samples(16, 10_000);
        let file = Temp::new("pos.wav", &wav(1, 16, &pcm_bytes(&s, 16)));
        let mut d = TrackDecoder::open(&file.0).unwrap();
        // El primer bloque ya está decodificado, pero sin entregar.
        assert_eq!(d.position(), 0);
        let first = next_frames(&mut d);
        assert_eq!(d.position(), first);
        let second = next_frames(&mut d);
        assert_eq!(d.position(), first + second);
    }

    #[test]
    fn position_after_a_seek_is_the_target() {
        let s = samples(16, 10_000);
        let file = Temp::new("pos.flac", &flac(16, &s));
        let mut d = TrackDecoder::open(&file.0).unwrap();
        for target in [4_097u64, 1, 9_999, 0] {
            d.seek(target).unwrap();
            assert_eq!(d.position(), target);
            let got = next_frames(&mut d);
            assert_eq!(d.position(), target + got);
        }
        d.seek(10_000).unwrap();
        assert_eq!(d.position(), 10_000);
    }

    #[test]
    fn position_accounts_for_lost_packets() {
        let s = samples(16, BLOCK * 4);
        let mut bytes = flac(16, &s);
        let frame = (bytes.len() - 42) / 4;
        bytes[42 + frame + frame / 2] ^= 0xFF;
        let file = Temp::new("pos-damaged.flac", &bytes);
        let mut d = TrackDecoder::open(&file.0).unwrap();
        let (mut end, mut gap) = (0, false);
        loop {
            let block: Vec<i32> = match d.next_block().unwrap() {
                Some(SourceBlock::S16(b)) => b.iter().map(|&v| i32::from(v)).collect(),
                Some(other) => panic!("{other:?}"),
                None => break,
            };
            let start = d.position() - block.len() as u64 / 2;
            assert!(start >= end);
            gap |= start > end;
            // Las muestras son las del cuadro que `position` dice.
            assert_eq!(block, s[start as usize * 2..d.position() as usize * 2]);
            end = d.position();
        }
        assert!(gap);
        assert_eq!(end, BLOCK as u64 * 4);
    }

    #[test]
    fn a_codec_outside_the_list_is_refused() {
        let file = Temp::new("alaw.wav", &wav(6, 8, &[0x55; 64]));
        let error = TrackDecoder::open(&file.0).unwrap_err();
        assert!(matches!(error, DecodeError::Unsupported(_)), "{error:?}");
    }
}
