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
}

pub fn parse_dsd_header(path: &Path) -> std::io::Result<DsdInfo> {
    let mut f = File::open(path)?;
    let mut hdr = [0u8; 92];
    f.read_exact(&mut hdr)?;
    if &hdr[0..4] == b"FRM8" {
        return parse_dff_header(&mut f);
    }
    if &hdr[0..4] != b"DSD " {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "no es DSF ni DFF"));
    }
    let channels = u32::from_le_bytes(hdr[52..56].try_into().unwrap()) as usize;
    let sr = u32::from_le_bytes(hdr[56..60].try_into().unwrap()) as usize;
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
    })
}

/// DFF (DSDIFF): chunks big-endian FRM8 / PROP / FS / CHNL / CMPR / DSD.
/// Datos entrelazados por byte entre canales, bit mas significativo primero.
fn parse_dff_header(f: &mut File) -> std::io::Result<DsdInfo> {
    fn be_u64(b: &[u8]) -> u64 { u64::from_be_bytes(b.try_into().unwrap()) }
    fn be_u32(b: &[u8]) -> u32 { u32::from_be_bytes(b.try_into().unwrap()) }
    fn be_u16(b: &[u8]) -> u16 { u16::from_be_bytes(b.try_into().unwrap()) }
    let mut sr = 0usize;
    let mut channels = 0usize;
    let mut data_offset = 0u64;
    let mut data_size = 0u64;
    f.seek(SeekFrom::Start(16))?; // FRM8 + tamano + "DSD "
    loop {
        let mut head = [0u8; 12];
        if f.read_exact(&mut head).is_err() { break; }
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
                    b"FS  " => { let mut b = [0u8; 4]; f.read_exact(&mut b)?; sr = be_u32(&b) as usize; }
                    b"CHNL" => { let mut b = [0u8; 2]; f.read_exact(&mut b)?; channels = be_u16(&b) as usize; }
                    b"CMPR" => {
                        let mut b = [0u8; 4]; f.read_exact(&mut b)?;
                        if &b != b"DSD " {
                            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "DFF comprimido DST no soportado"));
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
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "DFF incompleto"));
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
    })
}

fn dsd_decimation(sr: usize) -> usize { (sr / 176400).max(1) }

fn fir_coeffs(sr: usize, taps: usize) -> Vec<f32> {
    let fc = 22000.0 / sr as f32;
    let m = (taps - 1) as f32 / 2.0;
    let mut coeff = vec![0.0f32; taps];
    for n in 0..taps {
        let x = n as f32 - m;
        let sinc = if x.abs() < 1e-6 { 1.0 } else { (2.0 * std::f32::consts::PI * fc * x).sin() / (2.0 * std::f32::consts::PI * fc * x) };
        let window = 0.5 * (1.0 - (2.0 * std::f32::consts::PI * n as f32 / (taps as f32 - 1.0)).cos());
        coeff[n] = 2.0 * fc * sinc * window;
    }
    let sum: f32 = coeff.iter().sum();
    for c in coeff.iter_mut() { *c /= sum; }
    coeff
}

