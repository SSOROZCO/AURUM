// src/probe.rs
//! Sondeo de capacidades ALSA, solo lectura. Fase 0: no abre ningún
//! dispositivo, así que no puede robarle la tarjeta a nadie.
//!
//! Todo sale de `/proc/asound`: `cards` da índice, id, nombre corto y
//! descripción; `cardN/streamM` da endpoints, altsets, formatos y tasas;
//! `cardN/pcmMp/sub0/hw_params` da lo negociado y `.../status` la ocupación.
//! El root es inyectable para probar con un árbol falso y sin DAC.
#![allow(dead_code)]

use std::fs;
use std::path::Path;

pub const PROC_ASOUND: &str = "/proc/asound";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SampleFormat {
    S16Le,
    S24Le,
    S24_3Le,
    S32Le,
    S32Be,
    DsdU8,
    DsdU16Le,
    DsdU16Be,
    DsdU32Le,
    DsdU32Be,
    Special,
    Unknown,
}

impl SampleFormat {
    pub fn parse(raw: &str) -> Self {
        match raw.trim() {
            "S16_LE" => Self::S16Le,
            "S24_LE" => Self::S24Le,
            "S24_3LE" => Self::S24_3Le,
            "S32_LE" => Self::S32Le,
            "S32_BE" => Self::S32Be,
            "DSD_U8" => Self::DsdU8,
            "DSD_U16_LE" => Self::DsdU16Le,
            "DSD_U16_BE" => Self::DsdU16Be,
            "DSD_U32_LE" => Self::DsdU32Le,
            "DSD_U32_BE" => Self::DsdU32Be,
            "SPECIAL" => Self::Special,
            _ => Self::Unknown,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::S16Le => "S16_LE",
            Self::S24Le => "S24_LE",
            Self::S24_3Le => "S24_3LE",
            Self::S32Le => "S32_LE",
            Self::S32Be => "S32_BE",
            Self::DsdU8 => "DSD_U8",
            Self::DsdU16Le => "DSD_U16_LE",
            Self::DsdU16Be => "DSD_U16_BE",
            Self::DsdU32Le => "DSD_U32_LE",
            Self::DsdU32Be => "DSD_U32_BE",
            Self::Special => "SPECIAL",
            Self::Unknown => "UNKNOWN",
        }
    }

    pub fn is_dsd(self) -> bool {
        matches!(
            self,
            Self::DsdU8 | Self::DsdU16Le | Self::DsdU16Be | Self::DsdU32Le | Self::DsdU32Be
        )
    }

    /// Bits significativos del formato. `None` en DSD y en los no numéricos.
    pub fn bits(self) -> Option<u32> {
        match self {
            Self::S16Le => Some(16),
            Self::S24_3Le => Some(24),
            Self::S24Le => Some(24),
            Self::S32Le | Self::S32Be => Some(32),
            _ => None,
        }
    }

    /// Ancho de la palabra escrita en el dispositivo, en bits. `S24_LE` es
    /// 24 significativos en 4 bytes justificados a la izquierda: cuenta 24,
    /// no 32, así un origen de 24 bits no se marca como relleno.
    pub fn container_bits(self) -> Option<u32> {
        match self {
            Self::S16Le => Some(16),
            Self::S24_3Le | Self::S24Le => Some(24),
            Self::S32Le | Self::S32Be => Some(32),
            _ => None,
        }
    }

    /// Cuántos bits DSD entran por muestra: la tasa ALSA es tasa_dsd / esto.
    pub fn dsd_divisor(self) -> Option<u32> {
        match self {
            Self::DsdU32Le | Self::DsdU32Be => Some(32),
            Self::DsdU16Le | Self::DsdU16Be => Some(16),
            Self::DsdU8 => Some(8),
            _ => None,
        }
    }
}

