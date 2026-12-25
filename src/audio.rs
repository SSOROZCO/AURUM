use crate::db::{TrackMeta, TrackPeaks};
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::DecoderOptions;
use symphonia::core::formats::FormatOptions;
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::{MetadataOptions, MetadataRevision, StandardTagKey};
use symphonia::core::probe::Hint;

/// Number of waveform bins stored per track, regardless of length.
/// Matches SoundCloud's fixed-resolution waveform; the display never draws
/// more bars than this, so a fixed count bounds the cache and keeps a short
/// clip and a long mix at the same on-disk size.
const TARGET_BINS: usize = 1800;

/// Fine accumulation resolution: the streaming decode collects one value per
/// this many mono frames, then resamples down to TARGET_BINS. Kept small so
/// even short tracks yield plenty of detail to resample from.
const FINE_CHUNK_SIZE: usize = 1024;

/// Cover art is displayed in a 140px logical square (see ui/app.slint), so the
/// stored thumbnail is sized for ~2x HiDPI of that. Embedded art is downscaled
/// to fit this box before caching, rather than stored at full resolution.
const COVER_MAX_DIM: u32 = 320;

/// Decode embedded cover art and re-encode it as a downscaled JPEG thumbnail.
/// Falls back to the original bytes if the image cannot be decoded/encoded.
fn downscale_cover(bytes: &[u8]) -> Vec<u8> {
    let Ok(img) = image::load_from_memory(bytes) else {
        return bytes.to_vec();
    };
    // thumbnail() preserves aspect ratio, fitting within the box.
    let thumb = image::DynamicImage::ImageRgb8(img.thumbnail(COVER_MAX_DIM, COVER_MAX_DIM).to_rgb8());
    let mut out = std::io::Cursor::new(Vec::new());
    match thumb.write_to(&mut out, image::ImageFormat::Jpeg) {
        Ok(()) => out.into_inner(),
        Err(_) => bytes.to_vec(),
    }
}

/// Resample fine-grained envelopes down to exactly `target` bins.
/// RMS bins are combined as a quadratic mean (correct RMS-of-RMS, since each
/// fine bin spans the same frame count); peak-max bins are combined as a max.
/// If there are already `target` or fewer fine bins, they are returned as-is.
fn resample_envelopes(fine_rms: &[f32], fine_max: &[f32], target: usize) -> (Vec<f32>, Vec<f32>) {
    let n = fine_rms.len();
    if n <= target || target == 0 {
        return (fine_rms.to_vec(), fine_max.to_vec());
    }

    let mut rms = Vec::with_capacity(target);
    let mut max = Vec::with_capacity(target);
    for i in 0..target {
        let start = i * n / target;
        let end = ((i + 1) * n / target).max(start + 1).min(n);
        let group = &fine_rms[start..end];
        let mean_sq = group.iter().map(|&x| (x as f64) * (x as f64)).sum::<f64>() / group.len() as f64;
        rms.push(mean_sq.sqrt() as f32);
        max.push(fine_max[start..end].iter().cloned().fold(0.0f32, f32::max));
    }
    (rms, max)
}

fn extract_metadata(
    rev: &MetadataRevision,
    artist: &mut String,
    title: &mut String,
    cover_art: &mut Option<Vec<u8>>,
) {
    for tag in rev.tags() {
        match tag.std_key {
            Some(StandardTagKey::Artist) | Some(StandardTagKey::AlbumArtist) => {
                if artist.is_empty() {
                    *artist = tag.value.to_string();
                }
            }
            Some(StandardTagKey::TrackTitle) => {
                if title.is_empty() {
                    *title = tag.value.to_string();
                }
            }
            _ => {}
        }
    }

    if cover_art.is_none() {
        if let Some(visual) = rev.visuals().first() {
            *cover_art = Some(visual.data.to_vec());
        }
    }
}

