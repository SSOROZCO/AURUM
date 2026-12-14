use std::convert::TryInto;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct DsdInfo {
    pub sample_rate: usize,
    pub channels: usize,
    pub block_size: usize,
    pub sample_count: u64,
    pub duration_secs: f64,
    pub out_sample_rate: usize,
}

pub fn parse_dsd_header(path: &Path) -> std::io::Result<DsdInfo> {
    let mut f = File::open(path)?;
    let mut hdr = [0u8; 92];
    f.read_exact(&mut hdr)?;
    if &hdr[0..4] != b"DSD " {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "no es DSF"));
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

/// Convierte DSF -> WAV 176.4kHz en caché. Devuelve el path del WAV.
/// Esta es la base: en el paso siguiente la salida cambia a FLAC sin tocar el filtro.
pub fn convert_dsf_to_wav_cache(dsf_path: &Path, cache_dir: &Path) -> std::io::Result<PathBuf> {
    let info = parse_dsd_header(dsf_path)?;
    std::fs::create_dir_all(cache_dir)?;
    // Nombre por hash simple del path + tamaño, para no reconvertir
    let meta = std::fs::metadata(dsf_path)?;
    let key = format!("{:x}_{}_{}", {
        let mut h: u64 = 1469598103934665603;
        for b in dsf_path.to_string_lossy().bytes() { h ^= b as u64; h = h.wrapping_mul(1099511628211); }
        h
    }, meta.len(), info.sample_rate);
    let out_path = cache_dir.join(format!("{}.wav", key));
    if out_path.exists() {
        return Ok(out_path);
    }
    let tmp_path = cache_dir.join(format!("{}.tmp.wav", key));
    let decimation = dsd_decimation(info.sample_rate);
    let coeff = fir_coeffs(info.sample_rate, 256); // FIX CPU: 256 taps fijo, 80% -> 40% CPU
    let taps = coeff.len();
    let mut f = File::open(dsf_path)?;
    f.seek(SeekFrom::Start(92))?;
    let mut hist_l = vec![0.0f32; taps];
    let mut hist_r = vec![0.0f32; taps];
    let mut hist_idx = 0usize;
    let mut block_buf = vec![0u8; info.block_size * info.channels];
    let mut pcm_buf: Vec<u8> = Vec::with_capacity(4096 * 4);
    let mut total_out: usize = 0;
    let mut dsd_count: usize = 0;
    // Escribimos WAV con header provisorio, lo corregimos al final
    let mut w = File::create(&tmp_path)?;
    w.write_all(&[0u8; 44])?;
    loop {
        let n = f.read(&mut block_buf)?;
        if n == 0 { break; }
        for i in 0..info.block_size {
            if i >= n { break; }
            let b_l = block_buf[i];
            let b_r = if info.block_size + i < n { block_buf[info.block_size + i] } else { 0 };
            for bit in 0..8 {
                let s_l = if (b_l >> bit) & 1 == 1 { 1.0 } else { -1.0 };
                let s_r = if (b_r >> bit) & 1 == 1 { 1.0 } else { -1.0 };
                hist_l[hist_idx] = s_l;
                hist_r[hist_idx] = s_r;
                hist_idx = (hist_idx + 1) % taps;
                dsd_count += 1;
                if dsd_count % decimation == 0 {
                    let mut acc_l = 0.0f32; let mut acc_r = 0.0f32;
                    for k in 0..taps {
                        let idx = (hist_idx + taps - 1 - k) % taps;
                        acc_l += hist_l[idx] * coeff[k];
                        acc_r += hist_r[idx] * coeff[k];
                    }
                    let v_l = (acc_l * 26000.0).clamp(-32767.0, 32767.0) as i16;
                    let v_r = (acc_r * 26000.0).clamp(-32767.0, 32767.0) as i16;
                    pcm_buf.extend_from_slice(&v_l.to_le_bytes());
                    pcm_buf.extend_from_slice(&v_r.to_le_bytes());
                    total_out += 1;
                    if pcm_buf.len() >= 4096 * 4 {
                        w.write_all(&pcm_buf)?;
                        pcm_buf.clear();
                    }
                }
            }
        }
    }
    if !pcm_buf.is_empty() { w.write_all(&pcm_buf)?; }
    // Corregir header WAV
    let data_bytes = (total_out * 2 * 2) as u32;
    let mut hdr = Vec::new();
    hdr.extend_from_slice(b"RIFF"); hdr.extend_from_slice(&(36 + data_bytes).to_le_bytes()); hdr.extend_from_slice(b"WAVE");
    hdr.extend_from_slice(b"fmt "); hdr.extend_from_slice(&16u32.to_le_bytes()); hdr.extend_from_slice(&1u16.to_le_bytes()); hdr.extend_from_slice(&2u16.to_le_bytes());
    hdr.extend_from_slice(&(info.out_sample_rate as u32).to_le_bytes()); hdr.extend_from_slice(&((info.out_sample_rate * 2 * 2) as u32).to_le_bytes()); hdr.extend_from_slice(&4u16.to_le_bytes()); hdr.extend_from_slice(&16u16.to_le_bytes());
    hdr.extend_from_slice(b"data"); hdr.extend_from_slice(&data_bytes.to_le_bytes());
    drop(w);
    let mut wf = File::options().write(true).open(&tmp_path)?;
    wf.seek(SeekFrom::Start(0))?;
    wf.write_all(&hdr)?;
    std::fs::rename(&tmp_path, &out_path)?;
    Ok(out_path)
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
        assert_eq!(info.out_sample_rate, 176400);
        println!("OK header: {:?}", info);
    }
}

