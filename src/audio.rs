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
    let thumb =
        image::DynamicImage::ImageRgb8(img.thumbnail(COVER_MAX_DIM, COVER_MAX_DIM).to_rgb8());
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
        let mean_sq =
            group.iter().map(|&x| (x as f64) * (x as f64)).sum::<f64>() / group.len() as f64;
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
            if matches!(
                ext_str.as_str(),
                "mp3" | "flac" | "wav" | "ogg" | "m4a" | "aac" | "dsf" | "dff"
            ) {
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

/// Año de cuatro cifras al comienzo de una fecha ("1984", "1984-05-01").
fn parse_year(value: &str) -> Option<u16> {
    let start: String = value.trim_start().chars().take(4).collect();
    if start.len() != 4 || !start.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    // 1860: las primeras grabaciones de sonido.
    start.parse().ok().filter(|y| (1860..=2100).contains(y))
}

/// Candidatos por prioridad: 0 fecha original, 1 publicación, 2 fecha.
/// Gana el primero que tenga un año razonable.
fn pick_year(found: &mut [(u8, String)]) -> Option<u16> {
    // Orden estable: a igual prioridad queda el que se leyó antes.
    found.sort_by_key(|(rank, _)| *rank);
    found.iter().find_map(|(_, value)| parse_year(value))
}

fn collect_dates(rev: &MetadataRevision, found: &mut Vec<(u8, String)>) {
    for tag in rev.tags() {
        let rank = match tag.std_key {
            Some(StandardTagKey::OriginalDate) => 0,
            Some(StandardTagKey::ReleaseDate) => 1,
            Some(StandardTagKey::Date) => 2,
            _ => continue,
        };
        found.push((rank, tag.value.to_string()));
    }
}

/// Año del álbum según las etiquetas. No decodifica audio. Ok(None) es "no
/// tiene año"; Err, que no se pudo leer y conviene volver a intentar.
pub fn read_year(path: &Path) -> Result<Option<u16>> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    if ext == "dsf" || ext == "dff" {
        return read_dsd_year(path);
    }
    let mut probed = open_probe(path)?;
    let mut found = Vec::new();
    if let Some(md) = probed.metadata.get() {
        if let Some(rev) = md.current() {
            collect_dates(rev, &mut found);
        }
    }
    if let Some(rev) = probed.format.metadata().current() {
        collect_dates(rev, &mut found);
    }
    Ok(pick_year(&mut found))
}

fn collect_album(rev: &MetadataRevision, found: &mut String) {
    for tag in rev.tags() {
        if tag.std_key == Some(StandardTagKey::Album) && found.is_empty() {
            *found = tag.value.to_string();
        }
    }
}

pub fn read_album(path: &Path) -> Result<Option<String>> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    if ext == "dsf" || ext == "dff" {
        return read_dsd_album(path);
    }
    let mut probed = open_probe(path)?;
    let mut found = String::new();
    if let Some(md) = probed.metadata.get() {
        if let Some(rev) = md.current() {
            collect_album(rev, &mut found);
        }
    }
    if let Some(rev) = probed.format.metadata().current() {
        collect_album(rev, &mut found);
    }
    let found = found.trim().trim_matches(char::from(0)).trim().to_string();
    Ok(match found.is_empty() {
        true => None,
        false => Some(found),
    })
}

// Un ID3 con tapas grandes rara vez pasa de unos pocos MB.
const ID3_MAX_BYTES: usize = 32 * 1024 * 1024;

fn read_dsd_year(path: &Path) -> Result<Option<u16>> {
    Ok(read_dsd_id3(path)?.and_then(|(v, fl, tag)| id3_year(v, fl, &tag)))
}

fn read_dsd_album(path: &Path) -> Result<Option<String>> {
    Ok(read_dsd_id3(path)?.and_then(|(v, fl, tag)| id3_album(v, fl, &tag)))
}