/// Primer formato que aguanta `bits` sin perder nada; si no hay, el
/// contenedor más grande disponible (queda con relleno de ceros).
pub fn pick_pcm_format(available: &[SampleFormat], bits: u32) -> Option<SampleFormat> {
    let order: &[SampleFormat] = if bits <= 16 {
        &[SampleFormat::S16Le, SampleFormat::S24_3Le, SampleFormat::S24Le, SampleFormat::S32Le]
    } else if bits <= 24 {
        &[SampleFormat::S24_3Le, SampleFormat::S24Le, SampleFormat::S32Le]
    } else {
        &[SampleFormat::S32Le, SampleFormat::S32Be]
    };
    order.iter().copied().find(|f| available.contains(f))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Altset {
    pub index: u32,
    pub playback: bool,
    pub format: SampleFormat,
    pub channels: u32,
    pub rates: Vec<u32>,
}

impl Altset {
    pub fn supports(&self, rate: u32, format: SampleFormat) -> bool {
        self.format == format && self.rates.contains(&rate)
    }

    pub fn max_rate(&self) -> Option<u32> {
        self.rates.iter().copied().max()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub card: u32,
    pub device: u32,
    pub altsets: Vec<Altset>,
}

impl Device {
    pub fn playback_altsets(&self) -> impl Iterator<Item = &Altset> {
        self.altsets.iter().filter(|a| a.playback)
    }

    pub fn formats(&self) -> Vec<SampleFormat> {
        let mut v: Vec<SampleFormat> = self.playback_altsets().map(|a| a.format).collect();
        v.sort();
        v.dedup();
        v
    }

    pub fn rates_for(&self, format: SampleFormat) -> Vec<u32> {
        let mut v: Vec<u32> = self
            .playback_altsets()
            .filter(|a| a.format == format)
            .flat_map(|a| a.rates.iter().copied())
            .collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    pub fn has_native_dsd(&self) -> bool {
        self.playback_altsets().any(|a| a.format.is_dsd())
    }

    /// Tasa DSD nativa soportada (DSD64 = 2_822_400), si la hay.
    pub fn supports_dsd_rate(&self, dsd_rate: u32) -> bool {
        self.playback_altsets().any(|a| match a.format.dsd_divisor() {
            Some(div) if div > 0 && dsd_rate % div == 0 => a.rates.contains(&(dsd_rate / div)),
            _ => false,
        })
    }

    /// Hay descriptores de stream. No dice si está ocupado: eso es
    /// `read_status_in`, que lee el estado real del subdispositivo.
    pub fn has_altsets(&self) -> bool {
        !self.altsets.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Card {
    pub index: u32,
    pub id: String,
    /// Nombre corto, lo que va después de " - " en `/proc/asound/cards`.
    pub name: String,
    /// Descripción larga, la línea indentada que sigue al encabezado.
    pub description: String,
    pub devices: Vec<Device>,
}

impl Card {
    /// Nombre de PCM crudo, por tarjeta y no por índice: `hw:CARD=Q1,DEV=0`.
    pub fn hw_name(&self, device: u32) -> String {
        format!("hw:CARD={},DEV={}", self.id, device)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Closed,
    Running,
    Setup,
    Unknown,
}

pub fn parse_status(text: &str) -> Status {
    let t = text.trim();
    if t == "closed" {
        Status::Closed
    } else if t.contains("RUNNING") {
        Status::Running
    } else if t.contains("SETUP") {
        Status::Setup
    } else {
        Status::Unknown
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Negotiated {
    pub format: SampleFormat,
    pub rate: u32,
    pub channels: u32,
    pub period_size: u64,
    pub buffer_size: u64,
}

pub fn parse_cards(text: &str) -> Vec<Card> {
    let mut out: Vec<Card> = Vec::new();
    let mut pending: Option<usize> = None;

    for line in text.lines() {
        let indented = line.starts_with(|c: char| c.is_whitespace());
        if indented && !line.contains('[') {
            if let Some(i) = pending {
                let desc = line.trim();
                if !desc.is_empty() && out[i].description.is_empty() {
                    out[i].description = desc.to_string();
                }
            }
            continue;
        }

        pending = None;
        let trimmed = line.trim_start();
        let Some(open) = trimmed.find('[') else { continue };
        let Some(close_rel) = trimmed[open..].find(']') else { continue };
        let close = open + close_rel;
        let Some(colon_rel) = trimmed[close..].find(':') else { continue };
        let Ok(index) = trimmed[..open].trim().parse::<u32>() else { continue };

        let id = trimmed[open + 1..close].trim().to_string();
        if id.is_empty() {
            continue;
        }
        let rest = trimmed[close + colon_rel + 1..].trim();
        let name = match rest.split_once(" - ") {
            Some((_, n)) => n.trim().to_string(),
            None => rest.to_string(),
        };
        out.push(Card {
            index,
            id,
            name,
            description: String::new(),
            devices: Vec::new(),
        });
        pending = Some(out.len() - 1);
    }
    out
}

pub fn parse_stream(card: u32, device: u32, text: &str) -> Device {
    let mut altsets: Vec<Altset> = Vec::new();
    let mut playback = true;
    let mut current: Option<Altset> = None;

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed == "Playback:" {
            playback = true;
            continue;
        }
        if trimmed == "Capture:" {
            playback = false;
            continue;
        }
        if trimmed.starts_with("Endpoint:") {
            playback = trimmed.contains("OUT");
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("Altset ") {
            if let Some(done) = current.take() {
                altsets.push(done);
            }
            let index = rest.split_whitespace().next().and_then(|n| n.parse().ok()).unwrap_or(0);
            current = Some(Altset {
                index,
                playback,
                format: SampleFormat::Unknown,
                channels: 0,
                rates: Vec::new(),
            });
            continue;
        }
        let Some(alt) = current.as_mut() else { continue };
        if let Some(rest) = trimmed.strip_prefix("Format:") {
            alt.format = SampleFormat::parse(rest);
        } else if let Some(rest) = trimmed.strip_prefix("Channels:") {
            alt.channels = rest.trim().parse().unwrap_or(0);
        } else if let Some(rest) = trimmed.strip_prefix("Rates:") {
            alt.rates = rest
                .split(',')
                .filter_map(|r| r.trim().parse::<u32>().ok())
                .filter(|r| *r > 0)
                .collect();
        }
    }
    if let Some(done) = current.take() {
        altsets.push(done);
    }

    Device { card, device, altsets }
}

pub fn parse_hw_params(text: &str) -> Option<Negotiated> {
    let mut format = SampleFormat::Unknown;
    let mut rate = 0u32;
    let mut channels = 0u32;
    let mut period_size = 0u64;
    let mut buffer_size = 0u64;

    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("format:") {
            format = SampleFormat::parse(rest);
        } else if let Some(rest) = trimmed.strip_prefix("rate:") {
            rate = rest
                .split_whitespace()
                .next()
                .and_then(|r| r.parse().ok())
                .unwrap_or(0);
        } else if let Some(rest) = trimmed.strip_prefix("channels:") {
            channels = rest.trim().parse().unwrap_or(0);
        } else if let Some(rest) = trimmed.strip_prefix("period_size:") {
            period_size = rest.trim().parse().unwrap_or(0);
        } else if let Some(rest) = trimmed.strip_prefix("buffer_size:") {
            buffer_size = rest.trim().parse().unwrap_or(0);
        }
    }

    if rate == 0 {
        return None;
    }
    Some(Negotiated { format, rate, channels, period_size, buffer_size })
}

/// Frecuencia real que el kernel está clockeando, del `Momentary freq` de
/// `stream0`. Es la prueba de nivel 3: lo que el DAC efectivamente recibe.
pub fn parse_momentary_freq(text: &str) -> Option<f64> {
    for line in text.lines() {
        let Some(idx) = line.find("Momentary freq") else { continue };
        let tail = &line[idx..];
        let Some(eq) = tail.find('=') else { continue };
        let after = tail[eq + 1..].trim_start();
        let token = after.split_whitespace().next()?;
        return token.parse::<f64>().ok();
    }
    None
}

fn read_to_string(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok()
}

pub fn scan(root: &Path) -> Vec<Card> {
    let Some(cards_text) = read_to_string(&root.join("cards")) else {
        return Vec::new();
    };
    let mut cards = parse_cards(&cards_text);
    for card in cards.iter_mut() {
        let dir = root.join(format!("card{}", card.index));
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let Some(rest) = name.strip_prefix("stream") else { continue };
            let Ok(device) = rest.parse::<u32>() else { continue };
            if let Some(text) = read_to_string(&entry.path()) {
                card.devices.push(parse_stream(card.index, device, &text));
            }
        }
        card.devices.sort_by_key(|d| d.device);
    }
    cards
}

pub fn scan_proc() -> Vec<Card> {
    scan(Path::new(PROC_ASOUND))
}

pub fn read_negotiated_in(root: &Path, card: u32, device: u32) -> Option<Negotiated> {
    let path = root.join(format!("card{card}/pcm{device}p/sub0/hw_params"));
    parse_hw_params(&read_to_string(&path)?)
}

pub fn read_negotiated(card: u32, device: u32) -> Option<Negotiated> {
    read_negotiated_in(Path::new(PROC_ASOUND), card, device)
}

pub fn read_momentary_freq_in(root: &Path, card: u32, device: u32) -> Option<f64> {
    let path = root.join(format!("card{card}/stream{device}"));
    parse_momentary_freq(&read_to_string(&path)?)
}

pub fn read_status_in(root: &Path, card: u32, device: u32) -> Option<Status> {
    let path = root.join(format!("card{card}/pcm{device}p/sub0/status"));
    Some(parse_status(&read_to_string(&path)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CARDS: &str = "\
 0 [PCH            ]: HDA-Intel - HDA Intel PCH
                      HDA Intel PCH at 0xa0710000 irq 52
 1 [Q1             ]: USB-Audio - FiiO Q1
                      GuangZhou FiiO Electronics Co.,Ltd FiiO Q1 at usb-0000:00:14.0-2, high speed
";

    const STREAM0: &str = "\
FiiO Q1 at usb-0000:00:14.0-2, high speed : USB Audio

Playback:
  Status: Stop
  Interface 1
    Altset 1
    Format: S32_LE
    Channels: 2
    Endpoint: 0x01 (1 OUT) (ASYNC)
    Rates: 44100, 48000, 88200, 96000, 176400, 192000, 352800, 384000
    Data packet interval: 125 us
    Bits: 32
    Channel map: FL FR
    Sync Endpoint: 0x81 (1 IN)
    Feedback Format = 16.16
    Altset 2
    Format: S32_LE
    Channels: 2
    Endpoint: 0x01 (1 OUT) (ASYNC)
    Rates: 44100, 48000, 88200, 96000, 176400, 192000, 352800, 384000
    Bits: 32
    Altset 3
    Format: DSD_U32_BE
    Channels: 2
    Endpoint: 0x01 (1 OUT) (ASYNC)
    Rates: 44100, 48000, 88200, 96000, 176400, 192000, 352800, 384000
    Bits: 32

Capture:
  Interface 2
    Altset 1
    Format: S16_LE
    Channels: 1
    Endpoint: 0x82 (1 IN)
    Rates: 48000
";

    const HW_PARAMS: &str = "\
access: MMAP_INTERLEAVED
format: S32_LE
subformat: STD
channels: 2
rate: 44100 (44100/1)
period_size: 4096
buffer_size: 16384
";

    fn fixture() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "aurum-probe-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(dir.join("card1/pcm0p/sub0")).unwrap();
        fs::write(dir.join("cards"), CARDS).unwrap();
        fs::write(dir.join("card1/stream0"), STREAM0).unwrap();
        fs::write(dir.join("card1/pcm0p/sub0/hw_params"), HW_PARAMS).unwrap();
        fs::write(dir.join("card1/pcm0p/sub0/status"), "closed\n").unwrap();
        dir
    }

    #[test]
    fn parses_cards_with_short_name_and_description() {
        let cards = parse_cards(CARDS);
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].index, 0);
        assert_eq!(cards[0].id, "PCH");
        assert_eq!(cards[0].name, "HDA Intel PCH");
        assert_eq!(cards[1].id, "Q1");
        assert_eq!(cards[1].name, "FiiO Q1");
        assert!(cards[1].description.starts_with("GuangZhou"));
        assert!(cards[1].description.ends_with("high speed"));
        assert_eq!(cards[1].hw_name(0), "hw:CARD=Q1,DEV=0");
    }

    #[test]
    fn ignores_garbage_and_headers() {
        assert!(parse_cards("").is_empty());
        assert!(parse_cards("---\nno cards\n").is_empty());
        assert!(parse_hw_params("closed\n").is_none());
        assert!(parse_momentary_freq("no freq here").is_none());
        let dev = parse_stream(0, 0, "");
        assert!(dev.altsets.is_empty());
        assert!(!dev.has_altsets());
    }

    #[test]
    fn separates_playback_from_capture() {
        let dev = parse_stream(1, 0, STREAM0);
        assert_eq!(dev.altsets.len(), 4);
        assert_eq!(dev.playback_altsets().count(), 3);
        assert_eq!(dev.formats(), vec![SampleFormat::S32Le, SampleFormat::DsdU32Be]);
        let capture: Vec<&Altset> = dev.altsets.iter().filter(|a| !a.playback).collect();
        assert_eq!(capture.len(), 1);
        assert_eq!(capture[0].format, SampleFormat::S16Le);
        assert_eq!(capture[0].channels, 1);
    }

    #[test]
    fn parses_altsets_and_formats() {
        let dev = parse_stream(1, 0, STREAM0);
        assert!(dev.has_native_dsd());
        assert_eq!(dev.rates_for(SampleFormat::DsdU32Be).last().copied(), Some(384_000));
    }

    #[test]
    fn dsd_rates_map_to_carrier() {
        let dev = parse_stream(1, 0, STREAM0);
        assert!(dev.supports_dsd_rate(2_822_400)); // DSD64 -> 88200
        assert!(dev.supports_dsd_rate(5_644_800)); // DSD128 -> 176400
        assert!(dev.supports_dsd_rate(11_289_600)); // DSD256 -> 352800
        assert!(!dev.supports_dsd_rate(22_579_200)); // DSD512 -> 705600
    }

    #[test]
    fn dsd_divisors() {
        assert_eq!(SampleFormat::DsdU32Be.dsd_divisor(), Some(32));
        assert_eq!(SampleFormat::DsdU16Le.dsd_divisor(), Some(16));
        assert_eq!(SampleFormat::DsdU8.dsd_divisor(), Some(8));
        assert_eq!(SampleFormat::S32Le.dsd_divisor(), None);
        assert!(SampleFormat::DsdU32Be.is_dsd());
        assert!(!SampleFormat::S32Le.is_dsd());
    }

    #[test]
    fn s24_le_counts_24_not_32() {
        assert_eq!(SampleFormat::S24Le.bits(), Some(24));
        assert_eq!(SampleFormat::S24Le.container_bits(), Some(24));
        assert_eq!(SampleFormat::S32Le.container_bits(), Some(32));
    }

    #[test]
    fn picks_smallest_safe_container() {
        let only_s32 = [SampleFormat::S32Le];
        assert_eq!(pick_pcm_format(&only_s32, 24), Some(SampleFormat::S32Le));
        assert_eq!(pick_pcm_format(&only_s32, 16), Some(SampleFormat::S32Le));
        let rich = [SampleFormat::S16Le, SampleFormat::S24_3Le, SampleFormat::S32Le];
        assert_eq!(pick_pcm_format(&rich, 16), Some(SampleFormat::S16Le));
        assert_eq!(pick_pcm_format(&rich, 24), Some(SampleFormat::S24_3Le));
        assert_eq!(pick_pcm_format(&rich, 32), Some(SampleFormat::S32Le));
        assert_eq!(pick_pcm_format(&[], 24), None);
    }

    #[test]
    fn parses_negotiated_and_freq() {
        let neg = parse_hw_params(HW_PARAMS).unwrap();
        assert_eq!(neg.format, SampleFormat::S32Le);
        assert_eq!(neg.rate, 44_100);
        assert_eq!(neg.channels, 2);
        assert_eq!(neg.period_size, 4096);
        assert_eq!(neg.buffer_size, 16_384);

        assert_eq!(parse_momentary_freq("Momentary freq = 44098 Hz (0x5.6230)"), Some(44_098.0));
        assert_eq!(
            parse_momentary_freq("    Momentary freq = 176400 Hz (0x16.0a)"),
            Some(176_400.0)
        );
    }

    #[test]
    fn parses_status() {
        assert_eq!(parse_status("closed\n"), Status::Closed);
        assert_eq!(parse_status("state: RUNNING\n"), Status::Running);
        assert_eq!(parse_status("state: SETUP\n"), Status::Setup);
        assert_eq!(parse_status("raro"), Status::Unknown);
    }

    #[test]
    fn scans_tree_and_reads_running_state() {
        let root = fixture();
        let cards = scan(&root);
        assert_eq!(cards.len(), 2);
        assert!(cards[1].devices[0].has_native_dsd());

        let neg = read_negotiated_in(&root, 1, 0).unwrap();
        assert_eq!(neg.rate, 44_100);
        assert_eq!(read_status_in(&root, 1, 0), Some(Status::Closed));
        assert_eq!(read_momentary_freq_in(&root, 1, 0), None);
        assert_eq!(read_negotiated_in(&root, 9, 9), None);

        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn format_names_roundtrip() {
        for f in [SampleFormat::S16Le, SampleFormat::DsdU32Be, SampleFormat::Special] {
            assert_eq!(SampleFormat::parse(f.as_str()), f);
        }
        assert_eq!(SampleFormat::parse("nonsense"), SampleFormat::Unknown);
    }
}