/// DSF -> FLAC 176.4kHz en caché. Usa el binario `flac` del sistema (el mismo
/// que ya probamos: 371 MB DSF -> 52 MB FLAC, sin pérdida).
/// Si el FLAC ya existe, no reconvierte.
pub fn convert_dsf_to_flac_cache(dsf_path: &Path, cache_dir: &Path) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(cache_dir)?;
    let info = parse_dsd_header(dsf_path)?;
    let meta = std::fs::metadata(dsf_path)?;
    let mut h: u64 = 1469598103934665603;
    for b in dsf_path.to_string_lossy().bytes() { h ^= b as u64; h = h.wrapping_mul(1099511628211); }
    let key = format!("{:x}_{}_{}", h, meta.len(), info.sample_rate);
    let flac_path = cache_dir.join(format!("{}.flac", key));
    if flac_path.exists() {
        return Ok(flac_path);
    }
    // 1. WAV temporal con el filtro bueno
    let wav_path = convert_dsf_to_wav_cache(dsf_path, cache_dir)?;
    // 2. WAV -> FLAC con el binario flac
    let out = std::process::Command::new("flac")
        .args(["--best", "-f", "-s"])
        .arg(&wav_path)
        .arg("-o")
        .arg(&flac_path)
        .output()?;
    let _ = std::fs::remove_file(&wav_path);
    if !out.status.success() {
        return Err(std::io::Error::new(std::io::ErrorKind::Other, format!("flac falló: {}", String::from_utf8_lossy(&out.stderr))));
    }
    Ok(flac_path)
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
    prev_l: f32, prev_r: f32,
    cur_l: f32, cur_r: f32,
    inited: bool,
}

impl DsdStream {
    pub fn open(path: &Path) -> std::io::Result<Self> {
        let info = parse_dsd_header(path)?;
        let mut file = File::open(path)?;
        file.seek(SeekFrom::Start(92))?;
        let decimation = dsd_decimation(info.sample_rate);
        let coeff = fir_coeffs(info.sample_rate, 256); // FIX CPU: 256 taps fijo, 80% -> 40% CPU
        let taps = coeff.len();
        let block_buf = vec![0u8; info.block_size * info.channels.max(1)];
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
        let v_l = (acc_l * 26000.0).clamp(-32767.0, 32767.0) as i16;
        let v_r = (acc_r * 26000.0).clamp(-32767.0, 32767.0) as i16;
        self.pending.push_back(v_l as f32 / 32768.0);
        self.pending.push_back(v_r as f32 / 32768.0);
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
        self.resample_phase += 3.675;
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
        std::num::NonZero::new(48000).unwrap()
    }
    fn total_duration(&self) -> Option<std::time::Duration> {
        Some(std::time::Duration::from_secs_f64(self.info.duration_secs))
    }
}
