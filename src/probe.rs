// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (C) 2026 Orozco Sergio Sebastián — https://github.com/SSOROZCO/AURUM
// Parte de AURUM. Hecho en Mendoza, Argentina. Mate, los Andes y buen oído.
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

pub const CANONICAL_RATES: [u32; 10] = [
    44100, 48000, 88200, 96000, 176400, 192000, 352800, 384000, 705600, 768000,
];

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

    /// Bits significativos que el formato transporta: 16, 24 o 32.
    ///
    /// Es el único dato que el veredicto compara contra los bits del archivo. No
    /// dice nada sobre justificado ni sobre ancho de palabra: eso lo resuelve el
    /// empaquetador.
    ///
    /// `S24_LE` lleva sus 24 bits en los tres bytes bajos de la palabra de 32 y
    /// deja el byte alto sin usar. Por eso devuelve 24 y no 32, y un origen de 24
    /// bits escrito ahí no es relleno. `S32_LE` es palabra completa de 32: un
    /// origen de 24 escrito ahí va desplazado 8 bits a la izquierda y sí cuenta
    /// como relleno, `BitDepthPadded`.
    ///
    /// `None` en DSD, cuyo ancho útil es un bit por muestra, y en `Unknown`.
    pub fn bits(self) -> Option<u32> {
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

/// Primer formato que aguanta `bits` sin truncar. `None` si ningún formato
/// disponible alcanza.
pub fn pick_pcm_format(available: &[SampleFormat], bits: u32) -> Option<SampleFormat> {
    let order: &[SampleFormat] = if bits <= 16 {
        &[
            SampleFormat::S16Le,
            SampleFormat::S24_3Le,
            SampleFormat::S24Le,
            SampleFormat::S32Le,
            SampleFormat::S32Be,
        ]
    } else if bits <= 24 {
        &[
            SampleFormat::S24_3Le,
            SampleFormat::S24Le,
            SampleFormat::S32Le,
            SampleFormat::S32Be,
        ]
    } else if bits <= 32 {
        &[SampleFormat::S32Le, SampleFormat::S32Be]
    } else {
        &[]
    };
    order.iter().copied().find(|f| available.contains(f))
}

/// Elige el mejor contenedor disponible: sin pérdida si alguno alcanza,
/// el más grande si ninguno alcanza. Es el descarte explícito.
///
/// Principio que gobierna la escalera de salida entera: AURUM nunca deja al
/// usuario sin escuchar y nunca le miente sobre lo que está escuchando. Si el
/// DAC no acepta DSD nativo ni DoP, CRIBA convierte a PCM y la pantalla lo
/// dice. El usuario escucha su álbum igual, ve que está en PCM, investiga su
/// DAC y entiende que el límite es el hardware, no el reproductor. Truncar es
/// el último recurso antes del silencio, y el veredicto queda rojo y visible.
///
/// Por eso solo devuelve `None` si no hay ni un formato PCM disponible: prefiere
/// perder bits antes que perder audio.
pub fn pick_pcm_format_lossy(available: &[SampleFormat], bits: u32) -> Option<SampleFormat> {
    pick_pcm_format(available, bits).or_else(|| {
        // Respaldo, por ancho de palabra. Solo PCM.
        [
            SampleFormat::S32Le,
            SampleFormat::S32Be,
            SampleFormat::S24Le,
            SampleFormat::S24_3Le,
            SampleFormat::S16Le,
        ]
        .into_iter()
        .find(|f| available.contains(f))
    })
}

/// Tasas que un altset declara, tal como las imprime el kernel: lista
/// discreta, rango continuo, o las dos cosas en la misma línea
/// (`Rates: 44100, 48000, 8000 - 96000 (continuous)`).
///
/// `contains` es exacto y responde por el rango: no se expande nada acá,
/// porque expandir inventa tasas que el dispositivo nunca anunció y borra las
/// impares que sí acepta.
///
/// `candidates()` es la otra pregunta: la intersección del rango con
/// `CANONICAL_RATES`, para que la escalera tenga algo que intentar. Lo que
/// devuelve son **candidatas**, no tasas anunciadas, y así hay que leerlo en
/// cada llamador.
///
/// Un rango continuo por sí solo nunca vuelve verde una ruta: la tasa
/// negociada se sigue midiendo contra `Momentary freq` y comparando con la del
/// archivo.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rates {
    pub discrete: Vec<u32>,
    /// Piso y techo, ambos incluidos.
    pub range: Option<(u32, u32)>,
}

