// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (C) 2026 Orozco Sergio Sebastián — https://github.com/SSOROZCO/AURUM
// Parte de AURUM. Hecho en Mendoza, Argentina. Mate, los Andes y buen oído.
use std::convert::TryInto;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

#[derive(Debug, Clone)]
pub struct DsdInfo {
    pub sample_rate: usize,
    pub channels: usize,
    pub block_size: usize,
    pub sample_count: u64,
    pub duration_secs: f64,
    pub out_sample_rate: usize,
    pub data_offset: u64,
    pub is_dff: bool,
    /// Si en cada byte el bit más antiguo es el más significativo. DFF
    /// siempre; DSF lo declara en la cabecera.
    pub msb_first: bool,
}

pub fn parse_dsd_header(path: &Path) -> std::io::Result<DsdInfo> {
    let mut f = File::open(path)?;
    let mut hdr = [0u8; 92];
    f.read_exact(&mut hdr)?;
    if &hdr[0..4] == b"FRM8" {
        return parse_dff_header(&mut f);
    }
    if &hdr[0..4] != b"DSD " {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "no es DSF ni DFF",
        ));
    }
    let channels = u32::from_le_bytes(hdr[52..56].try_into().unwrap()) as usize;
    let sr = u32::from_le_bytes(hdr[56..60].try_into().unwrap()) as usize;
    // Bits por muestra del chunk `fmt `: 1 es LSB primero, 8 es MSB primero.
    let msb_first = match u32::from_le_bytes(hdr[60..64].try_into().unwrap()) {
        1 => false,
        8 => true,
        _ => {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "DSF con orden de bits desconocido",
            ));
        }
    };
    let sample_count = u64::from_le_bytes(hdr[64..72].try_into().unwrap());
    let block = u32::from_le_bytes(hdr[72..76].try_into().unwrap()) as usize;
    Ok(DsdInfo {
        sample_rate: sr,
        channels,
        block_size: block,
        sample_count,
        duration_secs: sample_count as f64 / sr as f64,
        out_sample_rate: 48000, // AURUM: DSD sale a 48kHz para el Player, nunca a 176.4kHz
        data_offset: 92,
        is_dff: false,
        msb_first,
    })
}