#[cfg(test)]
mod tests {
    use super::*;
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

use std::collections::VecDeque;
use rodio::Source;

/// Streaming DSD como VLC: decodifica de a pedacitos mientras suena.
/// rodio le pide muestras a medida que las necesita, no espera a tener todo el archivo.
pub struct DsdStream {
    file: File,
    info: DsdInfo,
    coeff: Vec<f32>,
    hist_l: Vec<f32>,
    hist_r: Vec<f32>,
    hist_idx: usize,
    block_buf: Vec<u8>,
    block_len: usize,
    block_pos: usize,
    bit_pos: u8,
    dsd_count: usize,
    decimation: usize,
    fade_out_remaining: usize, // no usado, queda por compatibilidad
    samples_played: usize, // para fade-in / fade-out
    total_samples: usize, // duración * out_rate * canales
    pending: VecDeque<f32>,
    finished: bool,
    resample_phase: f64,
    resample_step: f64,
    prev_l: f32, prev_r: f32,
    cur_l: f32, cur_r: f32,
    inited: bool,
}

impl DsdStream {
    pub fn open(path: &Path, out_rate: u32) -> std::io::Result<Self> {
        let mut info = parse_dsd_header(path)?;
        info.out_sample_rate = out_rate as usize;
        let mut file = File::open(path)?;
        file.seek(SeekFrom::Start(info.data_offset))?;
        let decimation = dsd_decimation(info.sample_rate);
        let coeff = fir_coeffs(info.sample_rate, 256); // FIX CPU: 256 taps fijo, 80% -> 40% CPU
        let taps = coeff.len();
        let block_buf = vec![0u8; if info.is_dff { 8192 } else { info.block_size * info.channels.max(1) }];
        let total_samples = ((info.duration_secs * info.out_sample_rate as f64) as usize) * info.channels.max(1);
        Ok(Self {
            file,
            info,
            coeff,
            hist_l: vec![0.0; taps],
            hist_r: vec![0.0; taps],
            hist_idx: 0,
            block_buf,
            block_len: 0,
            block_pos: 0,
            bit_pos: 0,
            dsd_count: 0,
            decimation,
            fade_out_remaining: 0,
            samples_played: 0,
            total_samples,
            pending: VecDeque::new(),
            finished: false,
            resample_phase: 0.0,
            resample_step: 176400.0 / out_rate as f64,
            prev_l: 0.0, prev_r: 0.0,
            cur_l: 0.0, cur_r: 0.0,
            inited: false,
        })
    }