/// DSD: solo se busca el año dentro del bloque ID3. Symphonia no abre DSF/DFF.
fn read_dsd_id3(path: &Path) -> Result<Option<(u8, u8, Vec<u8>)>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    let mut head = [0u8; 28];
    file.read_exact(&mut head)?;

    let offset = if &head[0..4] == b"DSD " {
        // DSF: la posición del ID3 está en el encabezado; 0 si no tiene.
        let pointer = u64::from_le_bytes(head[20..28].try_into()?);
        (pointer >= 28 && pointer < len).then_some(pointer)
    } else if &head[0..4] == b"FRM8" {
        // DFF: se recorren los bloques hasta el que se llama "ID3 ".
        let mut pos = 16u64;
        let mut found = None;
        while pos.saturating_add(12) <= len {
            let mut chunk = [0u8; 12];
            file.seek(SeekFrom::Start(pos))?;
            file.read_exact(&mut chunk)?;
            if &chunk[0..4] == b"ID3 " {
                found = Some(pos + 12);
                break;
            }
            let size = u64::from_be_bytes(chunk[4..12].try_into()?);
            // Los bloques se alinean a número par.
            pos = pos
                .saturating_add(12)
                .saturating_add(size)
                .saturating_add(size % 2);
        }
        found
    } else {
        None
    };
    let Some(offset) = offset else {
        return Ok(None);
    };

    file.seek(SeekFrom::Start(offset))?;
    let mut tag = Vec::new();
    let mut header = [0u8; 10];
    if file.read_exact(&mut header).is_err() || &header[0..3] != b"ID3" {
        return Ok(None);
    }
    let size = synchsafe(&header[6..10]).min(ID3_MAX_BYTES);
    file.take(size as u64).read_to_end(&mut tag)?;
    Ok(Some((header[3], header[5], tag)))
}

/// Entero de ID3v2 con 7 bits útiles por byte.
fn synchsafe(bytes: &[u8]) -> usize {
    bytes.iter().fold(0, |n, &b| (n << 7) | (b & 0x7f) as usize)
}

fn plain(bytes: &[u8]) -> usize {
    bytes.iter().fold(0, |n, &b| (n << 8) | b as usize)
}

/// Deshace la "unsynchronisation" de ID3v2: FF 00 vuelve a ser FF.
fn resync(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    for &b in data {
        if !(b == 0 && out.last() == Some(&0xff)) {
            out.push(b);
        }
    }
    out
}

/// Recorre los cuadros de un ID3v2.2, 2.3 o 2.4 y elige el año.
fn id3_frames(version: u8, flags: u8, tag: &[u8]) -> Vec<(Vec<u8>, String)> {
    if !(2..=4).contains(&version) {
        return Vec::new();
    }
    let unsync = flags & 0x80 != 0;
    // Hasta 2.3 afecta al bloque entero; en 2.4, a cada cuadro.
    let whole = if unsync && version < 4 {
        resync(tag)
    } else {
        tag.to_vec()
    };
    let mut data = whole.as_slice();
    // Encabezado extendido: se saltea.
    if version > 2 && flags & 0x40 != 0 {
        let Some(size) = data.get(..4) else {
            return Vec::new();
        };
        let skip = if version == 4 {
            synchsafe(size)
        } else {
            plain(size) + 4
        };
        let Some(rest) = data.get(skip..) else {
            return Vec::new();
        };
        data = rest;
    }

    let (id_len, header_len) = if version == 2 { (3, 6) } else { (4, 10) };
    let mut found = Vec::new();
    while data.len() >= header_len && data[0] != 0 {
        let id = &data[..id_len];
        let size = match version {
            2 => plain(&data[3..6]),
            3 => plain(&data[4..8]),
            _ => synchsafe(&data[4..8]),
        };
        let format_flags = if version == 2 { 0 } else { data[9] };
        let Some(body) = data.get(header_len..header_len.saturating_add(size)) else {
            break;
        };
        data = &data[header_len + size..];

        let mut body = body.to_vec();
        if version == 4 {
            if unsync || format_flags & 0x02 != 0 {
                body = resync(&body);
            }
            // Indicador de longitud antes del texto.
            if format_flags & 0x01 != 0 {
                body = body.get(4..).unwrap_or_default().to_vec();
            }
        }
        if let Some(text) = id3_text(&body) {
            found.push((id.to_vec(), text));
        }
    }
    found
}