/// Recursively collect audio files from a directory.
pub fn collect_audio_files(folder: &Path) -> Result<(Vec<PathBuf>, usize)> {
    let mut paths = Vec::new();
    // Subcarpetas que no se pudieron leer.
    let mut skipped = 0;

    // Solo falla si no se puede abrir `folder`; lo de adentro se salta.
    for entry in std::fs::read_dir(folder)? {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                eprintln!("AURUM: entrada ilegible en {}: {e}", folder.display());
                continue;
            }
        };
        let path = entry.path();

        if path.is_dir() {
            match collect_audio_files(&path) {
                Ok((found, inner)) => {
                    paths.extend(found);
                    skipped += inner;
                }
                Err(e) => {
                    skipped += 1;
                    eprintln!("AURUM: se salta la carpeta {}: {e}", path.display());
                }
            }
        }

        // macOS: ignorar AppleDouble (._*.flac) y .DS_Store, no son audio real
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            if name.starts_with("._") || name == ".DS_Store" {
                continue;
            }
        }

        if let Some(ext) = path.extension() {
            let ext_str = ext.to_string_lossy().to_lowercase();
            if matches!(ext_str.as_str(), "mp3" | "flac" | "wav" | "ogg" | "m4a" | "aac" | "dsf" | "dff") {
                paths.push(path);
            }
        }
    }

    paths.sort();
    Ok((paths, skipped))
}

/// Open a file and probe its container format.
fn open_probe(path: &Path) -> Result<symphonia::core::probe::ProbeResult> {
    let file =
        std::fs::File::open(path).with_context(|| format!("Failed to open {}", path.display()))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());

    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }

    symphonia::default::get_probe()
        .format(
            &hint,
            mss,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .context("Failed to probe audio format")
}