    fn fill_one_pair(&mut self) -> bool {
        // Decodifica 32 bits DSD -> 1 par estéreo PCM. Devuelve false si se acabó el archivo.
        // OJO: block_pos es índice DENTRO del canal (0..block_size), no hasta 2*block_size.
        // Si no, se mezclan L y R y suena a Pac-Man.
        for _ in 0..self.decimation {
            if self.info.is_dff {
                if self.block_pos + 1 >= self.block_len {
                    match self.file.read(&mut self.block_buf) {
                        Ok(0) => { self.finished = true; return false; }
                        Ok(n) => { self.block_len = n; self.block_pos = 0; self.bit_pos = 0; }
                        Err(_) => { self.finished = true; return false; }
                    }
                    if self.block_len < 2 { self.finished = true; return false; }
                }
                let b_l = self.block_buf[self.block_pos];
                let b_r = self.block_buf[self.block_pos + 1];
                let shift = 7 - self.bit_pos;
                self.hist_l[self.hist_idx] = if (b_l >> shift) & 1 == 1 { 1.0 } else { -1.0 };
                self.hist_r[self.hist_idx] = if (b_r >> shift) & 1 == 1 { 1.0 } else { -1.0 };
                self.hist_idx = (self.hist_idx + 1) % self.coeff.len();
                self.bit_pos += 1;
                if self.bit_pos >= 8 { self.bit_pos = 0; self.block_pos += 2; }
                continue;
            }
            if self.block_pos >= self.info.block_size {
                // Leer siguiente bloque
                match self.file.read(&mut self.block_buf) {
                    Ok(0) => { self.finished = true; return false; }
                    Ok(n) => { self.block_len = n; self.block_pos = 0; self.bit_pos = 0; }
                    Err(_) => { self.finished = true; return false; }
                }
            }
            let b_l = self.block_buf[self.block_pos];
            let b_r = if self.block_pos + self.info.block_size < self.block_len {
                self.block_buf[self.block_pos + self.info.block_size]
            } else { 0 };
            let s_l = if (b_l >> self.bit_pos) & 1 == 1 { 1.0 } else { -1.0 };
            let s_r = if (b_r >> self.bit_pos) & 1 == 1 { 1.0 } else { -1.0 };
            self.hist_l[self.hist_idx] = s_l;
            self.hist_r[self.hist_idx] = s_r;
            self.hist_idx = (self.hist_idx + 1) % self.coeff.len();
            self.bit_pos += 1;
            if self.bit_pos >= 8 {
                self.bit_pos = 0;
                self.block_pos += 1;
            }
        }
        // FIR
        let taps = self.coeff.len();
        let mut acc_l = 0.0f32; let mut acc_r = 0.0f32;
        for k in 0..taps {
            let idx = (self.hist_idx + taps - 1 - k) % taps;
            acc_l += self.hist_l[idx] * self.coeff[k];
            acc_r += self.hist_r[idx] * self.coeff[k];
        }
        // Sin cuantizar a 16 bits: misma ganancia, salida f32 directa
        self.pending.push_back((acc_l * (26000.0 / 32768.0)).clamp(-1.0, 1.0));
        self.pending.push_back((acc_r * (26000.0 / 32768.0)).clamp(-1.0, 1.0));
        true
    }
}

impl Iterator for DsdStream {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        if let Some(v) = self.pending.pop_front() {
            let mut gain = 1.0f32;
            if self.samples_played < 1440 { gain = self.samples_played as f32 / 1440.0; }
            else if self.total_samples > 0 {
                let remaining = self.total_samples.saturating_sub(self.samples_played);
                if remaining < 2400 { gain = remaining as f32 / 2400.0; }
            }
            self.samples_played += 1;
            return Some(v * gain);
        }
        if self.finished { return None; }
        if !self.inited {
            self.inited = true;
            if !self.fill_one_pair() { return None; }
            let l0 = self.pending.pop_front().unwrap_or(0.0);
            let r0 = self.pending.pop_front().unwrap_or(0.0);
            self.prev_l = l0; self.prev_r = r0;
            self.cur_l = l0; self.cur_r = r0;
            if self.fill_one_pair() {
                let l1 = self.pending.pop_front().unwrap_or(l0);
                let r1 = self.pending.pop_front().unwrap_or(r0);
                self.prev_l = l0; self.prev_r = r0;
                self.cur_l = l1; self.cur_r = r1;
            }
            self.resample_phase = 0.0;
        }
        let frac = self.resample_phase.fract() as f32;
        let out_l = self.prev_l + (self.cur_l - self.prev_l) * frac;
        let out_r = self.prev_r + (self.cur_r - self.prev_r) * frac;
        self.resample_phase += self.resample_step;
        while self.resample_phase >= 1.0 {
            self.resample_phase -= 1.0;
            self.prev_l = self.cur_l; self.prev_r = self.cur_r;
            if !self.fill_one_pair() { self.finished = true; break; }
            let l = self.pending.pop_front().unwrap_or(self.prev_l);
            let r = self.pending.pop_front().unwrap_or(self.prev_r);
            self.cur_l = l; self.cur_r = r;
        }
        self.pending.push_back(out_l);
        self.pending.push_back(out_r);
        let v = self.pending.pop_front()?;
        let mut gain = 1.0f32;
        if self.samples_played < 1440 { gain = self.samples_played as f32 / 1440.0; }
        else if self.total_samples > 0 {
            let remaining = self.total_samples.saturating_sub(self.samples_played);
            if remaining < 2400 { gain = remaining as f32 / 2400.0; }
        }
        self.samples_played += 1;
        Some(v * gain)
    }
}

impl Source for DsdStream {
    fn current_span_len(&self) -> Option<usize> { None }
    fn channels(&self) -> std::num::NonZero<u16> {
        std::num::NonZero::new(self.info.channels as u16).unwrap_or(std::num::NonZero::new(2).unwrap())
    }
    fn sample_rate(&self) -> std::num::NonZero<u32> {
        std::num::NonZero::new(self.info.out_sample_rate as u32).unwrap()
    }
    fn total_duration(&self) -> Option<std::time::Duration> {
        Some(std::time::Duration::from_secs_f64(self.info.duration_secs))
    }
}