impl Rates {
    /// Lee lo que sigue a `Rates:`.
    pub fn parse(raw: &str) -> Self {
        let mut discrete = Vec::new();
        let mut range = None;
        for item in raw.split(',') {
            if let Some((low, high)) = item.split_once('-') {
                let low = low.trim().parse::<u32>().ok();
                let high = high
                    .split_whitespace()
                    .next()
                    .and_then(|h| h.parse::<u32>().ok());
                if let (Some(low), Some(high)) = (low, high) {
                    if low > 0 && low <= high {
                        range = Some((low, high));
                    }
                }
            } else if let Ok(rate) = item.trim().parse::<u32>() {
                if rate > 0 {
                    discrete.push(rate);
                }
            }
        }
        Self { discrete, range }
    }

    pub fn contains(&self, rate: u32) -> bool {
        self.discrete.contains(&rate)
            || self
                .range
                .is_some_and(|(low, high)| (low..=high).contains(&rate))
    }

    pub fn max(&self) -> Option<u32> {
        self.discrete
            .iter()
            .copied()
            .chain(self.range.map(|(_, high)| high))
            .max()
    }

    pub fn is_continuous(&self) -> bool {
        self.range.is_some()
    }

    pub fn candidates(&self) -> Vec<u32> {
        let mut v = self.discrete.clone();
        if let Some((low, high)) = self.range {
            v.extend(
                CANONICAL_RATES
                    .iter()
                    .copied()
                    .filter(|r| (low..=high).contains(r)),
            );
        }
        v.sort_unstable();
        v.dedup();
        v
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Altset {
    pub index: u32,
    pub playback: bool,
    pub format: SampleFormat,
    pub channels: u32,
    pub rates: Rates,
}

impl Altset {
    pub fn supports(&self, rate: u32, format: SampleFormat) -> bool {
        self.format == format && self.rates.contains(rate)
    }

    pub fn max_rate(&self) -> Option<u32> {
        self.rates.max()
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
            .flat_map(|a| a.rates.candidates())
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
        self.playback_altsets()
            .any(|a| match a.format.dsd_divisor() {
                Some(div) if div > 0 && dsd_rate % div == 0 => a.rates.contains(dsd_rate / div),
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

/// Estado de un subdispositivo abierto, como lo nombra el kernel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenState {
    Setup,
    Prepared,
    Running,
    Paused,
    Draining,
    Xrun,
    Suspended,
    Disconnected,
    Unknown(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    Closed,
    Open(OpenState),
}

impl Status {
    pub fn is_free(&self) -> bool {
        matches!(self, Self::Closed)
    }

    /// Todo lo que no es `Closed`: lo que no entendemos cuenta como ocupado.
    pub fn is_held(&self) -> bool {
        !self.is_free()
    }

    pub fn is_flowing(&self) -> bool {
        matches!(self, Self::Open(OpenState::Running))
    }

    pub fn is_dead(&self) -> bool {
        matches!(self, Self::Open(OpenState::Disconnected))
    }
}

/// Lee `.../status`. El estado está en la primera línea; las demás (dueño,
/// punteros, demoras) no interesan acá.
pub fn parse_status(text: &str) -> Status {
    let line = text.lines().next().unwrap_or("").trim();
    let state = line.strip_prefix("state:").unwrap_or(line).trim();
    let open = match state {
        "closed" => return Status::Closed,
        "SETUP" => OpenState::Setup,
        "PREPARED" => OpenState::Prepared,
        "RUNNING" => OpenState::Running,
        "PAUSED" => OpenState::Paused,
        "DRAINING" => OpenState::Draining,
        "XRUN" => OpenState::Xrun,
        "SUSPENDED" => OpenState::Suspended,
        "DISCONNECTED" => OpenState::Disconnected,
        other => OpenState::Unknown(other.to_string()),
    };
    Status::Open(open)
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
        let Some(open) = trimmed.find('[') else {
            continue;
        };
        let Some(close_rel) = trimmed[open..].find(']') else {
            continue;
        };
        let close = open + close_rel;
        let Some(colon_rel) = trimmed[close..].find(':') else {
            continue;
        };
        let Ok(index) = trimmed[..open].trim().parse::<u32>() else {
            continue;
        };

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
            let index = rest
                .split_whitespace()
                .next()
                .and_then(|n| n.parse().ok())
                .unwrap_or(0);
            current = Some(Altset {
                index,
                playback,
                format: SampleFormat::Unknown,
                channels: 0,
                rates: Rates::parse(""),
            });
            continue;
        }
        let Some(alt) = current.as_mut() else {
            continue;
        };
        if let Some(rest) = trimmed.strip_prefix("Format:") {
            alt.format = SampleFormat::parse(rest);
        } else if let Some(rest) = trimmed.strip_prefix("Channels:") {
            alt.channels = rest.trim().parse().unwrap_or(0);
        } else if let Some(rest) = trimmed.strip_prefix("Rates:") {
            alt.rates = Rates::parse(rest);
        }
    }
    if let Some(done) = current.take() {
        altsets.push(done);
    }

    Device {
        card,
        device,
        altsets,
    }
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
    Some(Negotiated {
        format,
        rate,
        channels,
        period_size,
        buffer_size,
    })
}

/// Lo que el `hw_params` de un dispositivo informa. `None`: no está.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeviceParams {
    pub rate: Option<u32>,
    pub format: Option<SampleFormat>,
}

/// Como `parse_hw_params`, pero sin descartar todo si falta la tasa. Un
/// dispositivo cerrado (`closed`) no informa nada.
pub fn parse_device_hw_params(text: &str) -> DeviceParams {
    let mut out = DeviceParams::default();
    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("format:") {
            out.format = Some(SampleFormat::parse(rest));
        } else if let Some(rest) = line.strip_prefix("rate:") {
            out.rate = rest.split_whitespace().next().and_then(|r| r.parse().ok());
        }
    }
    out
}

/// Frecuencia real que el kernel está clockeando, del `Momentary freq` de
/// `stream0`. Es la prueba de nivel 3: lo que el DAC efectivamente recibe.
pub fn parse_momentary_freq(text: &str) -> Option<f64> {
    for line in text.lines() {
        let Some(idx) = line.find("Momentary freq") else {
            continue;
        };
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
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let Some(rest) = name.strip_prefix("stream") else {
                continue;
            };
            let Ok(device) = rest.parse::<u32>() else {
                continue;
            };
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

/// `None` si el archivo no se puede leer: es "sin información", no "libre".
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
        assert_eq!(
            dev.formats(),
            vec![SampleFormat::S32Le, SampleFormat::DsdU32Be]
        );
        let capture: Vec<&Altset> = dev.altsets.iter().filter(|a| !a.playback).collect();
        assert_eq!(capture.len(), 1);
        assert_eq!(capture[0].format, SampleFormat::S16Le);
        assert_eq!(capture[0].channels, 1);
    }

    #[test]
    fn parses_altsets_and_formats() {
        let dev = parse_stream(1, 0, STREAM0);
        assert!(dev.has_native_dsd());
        assert_eq!(
            dev.rates_for(SampleFormat::DsdU32Be).last().copied(),
            Some(384_000)
        );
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
        assert_eq!(SampleFormat::S32Le.bits(), Some(32));
    }

    #[test]
    fn picks_smallest_safe_container() {
        let only_s32 = [SampleFormat::S32Le];
        assert_eq!(pick_pcm_format(&only_s32, 24), Some(SampleFormat::S32Le));
        assert_eq!(pick_pcm_format(&only_s32, 16), Some(SampleFormat::S32Le));
        let rich = [
            SampleFormat::S16Le,
            SampleFormat::S24_3Le,
            SampleFormat::S32Le,
        ];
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

        assert_eq!(
            parse_momentary_freq("Momentary freq = 44098 Hz (0x5.6230)"),
            Some(44_098.0)
        );
        assert_eq!(
            parse_momentary_freq("    Momentary freq = 176400 Hz (0x16.0a)"),
            Some(176_400.0)
        );
    }

    #[test]
    fn parses_status() {
        assert_eq!(parse_status("closed\n"), Status::Closed);
        assert_eq!(
            parse_status("state: RUNNING\n"),
            Status::Open(OpenState::Running)
        );
        assert_eq!(
            parse_status("state: SETUP\n"),
            Status::Open(OpenState::Setup)
        );
        assert_eq!(
            parse_status("raro"),
            Status::Open(OpenState::Unknown("raro".to_string()))
        );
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
        for f in [
            SampleFormat::S16Le,
            SampleFormat::DsdU32Be,
            SampleFormat::Special,
        ] {
            assert_eq!(SampleFormat::parse(f.as_str()), f);
        }
        assert_eq!(SampleFormat::parse("nonsense"), SampleFormat::Unknown);
    }

    fn continuous() -> Rates {
        Rates::parse(" 8000 - 96000 (continuous)")
    }

    fn device_with(rates: Rates) -> Device {
        let altset = Altset {
            index: 1,
            playback: true,
            format: SampleFormat::DsdU32Be,
            channels: 2,
            rates,
        };
        Device {
            card: 1,
            device: 0,
            altsets: vec![altset],
        }
    }

    #[test]
    fn continuous_rates_answer_by_range() {
        let r = continuous();
        assert!(r.contains(44_100) && r.contains(96_000));
        assert!(!r.contains(176_400));
        assert_eq!(r.max(), Some(96_000));
        assert!(r.is_continuous());
    }

    #[test]
    fn rates_for_lists_candidates_inside_range() {
        let text = "Altset 1\nFormat: S32_LE\nRates: 8000 - 96000 (continuous)\n";
        let rates = parse_stream(0, 0, text).rates_for(SampleFormat::S32Le);
        assert!(rates.contains(&88_200) && rates.contains(&96_000));
        assert!(!rates.contains(&176_400));
    }

    #[test]
    fn mixed_line_keeps_list_and_range() {
        let r = Rates::parse(" 44100, 48000, 8000 - 96000 (continuous)");
        assert_eq!(r.discrete, vec![44_100, 48_000]);
        assert_eq!(r.range, Some((8_000, 96_000)));
        assert!(r.contains(44_100)); // por la lista
        assert!(r.contains(11_025)); // solo por el rango
        assert_eq!(r.candidates(), vec![44_100, 48_000, 88_200, 96_000]);
    }

    #[test]
    fn dsd_rates_over_continuous_range() {
        let dev = device_with(continuous());
        assert!(dev.supports_dsd_rate(2_822_400));
        assert!(!dev.supports_dsd_rate(11_289_600));
    }

    #[test]
    fn empty_rates_are_harmless() {
        let r = Rates::parse("");
        assert!(!r.contains(44_100));
        assert_eq!(r.max(), None);
        assert!(!r.is_continuous());
        assert!(r.candidates().is_empty());
    }

    #[test]
    fn bits_per_format() {
        use SampleFormat::*;
        for (format, bits) in [
            (S16Le, 16),
            (S24_3Le, 24),
            (S24Le, 24),
            (S32Le, 32),
            (S32Be, 32),
        ] {
            assert_eq!(format.bits(), Some(bits), "{format:?}");
        }
        for format in [DsdU8, DsdU16Le, DsdU16Be, DsdU32Le, DsdU32Be, Unknown] {
            assert_eq!(format.bits(), None, "{format:?}");
        }
    }

    #[test]
    fn lossy_pick_is_explicit() {
        use SampleFormat::*;
        assert_eq!(pick_pcm_format(&[S16Le], 32), None);
        assert_eq!(pick_pcm_format_lossy(&[S16Le], 32), Some(S16Le));
        assert_eq!(pick_pcm_format_lossy(&[], 24), None);
        assert_eq!(
            pick_pcm_format_lossy(&[DsdU32Be, Special, Unknown], 24),
            None
        );
        assert_eq!(
            pick_pcm_format_lossy(&[DsdU32Be, S32Be, S32Le], 24),
            Some(S32Le)
        );
    }

    #[test]
    fn every_state_parses_with_and_without_prefix() {
        use OpenState::*;
        assert_eq!(parse_status("closed\n"), Status::Closed);
        assert_eq!(parse_status("state: closed\n"), Status::Closed);
        for (word, state) in [
            ("SETUP", Setup),
            ("PREPARED", Prepared),
            ("RUNNING", Running),
            ("PAUSED", Paused),
            ("DRAINING", Draining),
            ("XRUN", Xrun),
            ("SUSPENDED", Suspended),
            ("DISCONNECTED", Disconnected),
        ] {
            let expected = Status::Open(state);
            assert_eq!(parse_status(&format!("{word}\n")), expected);
            assert_eq!(parse_status(&format!("state: {word}\n")), expected);
        }
        // El archivo real trae más líneas después del estado.
        let real = "state: RUNNING\nowner_pid   : 1234\ntrigger_time: 1.5\n";
        assert_eq!(parse_status(real), Status::Open(Running));
    }

    #[test]
    fn free_held_flowing_and_dead() {
        let closed = parse_status("closed\n");
        assert!(closed.is_free() && !closed.is_held());
        assert!(!closed.is_flowing() && !closed.is_dead());
        for word in [
            "RUNNING",
            "PAUSED",
            "PREPARED",
            "SETUP",
            "DRAINING",
            "XRUN",
            "SUSPENDED",
        ] {
            let s = parse_status(word);
            assert!(s.is_held() && !s.is_free() && !s.is_dead(), "{word}");
            assert_eq!(s.is_flowing(), word == "RUNNING", "{word}");
        }
        let gone = parse_status("DISCONNECTED");
        assert!(gone.is_held() && gone.is_dead() && !gone.is_flowing());
        for raw in ["WEIRD", ""] {
            let s = parse_status(raw);
            assert_eq!(s, Status::Open(OpenState::Unknown(raw.to_string())));
            assert!(s.is_held(), "{raw:?}");
        }
    }

    #[test]
    fn missing_status_file_is_no_information() {
        let root = std::env::temp_dir().join("aurum-probe-no-existe");
        assert_eq!(read_status_in(&root, 1, 0), None);
    }

    #[test]
    fn lossy_pick_delegates_when_something_fits() {
        use SampleFormat::*;
        assert_eq!(pick_pcm_format_lossy(&[S16Le, S32Le], 16), Some(S16Le));
        assert_eq!(pick_pcm_format_lossy(&[S16Le, S32Le], 24), Some(S32Le));
        assert_eq!(pick_pcm_format_lossy(&[S16Le], 16), Some(S16Le));
        assert_eq!(pick_pcm_format_lossy(&[Special, S16Le], 16), Some(S16Le));
        assert_eq!(pick_pcm_format_lossy(&[], 16), None);
    }

    #[test]
    fn lossy_pick_falls_back_by_word_width() {
        use SampleFormat::*;
        assert_eq!(pick_pcm_format_lossy(&[S16Le, S24Le], 32), Some(S24Le));
        assert_eq!(pick_pcm_format_lossy(&[S24_3Le, S24Le], 32), Some(S24Le));
    }

    #[test]
    fn parses_device_hw_params_and_closed() {
        let p = parse_device_hw_params(
            "access: MMAP_INTERLEAVED\nformat: S32_LE\nrate: 48000 (48000/1)\n",
        );
        assert_eq!(p.rate, Some(48_000));
        assert_eq!(p.format, Some(SampleFormat::S32Le));
        assert_eq!(parse_device_hw_params("closed\n"), DeviceParams::default());
    }
}