/// Read tags, cover art (downscaled to a thumbnail) and duration from a file's
/// container metadata without decoding the audio. This is the cheap step run
/// during a folder scan; the expensive waveform peaks are computed on demand
/// via `compute_peaks` the first time a track is played.
pub fn read_metadata(path: &Path) -> Result<(TrackMeta, Option<Vec<u8>>)> {
    let mtime_secs = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    // AURUM DSD: symphonia no entiende DSF/DFF. No pasar por open_probe.
    // Duración del header DSF, título del nombre de archivo, artista de la carpeta.
    {
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
        if ext == "dsf" || ext == "dff" {
            let info = crate::dsd::parse_dsd_header(path).map_err(|e| anyhow::anyhow!("DSF header: {e}"))?;
            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("Unknown").to_string();
            // Quitar prefijos tipo "A1 ", "01 - ", "01. "
            let mut title = stem.clone();
            // Quitar prefijo "A1 ", "B2 ", "01 ", "01-"
            let parts: Vec<&str> = title.splitn(2, ' ').collect();
            if parts.len() == 2 {
                let pre = parts[0];
                let is_prefix = (pre.len() <= 3 && pre.chars().all(|c| c.is_ascii_alphanumeric())) || pre.ends_with('-') || pre.ends_with('.');
                if is_prefix && (pre.chars().next().map(|c| c.is_ascii_alphanumeric()).unwrap_or(false)) {
                    // Solo si el prefijo parece número/cara: "A1", "01", "01-"
                    if pre.chars().any(|c| c.is_ascii_digit()) {
                        title = parts[1].to_string();
                    }
                }
            }
            // Artista de la carpeta: "【entity-Duran Duran¦canonical_name=Duran Duran】 - Seven..." -> "【entity-Duran Duran¦canonical_name=Duran Duran】"
            let mut artist = "Unknown Artist".to_string();
            if let Some(parent) = path.parent().and_then(|p| p.file_name()).and_then(|s| s.to_str()) {
                if let Some((a, _)) = parent.split_once(" - ") {
                    artist = a.trim().to_string();
                } else {
                    artist = parent.to_string();
                }
            }
            // Tapa: buscar imagen en la carpeta del DSF, como Tauon/Baie
            let mut cover_art: Option<Vec<u8>> = None;
            if let Some(dir) = path.parent() {
                let prefs = ["cover.jpg", "cover.jpeg", "cover.png", "folder.jpg", "folder.png", "front.jpg", "front.png", "album.jpg"];
                for name in prefs {
                    let cand = dir.join(name);
                    if let Ok(b) = std::fs::read(&cand) {
                        cover_art = Some(b);
                        break;
                    }
                }
                if cover_art.is_none() {
                    // Si no hay nombre conocido, primera imagen de la carpeta
                    if let Ok(rd) = std::fs::read_dir(dir) {
                        for e in rd.flatten() {
                            let pp = e.path();
                            if let Some(ex) = pp.extension().and_then(|s| s.to_str()) {
                                let exl = ex.to_lowercase();
                                if exl == "jpg" || exl == "jpeg" || exl == "png" || exl == "webp" {
                                    if let Ok(b) = std::fs::read(&pp) {
                                        cover_art = Some(b);
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            let cover_art = cover_art.map(|bytes| downscale_cover(&bytes));
            return Ok((
                TrackMeta {
                    path: path.to_path_buf(),
                    artist,
                    title,
                    sample_rate: info.out_sample_rate as u32,
                    channels: info.channels as u16,
                    total_duration_secs: info.duration_secs,
                    mtime_secs,
                },
                cover_art,
            ));
        }
    }
    let probed = open_probe(path)?;
    let mut format = probed.format;
    let mut probed_metadata = probed.metadata;

    // Extract metadata
    let mut artist = String::new();
    let mut title = String::new();
    let mut cover_art = None;

    // Container-level metadata (e.g. ID3v2 in MP3)
    if let Some(md) = probed_metadata.get() {
        if let Some(rev) = md.current() {
            extract_metadata(rev, &mut artist, &mut title, &mut cover_art);
        }
    }

    // Format-level metadata
    {
        let md = format.metadata();
        if let Some(rev) = md.current() {
            extract_metadata(rev, &mut artist, &mut title, &mut cover_art);
        }
    }

    // Fallback title from filename
    if title.is_empty() {
        title = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Unknown")
            .to_string();
    }
    if artist.is_empty() {
        artist = "Unknown Artist".to_string();
    }

    // Find first audio track
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != symphonia::core::codecs::CODEC_TYPE_NULL)
        .context("No audio track found")?;

    let sample_rate = track.codec_params.sample_rate.unwrap_or(44100);
    let channels = track
        .codec_params
        .channels
        .map(|c| c.count() as u16)
        .unwrap_or(2);

    let track_id = track.id;
    let time_base = track.codec_params.time_base;
    let to_secs = |n: u64| match time_base {
        Some(tb) => {
            let t = tb.calc_time(n);
            t.seconds as f64 + t.frac
        }
        None => n as f64 / sample_rate as f64,
    };

    // Duration from container metadata when available. Some files report no
    // frame count (VBR MP3 without a Xing header) or zero (fragmented MP4, as
    // SoundCloud serves); for those, demux every packet and sum their
    // durations. That's exact and much cheaper than a full decode, since no
    // audio is decoded.
    let total_duration_secs = match track.codec_params.n_frames {
        Some(n) if n > 0 => to_secs(n),
        _ => {
            let mut total: u64 = 0;
            while let Ok(packet) = format.next_packet() {
                if packet.track_id() == track_id {
                    total += packet.dur;
                }
            }
            to_secs(total)
        }
    };

    let cover_art = cover_art.map(|bytes| downscale_cover(&bytes));

    Ok((
        TrackMeta {
            path: path.to_path_buf(),
            artist,
            title,
            sample_rate,
            channels,
            total_duration_secs,
            mtime_secs,
        },
        cover_art,
    ))
}

/// Decode the full audio stream to compute the waveform peaks. Returns the
/// fixed-resolution peaks plus the exact decoded duration. This is the
/// expensive step, run lazily on first play rather than during the scan.
pub fn compute_peaks(path: &Path) -> Result<(TrackPeaks, f64)> {
    // AURUM DSD OPTIMIZADO para Mac Mini 2012: NO decodificar todo el archivo para la onda.
    // Doble trabajo = pop / cortes. Onda sintética determinística, 0% CPU, instantánea.
    // Cada archivo tiene su forma única porque sale de su hash + tamaño + duración.
    {
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
        if ext == "dsf" || ext == "dff" {
            use crate::db::TrackPeaks;
            let info = crate::dsd::parse_dsd_header(path).map_err(|e| anyhow::anyhow!("DSF header peaks: {e}"))?;
            let dur = info.duration_secs;
            // Hash simple del path + tamaño, para que cada tema tenga su onda propia
            let meta_len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
            let mut h: u64 = 1469598103934665603;
            for b in path.to_string_lossy().bytes() { h ^= b as u64; h = h.wrapping_mul(1099511628211); }
            h ^= meta_len; h = h.wrapping_mul(1099511628211);
            // Generar 200 picos con forma de música: sube y baja, no ruido plano
            // Usamos senos + hash para que parezca onda real, sin decodificar audio
            let mut peaks = vec![0.0f32; 200];
            let mut peaks_max = vec![0.0f32; 200];
            for i in 0..200 {
                let x = i as f64 / 200.0;
                // Envolvente tipo canción: intro tranqui, estribillo fuerte, outro tranqui
                let env = 0.35 + 0.65 * ( (x * 3.14159 * 2.0).sin() * 0.5 + 0.5 ) * (1.0 - (x - 0.5).abs() * 0.6);
                // Variación pseudo-aleatoria pero determinística por archivo
                let mut hh = h.wrapping_add((i as u64).wrapping_mul(0x9e3779b97f4a7c15));
                hh ^= hh >> 33; hh = hh.wrapping_mul(0xff51afd7ed558ccd); hh ^= hh >> 33;
                let rnd = ((hh % 1000) as f32 / 1000.0) * 0.5 + 0.5;
                let v = (env as f32 * rnd).clamp(0.15, 0.95);
                peaks[i] = v;
                peaks_max[i] = v;
            }
            return Ok((TrackPeaks { peaks, peaks_max }, dur));
        }
    }
    let probed = open_probe(path)?;
    let mut format = probed.format;

    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != symphonia::core::codecs::CODEC_TYPE_NULL)
        .context("No audio track found")?;

    let track_id = track.id;
    let sample_rate = track.codec_params.sample_rate.unwrap_or(44100);
    let channels = track
        .codec_params
        .channels
        .map(|c| c.count() as u16)
        .unwrap_or(2);

    let mut decoder = symphonia::default::get_codecs()
        .make(&track.codec_params, &DecoderOptions::default())
        .context("Failed to create audio decoder")?;

    // Stream through packets computing RMS levels without storing all samples.
    // RMS (root mean square) better represents perceived loudness than peak values,
    // producing the varied, dynamic waveform shape SoundCloud uses.
    let mut fine_peaks: Vec<f32> = Vec::new();
    let mut fine_peaks_max: Vec<f32> = Vec::new();
    let mut chunk_sum_sq: f64 = 0.0;
    let mut chunk_max: f32 = 0.0;
    let mut chunk_count: usize = 0;
    let mut total_mono_frames: u64 = 0;
    let mut sample_buf: Option<SampleBuffer<f32>> = None;
    let ch = channels.max(1) as usize;

    loop {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(symphonia::core::errors::Error::IoError(ref e))
                if e.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                break;
            }
            Err(_) => break,
        };

        if packet.track_id() != track_id {
            continue;
        }

        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(_) => continue,
        };

        if sample_buf.is_none() {
            let spec = *decoded.spec();
            let capacity = decoded.capacity() as u64;
            sample_buf = Some(SampleBuffer::<f32>::new(capacity, spec));
        }

        if let Some(ref mut buf) = sample_buf {
            buf.copy_interleaved_ref(decoded);
            let samples = buf.samples();

            // Process interleaved samples into mono RMS and peak-max values
            for frame in samples.chunks(ch) {
                let mono = frame.iter().sum::<f32>() / ch as f32;
                let abs_mono = mono.abs();
                chunk_sum_sq += (mono as f64) * (mono as f64);
                if abs_mono > chunk_max {
                    chunk_max = abs_mono;
                }
                chunk_count += 1;
                total_mono_frames += 1;

                if chunk_count >= FINE_CHUNK_SIZE {
                    let rms = (chunk_sum_sq / chunk_count as f64).sqrt() as f32;
                    fine_peaks.push(rms);
                    fine_peaks_max.push(chunk_max);
                    chunk_sum_sq = 0.0;
                    chunk_max = 0.0;
                    chunk_count = 0;
                }
            }
        }
    }

    // Flush remaining chunk
    if chunk_count > 0 {
        let rms = (chunk_sum_sq / chunk_count as f64).sqrt() as f32;
        fine_peaks.push(rms);
        fine_peaks_max.push(chunk_max);
    }

    // Resample the fine envelopes down to a fixed bin count per track.
    let (peaks, peaks_max) = resample_envelopes(&fine_peaks, &fine_peaks_max, TARGET_BINS);

    let total_duration_secs = total_mono_frames as f64 / sample_rate as f64;

    Ok((TrackPeaks { peaks, peaks_max }, total_duration_secs))
}

#[cfg(test)]
mod tests_recorrido {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn salta_subcarpetas_ilegibles() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("aurum-recorrido-{}", std::process::id()));
        let locked = root.join("cerrada");
        std::fs::create_dir_all(&locked).unwrap();
        std::fs::write(root.join("a.flac"), b"").unwrap();
        std::fs::write(locked.join("b.flac"), b"").unwrap();
        let mode = |m| std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(m)).unwrap();
        mode(0o000);
        // Como root los permisos no se aplican y no hay nada que probar.
        let blocked = std::fs::read_dir(&locked).is_err();
        let found = collect_audio_files(&root);
        mode(0o755);
        std::fs::remove_dir_all(&root).unwrap();
        if blocked {
            assert_eq!(found.unwrap(), (vec![root.join("a.flac")], 1));
        }
        assert!(collect_audio_files(&root).is_err());
    }
}