fn id3_year(version: u8, flags: u8, tag: &[u8]) -> Option<u16> {
    let mut found: Vec<(u8, String)> = id3_frames(version, flags, tag)
        .into_iter()
        .filter_map(|(id, text)| {
            let rank = match id.as_slice() {
                b"TDOR" | b"TORY" | b"TOR" => 0,
                b"TDRL" => 1,
                b"TDRC" | b"TYER" | b"TYE" => 2,
                _ => return None,
            };
            Some((rank, text))
        })
        .collect();
    pick_year(&mut found)
}

fn id3_album(version: u8, flags: u8, tag: &[u8]) -> Option<String> {
    id3_frames(version, flags, tag)
        .into_iter()
        .find(|(id, _)| id.as_slice() == b"TALB" || id.as_slice() == b"TAL")
        .map(|(_, text)| text.trim().trim_matches(char::from(0)).trim().to_string())
        .filter(|t| t.is_empty() == false)
}

/// Texto de un cuadro: un byte de codificación y el contenido.
fn id3_text(body: &[u8]) -> Option<String> {
    let (&encoding, text) = body.split_first()?;
    let utf16 = |bytes: &[u8], little: bool| {
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|c| {
                let pair = [c[0], c[1]];
                if little {
                    u16::from_le_bytes(pair)
                } else {
                    u16::from_be_bytes(pair)
                }
            })
            .collect();
        String::from_utf16_lossy(&units)
    };
    Some(match encoding {
        1 => match text.get(..2)? {
            [0xff, 0xfe] => utf16(&text[2..], true),
            [0xfe, 0xff] => utf16(&text[2..], false),
            _ => return None,
        },
        2 => utf16(text, false),
        // Latin-1 o UTF-8: para leer cifras da igual.
        _ => String::from_utf8_lossy(text).into_owned(),
    })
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
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();
        if ext == "dsf" || ext == "dff" {
            let info = crate::dsd::parse_dsd_header(path)
                .map_err(|e| anyhow::anyhow!("DSF header: {e}"))?;
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Unknown")
                .to_string();
            // Quitar prefijos tipo "A1 ", "01 - ", "01. "
            let mut title = stem.clone();
            // Quitar prefijo "A1 ", "B2 ", "01 ", "01-"
            let parts: Vec<&str> = title.splitn(2, ' ').collect();
            if parts.len() == 2 {
                let pre = parts[0];
                let is_prefix = (pre.len() <= 3 && pre.chars().all(|c| c.is_ascii_alphanumeric()))
                    || pre.ends_with('-')
                    || pre.ends_with('.');
                if is_prefix
                    && (pre
                        .chars()
                        .next()
                        .map(|c| c.is_ascii_alphanumeric())
                        .unwrap_or(false))
                {
                    // Solo si el prefijo parece número/cara: "A1", "01", "01-"
                    if pre.chars().any(|c| c.is_ascii_digit()) {
                        title = parts[1].to_string();
                    }
                }
            }
            // Artista de la carpeta: "【entity-Duran Duran¦canonical_name=Duran Duran】 - Seven..." -> "【entity-Duran Duran¦canonical_name=Duran Duran】"
            let mut artist = "Unknown Artist".to_string();
            if let Some(parent) = path
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|s| s.to_str())
            {
                if let Some((a, _)) = parent.split_once(" - ") {
                    artist = a.trim().to_string();
                } else {
                    artist = parent.to_string();
                }
            }
            // Tapa: buscar imagen en la carpeta del DSF, como Tauon/Baie
            let mut cover_art: Option<Vec<u8>> = None;
            if let Some(dir) = path.parent() {
                let prefs = [
                    "cover.jpg",
                    "cover.jpeg",
                    "cover.png",
                    "folder.jpg",
                    "folder.png",
                    "front.jpg",
                    "front.png",
                    "album.jpg",
                ];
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
    // DSD: la onda se mide, no se inventa. La amplitud vive en la densidad
    // de unos: silencio es mitad y mitad, la señal se desvía. Se leen
    // ventanitas repartidas por el archivo, sin decodificar audio, así el
    // Mac mini no paga doble trabajo y la forma es la de la canción.
    {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_lowercase();
        if ext == "dsf" || ext == "dff" {
            use std::io::{Read, Seek, SeekFrom};
            let info = crate::dsd::parse_dsd_header(path)
                .map_err(|e| anyhow::anyhow!("DSD header peaks: {e}"))?;
            let data_bytes = info.sample_count / 8 * info.channels.max(1) as u64;
            const BINS: usize = 400;
            const WIN: u64 = 65536;
            let mut f = std::fs::File::open(path)?;
            let mut raw = vec![0u8; WIN as usize];
            let mut peaks = Vec::with_capacity(BINS);
            let mut peaks_max = Vec::with_capacity(BINS);
            for i in 0..BINS {
                let span = data_bytes.saturating_sub(WIN);
                let off = info.data_offset + span * i as u64 / (BINS - 1) as u64;
                f.seek(SeekFrom::Start(off))?;
                let n = f.read(&mut raw)?;
                // Densidad local en grupos de 32 bytes.
                let mut acc = 0.0f64;
                let mut worst = 0.0f64;
                let mut groups = 0usize;
                for g in raw[..n].chunks_exact(32) {
                    let ones: u32 = g.iter().map(|b| b.count_ones()).sum();
                    let dev = ones as f64 / 256.0 - 0.5;
                    acc += dev * dev;
                    worst = worst.max(dev.abs());
                    groups += 1;
                }
                let rms = if groups > 0 {
                    (acc / groups as f64).sqrt()
                } else {
                    0.0
                };
                // Escala a la misma altura visual que el RMS real de FLAC.
                peaks.push((rms * 8.0).clamp(0.0, 1.0) as f32);
                peaks_max.push((worst * 4.0).clamp(0.0, 1.0) as f32);
            }
            return Ok((TrackPeaks { peaks, peaks_max }, info.duration_secs));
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
        let mode =
            |m| std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(m)).unwrap();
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

#[cfg(test)]
mod tests_anio {
    use super::*;

    /// Un cuadro de texto ID3v2.3 en Latin-1.
    fn frame(id: &[u8; 4], text: &str) -> Vec<u8> {
        let mut out = id.to_vec();
        out.extend((text.len() as u32 + 1).to_be_bytes());
        out.extend([0, 0, 0]);
        out.extend(text.as_bytes());
        out
    }

    #[test]
    fn primeras_cuatro_cifras() {
        assert_eq!(parse_year("1984"), Some(1984));
        assert_eq!(parse_year("1984-05-01"), Some(1984));
        assert_eq!(parse_year("0000"), None);
        assert_eq!(parse_year("84"), None);
        assert_eq!(parse_year("01/05/1984"), None);
    }

    #[test]
    fn prioridad_en_id3() {
        let mut tag = frame(b"TYER", "2009");
        tag.extend(frame(b"TORY", "1984"));
        assert_eq!(id3_year(3, 0, &tag), Some(1984));
        // Una fecha original inservible no tapa a la siguiente.
        let mut tag = frame(b"TORY", "0000");
        tag.extend(frame(b"TYER", "2009"));
        assert_eq!(id3_year(3, 0, &tag), Some(2009));
        // Un cuadro cortado no rompe nada.
        assert_eq!(id3_year(3, 0, &tag[..12]), None);
    }

    #[test]
    fn anio_en_dsf() {
        let tag = frame(b"TYER", "1984");
        // Encabezado DSF mínimo: el puntero al ID3 apunta justo después.
        let mut dsf = b"DSD ".to_vec();
        dsf.extend(28u64.to_le_bytes());
        dsf.extend(0u64.to_le_bytes());
        dsf.extend(28u64.to_le_bytes());
        dsf.extend(b"ID3\x03\x00\x00");
        dsf.extend([0, 0, 0, tag.len() as u8]);
        dsf.extend(tag);
        let path = std::env::temp_dir().join(format!("aurum-anio-{}.dsf", std::process::id()));
        std::fs::write(&path, dsf).unwrap();
        let year = read_year(&path);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(year.unwrap(), Some(1984));
    }
}