/// DFF (DSDIFF): chunks big-endian FRM8 / PROP / FS / CHNL / CMPR / DSD.
/// Datos entrelazados por byte entre canales, bit mas significativo primero.
fn parse_dff_header(f: &mut File) -> std::io::Result<DsdInfo> {
    fn be_u64(b: &[u8]) -> u64 {
        u64::from_be_bytes(b.try_into().unwrap())
    }
    fn be_u32(b: &[u8]) -> u32 {
        u32::from_be_bytes(b.try_into().unwrap())
    }
    fn be_u16(b: &[u8]) -> u16 {
        u16::from_be_bytes(b.try_into().unwrap())
    }
    let mut sr = 0usize;
    let mut channels = 0usize;
    let mut data_offset = 0u64;
    let mut data_size = 0u64;
    f.seek(SeekFrom::Start(16))?; // FRM8 + tamano + "DSD "
    loop {
        let mut head = [0u8; 12];
        if f.read_exact(&mut head).is_err() {
            break;
        }
        let id = &head[0..4];
        let size = be_u64(&head[4..12]);
        let body = f.stream_position()?;
        if id == b"DSD " {
            data_offset = body;
            data_size = size;
            break;
        } else if id == b"PROP" {
            let mut typ = [0u8; 4];
            f.read_exact(&mut typ)?;
            let mut left = size.saturating_sub(4);
            while left >= 12 {
                let mut sh = [0u8; 12];
                f.read_exact(&mut sh)?;
                let ssize = be_u64(&sh[4..12]);
                let sbody = f.stream_position()?;
                match &sh[0..4] {
                    b"FS  " => {
                        let mut b = [0u8; 4];
                        f.read_exact(&mut b)?;
                        sr = be_u32(&b) as usize;
                    }
                    b"CHNL" => {
                        let mut b = [0u8; 2];
                        f.read_exact(&mut b)?;
                        channels = be_u16(&b) as usize;
                    }
                    b"CMPR" => {
                        let mut b = [0u8; 4];
                        f.read_exact(&mut b)?;
                        if &b != b"DSD " {
                            return Err(std::io::Error::new(
                                std::io::ErrorKind::InvalidData,
                                "DFF comprimido DST no soportado",
                            ));
                        }
                    }
                    _ => {}
                }
                let next = sbody + ssize + (ssize % 2);
                f.seek(SeekFrom::Start(next))?;
                left = left.saturating_sub(12 + ssize + (ssize % 2));
            }
        }
        f.seek(SeekFrom::Start(body + size + (size % 2)))?;
    }
    if sr == 0 || channels == 0 || data_offset == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "DFF incompleto",
        ));
    }
    let sample_count = data_size / channels as u64 * 8;
    Ok(DsdInfo {
        sample_rate: sr,
        channels,
        block_size: 4096,
        sample_count,
        duration_secs: sample_count as f64 / sr as f64,
        out_sample_rate: 48000,
        data_offset,
        is_dff: true,
        msb_first: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(tag: &str, bytes: &[u8]) -> std::io::Result<DsdInfo> {
        let path = std::env::temp_dir().join(format!("aurum-bits-{}-{tag}", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        let info = parse_dsd_header(&path);
        std::fs::remove_file(&path).unwrap();
        info
    }

    fn dsf(bits: u32) -> Vec<u8> {
        let mut h = vec![0u8; 92];
        h[0..4].copy_from_slice(b"DSD ");
        h[52..56].copy_from_slice(&2u32.to_le_bytes());
        h[56..60].copy_from_slice(&2_822_400u32.to_le_bytes());
        h[60..64].copy_from_slice(&bits.to_le_bytes());
        h[72..76].copy_from_slice(&4096u32.to_le_bytes());
        h
    }

    fn write_temp(tag: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("aurum-read-{}-{tag}", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn the_dsf_reader_splits_blocks_and_stops_at_sample_count() {
        let mut file = dsf(1);
        file[64..72].copy_from_slice(&48u64.to_le_bytes()); // 6 bytes por canal
        file[72..76].copy_from_slice(&4u32.to_le_bytes());
        file.extend([1, 2, 3, 4, 11, 12, 13, 14, 5, 6, 0, 0, 15, 16, 0, 0]);
        let path = write_temp("r.dsf", &file);
        let mut r = DsdReader::open(&path).unwrap();
        assert_eq!(r.len(), 6);
        assert_eq!(r.read(3).unwrap(), [[1, 2, 3], [11, 12, 13]]);
        assert_eq!(r.read(100).unwrap(), [[4, 5, 6], [14, 15, 16]]);
        assert!(r.read(100).unwrap().iter().all(Vec::is_empty));
        r.seek(4);
        assert_eq!(r.read(2).unwrap(), [[5, 6], [15, 16]]);
        // Truncado: se dice.
        std::fs::write(&path, &file[..100]).unwrap();
        r.seek(0);
        assert!(r.read(6).is_err());
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn the_dff_reader_splits_interleaved_bytes() {
        let mut file = b"FRM8".to_vec();
        file.extend(100u64.to_be_bytes());
        file.extend(b"DSD PROP");
        file.extend(34u64.to_be_bytes());
        file.extend(b"SND FS  ");
        file.extend(4u64.to_be_bytes());
        file.extend(2_822_400u32.to_be_bytes());
        file.extend(b"CHNL");
        file.extend(2u64.to_be_bytes());
        file.extend(2u16.to_be_bytes());
        file.extend(b"DSD ");
        file.extend(32u64.to_be_bytes());
        file.extend((0..32u8).collect::<Vec<_>>());
        let path = write_temp("r.dff", &file);
        let mut r = DsdReader::open(&path).unwrap();
        assert_eq!(r.len(), 16);
        r.seek(14);
        assert_eq!(r.read(4).unwrap(), [[28, 30], [29, 31]]);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn dsf_declares_its_bit_order() {
        assert!(!parse("lsb.dsf", &dsf(1)).unwrap().msb_first);
        assert!(parse("msb.dsf", &dsf(8)).unwrap().msb_first);
        assert!(parse("raro.dsf", &dsf(0)).is_err());
    }

    #[test]
    fn dff_is_msb_first() {
        fn chunk(id: &[u8], body: &[u8]) -> Vec<u8> {
            let mut c = id.to_vec();
            c.extend((body.len() as u64).to_be_bytes());
            c.extend(body);
            c
        }
        let mut prop = b"SND ".to_vec();
        prop.extend(chunk(b"FS  ", &2_822_400u32.to_be_bytes()));
        prop.extend(chunk(b"CHNL", &2u16.to_be_bytes()));
        let mut file = chunk(b"FRM8", b"DSD ");
        file.extend(chunk(b"PROP", &prop));
        file.extend(chunk(b"DSD ", &[0x55; 64]));
        assert!(parse("x.dff", &file).unwrap().msb_first);
    }

    #[test]
    fn parse_duran_dsd128() {
        let p = std::env::var("DSF_TEST").unwrap_or_else(|_| "/tmp/no-existe.dsf".to_string());
        if !std::path::Path::new(&p).exists() {
            println!("saltando test, poné DSF_TEST=/ruta/al/dsf");
            return;
        }
        let info = parse_dsd_header(std::path::Path::new(&p)).unwrap();
        assert_eq!(info.sample_rate, 5644800);
        assert_eq!(info.channels, 2);
        assert_eq!(info.out_sample_rate, 48000);
        println!("OK header: {:?}", info);
    }
}

/// Los bytes DSD de cada canal, separados y cortados en `sample_count`: el
/// relleno con ceros del último bloque DSF nunca sale.
#[allow(dead_code)] // los binarios de `src/bin` que incluyen este archivo no lo usan
pub struct DsdReader {
    file: File,
    info: DsdInfo,
    /// Byte por canal donde sigue la lectura.
    at: u64,
}

#[allow(dead_code)]
impl DsdReader {
    pub fn open(path: &Path) -> std::io::Result<Self> {
        let info = parse_dsd_header(path)?;
        if info.channels == 0 || (!info.is_dff && info.block_size == 0) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "cabecera DSD sin canales o bloque",
            ));
        }
        Ok(Self {
            file: File::open(path)?,
            info,
            at: 0,
        })
    }

    pub fn msb_first(&self) -> bool {
        self.info.msb_first
    }

    /// Bytes enteros por canal. Menos de 8 bits sueltos al final no salen.
    pub fn len(&self) -> u64 {
        self.info.sample_count / 8
    }

    pub fn seek(&mut self, byte: u64) {
        self.at = byte.min(self.len());
    }

    /// Hasta `max` bytes por canal; vacíos al final. Un archivo más corto que
    /// lo que declara es un error, no un final.
    pub fn read(&mut self, max: usize) -> std::io::Result<Vec<Vec<u8>>> {
        let channels = self.info.channels;
        let count = (max as u64).min(self.len() - self.at) as usize;
        let mut out = vec![Vec::with_capacity(count); channels];
        if self.info.is_dff {
            let mut data = vec![0u8; count * channels];
            self.file.seek(SeekFrom::Start(
                self.info.data_offset + self.at * channels as u64,
            ))?;
            self.file.read_exact(&mut data)?;
            for frame in data.chunks_exact(channels) {
                for (channel, &byte) in out.iter_mut().zip(frame) {
                    channel.push(byte);
                }
            }
        } else {
            // DSF: un bloque entero por canal, uno detrás del otro.
            let block = self.info.block_size as u64;
            let mut done = 0;
            while done < count {
                let pos = self.at + done as u64;
                let take = ((block - pos % block) as usize).min(count - done);
                for (index, channel) in out.iter_mut().enumerate() {
                    let offset = self.info.data_offset
                        + (pos / block) * block * channels as u64
                        + index as u64 * block
                        + pos % block;
                    let start = channel.len();
                    channel.resize(start + take, 0);
                    self.file.seek(SeekFrom::Start(offset))?;
                    self.file.read_exact(&mut channel[start..])?;
                }
                done += take;
            }
        }
        self.at += count as u64;
        Ok(out)
    }
}

use std::collections::VecDeque;

#[path = "criba.rs"]
mod criba;
use criba::Criba;

/// Streaming DSD con CRIBA: decodifica de a pedacitos mientras suena.
/// Salida PCM estereo a 48 kHz (quien lo use convierte a la tasa del dispositivo).
pub struct DsdStream {
    file: File,
    info: DsdInfo,
    criba_l: Criba,
    criba_r: Criba,
    proto: Criba,
    block_buf: Vec<u8>,
    block_len: usize,
    block_pos: usize,
    bytes_left: u64, // bytes DSD que faltan por canal
    pending: VecDeque<f32>,
    finished: bool,
    samples_played: usize,
    total_samples: usize,
    fade_in: usize,  // muestras entrelazadas (15 ms)
    fade_out: usize, // muestras entrelazadas (25 ms)
    seek_fade: usize,
}

impl DsdStream {
    pub fn open(path: &Path, out_rate: u32) -> std::io::Result<Self> {
        let mut info = parse_dsd_header(path)?;
        let bad = |m: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, m.to_string());
        if info.channels != 2 {
            return Err(bad("CRIBA: solo DSD estereo"));
        }
        let ratio = info.sample_rate / 176400;
        if info.sample_rate % 176400 != 0 || ratio % 8 != 0 {
            return Err(bad("CRIBA: tasa DSD no soportada (solo familia 44.1 kHz)"));
        }
        let hi = out_rate >= 88200;
        info.out_sample_rate = if hi { 88200 } else { 48000 };
        let mut file = File::open(path)?;
        file.seek(SeekFrom::Start(info.data_offset))?;
        let block_buf = vec![
            0u8;
            if info.is_dff {
                8192
            } else {
                info.block_size * 2
            }
        ];
        let total_samples = (info.duration_secs * info.out_sample_rate as f64) as usize * 2;
        let fade_in = info.out_sample_rate as usize * 30 / 1000;
        let fade_out = info.out_sample_rate as usize * 50 / 1000;
        let proto = if hi {
            Criba::new_hi(info.sample_rate, info.msb_first)
        } else {
            Criba::new(info.sample_rate, info.msb_first)
        };
        // DSF: forzar lectura del primer bloque (nada de ceros iniciales)
        let block_pos = if info.is_dff { 0 } else { info.block_size };
        Ok(Self {
            criba_l: proto.clone(),
            criba_r: proto.clone(),
            proto,
            bytes_left: info.sample_count / 8,
            file,
            info,
            block_buf,
            block_len: 0,
            block_pos,
            pending: VecDeque::new(),
            finished: false,
            samples_played: 0,
            total_samples,
            fade_in,
            fade_out,
            seek_fade: 0,
        })
    }

    fn read_block(&mut self) -> bool {
        let mut n = 0;
        while n < self.block_buf.len() {
            match self.file.read(&mut self.block_buf[n..]) {
                Ok(0) | Err(_) => break,
                Ok(k) => n += k,
            }
        }
        if n == 0 {
            self.finished = true;
            return false;
        }
        self.block_len = n;
        self.block_pos = 0;
        true
    }

    /// Alimenta bytes a CRIBA hasta producir un par estereo.
    fn fill_one_pair(&mut self) -> bool {
        loop {
            if self.bytes_left == 0 {
                self.finished = true;
                return false;
            }
            let (b_l, b_r) = if self.info.is_dff {
                if self.block_pos + 1 >= self.block_len {
                    if !self.read_block() {
                        return false;
                    }
                    if self.block_len < 2 {
                        self.finished = true;
                        return false;
                    }
                }
                let pair = (
                    self.block_buf[self.block_pos],
                    self.block_buf[self.block_pos + 1],
                );
                self.block_pos += 2;
                pair
            } else {
                let bs = self.info.block_size;
                if self.block_pos >= bs {
                    if !self.read_block() {
                        return false;
                    }
                }
                if self.block_pos + bs >= self.block_len {
                    self.finished = true;
                    return false;
                }
                let pair = (
                    self.block_buf[self.block_pos],
                    self.block_buf[self.block_pos + bs],
                );
                self.block_pos += 1;
                pair
            };
            self.bytes_left -= 1;
            let l = self.criba_l.push_byte(b_l);
            let r = self.criba_r.push_byte(b_r);
            if let (Some(l), Some(r)) = (l, r) {
                self.pending.push_back(l.clamp(-1.0, 1.0));
                self.pending.push_back(r.clamp(-1.0, 1.0));
                return true;
            }
        }
    }
}

impl Iterator for DsdStream {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        if self.pending.is_empty() && !self.finished {
            self.fill_one_pair();
        }
        let v = self.pending.pop_front()?;
        let mut gain = 1.0f32;
        if self.seek_fade > 0 {
            let total = self.info.out_sample_rate * 10 / 1000;
            gain = 1.0 - self.seek_fade as f32 / total as f32;
            self.seek_fade -= 1;
        } else if self.samples_played < self.fade_in {
            gain = self.samples_played as f32 / self.fade_in as f32;
        } else if self.total_samples > 0 {
            let remaining = self.total_samples.saturating_sub(self.samples_played);
            if remaining < self.fade_out {
                gain = remaining as f32 / self.fade_out as f32;
            }
        }
        self.samples_played += 1;
        Some(v * gain)
    }
}

impl DsdStream {
    /// Tasa del PCM que entrega CRIBA; siempre estéreo.
    pub fn sample_rate(&self) -> u32 {
        self.info.out_sample_rate as u32
    }

    pub fn total_duration(&self) -> std::time::Duration {
        std::time::Duration::from_secs_f64(self.info.duration_secs)
    }

    pub fn try_seek(&mut self, pos: std::time::Duration) -> std::io::Result<()> {
        let secs = pos.as_secs_f64().min(self.info.duration_secs);
        let byte = (secs * self.info.sample_rate as f64 / 8.0) as u64;
        let total_bytes = self.info.sample_count / 8;
        let byte = byte.min(total_bytes);
        let offset = if self.info.is_dff {
            self.info.data_offset + byte * 2
        } else {
            let bs = self.info.block_size as u64;
            self.info.data_offset + (byte / bs) * bs * 2
        };
        self.file.seek(SeekFrom::Start(offset))?;
        self.block_len = 0;
        if self.info.is_dff {
            self.block_pos = 0;
        } else {
            self.read_block();
            self.block_pos = (byte % self.info.block_size as u64) as usize;
        }
        self.bytes_left = total_bytes - byte;
        self.criba_l = self.proto.clone();
        self.criba_r = self.proto.clone();
        self.pending.clear();
        self.finished = false;
        self.samples_played =
            ((secs * self.info.out_sample_rate as f64) as usize * 2).max(self.fade_in);
        self.seek_fade = self.info.out_sample_rate * 10 / 1000;
        Ok(())
    }
}
