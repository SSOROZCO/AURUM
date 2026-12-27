// src/devices.rs
//! Qué PCM de salida hay y qué acepta cada uno. Sale todo de `/proc/asound`:
//! no abre ningún PCM, así que no ocupa `hw:` ni deja historial.
#![allow(dead_code)]

use std::path::Path;

use crate::hal::{Caps, DevicePath, RateInterval, RateSet};
use crate::probe::{Altset, Device, SampleFormat, scan};
use crate::profile::{DeviceKey, DeviceProfile, RateVerdict};

/// Un PCM de reproducción. La clave del perfil es por tarjeta: los PCM de una
/// misma tarjeta comparten perfil.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputDevice {
    pub key: DeviceKey,
    /// Índice ALSA. Vale solo para este sondeo.
    pub card: u32,
    pub device: u32,
    pub card_name: String,
    pub path: DevicePath,
    /// `None`: la tarjeta no publica descriptores (no es USB). Capacidad
    /// desconocida.
    pub descriptors: Option<Device>,
}

impl OutputDevice {
    /// `None` si la capacidad no se conoce.
    pub fn caps(&self, profile: &DeviceProfile) -> Option<Caps> {
        caps(self.descriptors.as_ref()?, profile)
    }
}

pub fn enumerate(root: &Path) -> Vec<OutputDevice> {
    let mut out = Vec::new();
    for card in scan(root) {
        let dir = root.join(format!("card{}", card.index));
        let mut numbers: Vec<u32> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let name = e.file_name();
                name.to_str()?.strip_prefix("pcm")?.strip_suffix('p')?.parse().ok()
            })
            .collect();
        numbers.extend(
            card.devices
                .iter()
                .filter(|d| d.playback_altsets().next().is_some())
                .map(|d| d.device),
        );
        numbers.sort_unstable();
        numbers.dedup();
        for device in numbers {
            out.push(OutputDevice {
                key: DeviceKey::from_card(&card),
                card: card.index,
                device,
                card_name: card.name.clone(),
                path: DevicePath(card.hw_name(device)),
                descriptors: card.devices.iter().find(|d| d.device == device).cloned(),
            });
        }
    }
    out
}

/// Lo que los descriptores declaran, en la forma que consume la escalera.
///
/// Los altsets DSD no suman formatos ni tasas: las suyas son de portadora, no
/// PCM. `Caps` es plano, así que junta las tasas de todos los altsets PCM: una
/// combinación formato-tasa que no exista la rechaza el sink al preparar.
pub fn caps(descriptors: &Device, profile: &DeviceProfile) -> Option<Caps> {
    let pcm: Vec<&Altset> = descriptors
        .playback_altsets()
        .filter(|a| a.format.bits().is_some() && a.channels > 0)
        .collect();

    let mut formats: Vec<SampleFormat> = pcm.iter().map(|a| a.format).collect();
    formats.sort_unstable();
    formats.dedup();

    let mut rates: Vec<RateInterval> = Vec::new();
    for alt in &pcm {
        rates.extend(alt.rates.discrete.iter().map(|&r| RateInterval::single(r)));
        if let Some((min, max)) = alt.rates.range {
            rates.push(RateInterval { min, max, step: 1 });
        }
    }
    rates.sort_unstable_by_key(|i| (i.min, i.max));
    rates.dedup();

    let max_channels = pcm.iter().map(|a| a.channels).max()?;
    if rates.is_empty() {
        return None;
    }
    Some(Caps {
        formats,
        rates: RateSet(rates),
        max_channels,
        native_dsd: descriptors.has_native_dsd(),
        // El probe no las conoce: salen de lo que se midió y guardó.
        degraded_dsd_rates: profile
            .dsd_native
            .iter()
            .filter(|(_, v)| **v == RateVerdict::Degraded)
            .map(|(&rate, _)| rate)
            .collect(),
        // `Momentary freq` solo aparece con audio corriendo: acá no se midió.
        momentary_available: false,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    const CARDS: &str = "\
 0 [PCH            ]: HDA-Intel - HDA Intel PCH
                      HDA Intel PCH at 0xa0710000 irq 52
 1 [Alpha          ]: USB-Audio - Alpha DAC
                      Alpha DAC at usb-1, high speed
 2 [Beta           ]: USB-Audio - Beta DAC
                      Beta DAC at usb-2, high speed
 3 [Mic            ]: USB-Audio - Solo captura
                      Solo captura at usb-3
";

    const STREAM: &str = "\
Playback:
  Interface 1
    Altset 1
    Format: S16_LE
    Channels: 2
    Endpoint: 0x01 (1 OUT)
    Rates: 44100, 48000
    Altset 2
    Format: S32_LE
    Channels: 2
    Endpoint: 0x01 (1 OUT)
    Rates: 8000 - 96000 (continuous)
    Altset 3
    Format: DSD_U32_BE
    Channels: 8
    Endpoint: 0x01 (1 OUT)
    Rates: 352800
";

    const CAPTURE: &str = "\
Capture:
  Interface 1
    Altset 1
    Format: S16_LE
    Channels: 1
    Endpoint: 0x82 (1 IN)
    Rates: 48000
";

    /// Árbol falso con las cuatro tarjetas de `CARDS`.
    pub(crate) fn proc(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("aurum-dev-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for dir in ["card0/pcm0p", "card1/pcm0p", "card2/pcm0p", "card3/pcm0c"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        fs::write(root.join("cards"), CARDS).unwrap();
        fs::write(root.join("card1/stream0"), STREAM).unwrap();
        fs::write(root.join("card2/stream0"), STREAM).unwrap();
        fs::write(root.join("card3/stream0"), CAPTURE).unwrap();
        root
    }

    #[test]
    fn lists_playback_devices_with_the_profile_key() {
        let found = enumerate(&proc("list"));
        let keys: Vec<&str> = found.iter().map(|d| d.key.as_str()).collect();
        assert_eq!(keys, ["CARD=PCH", "CARD=Alpha", "CARD=Beta"]);
        assert_eq!(found[1].path.0, "hw:CARD=Alpha,DEV=0");
    }

    #[test]
    fn caps_come_from_the_pcm_altsets() {
        let found = enumerate(&proc("caps"));
        let caps = found[1].caps(&DeviceProfile::default()).unwrap();
        assert_eq!(caps.formats, [SampleFormat::S16Le, SampleFormat::S32Le]);
        assert!(caps.rates.contains(44_100) && caps.rates.contains(22_050));
        // La portadora DSD y sus 8 canales no son PCM.
        assert!(!caps.rates.contains(352_800));
        assert_eq!(caps.max_channels, 2);
        assert!(caps.native_dsd && !caps.momentary_available);
        assert!(caps.degraded_dsd_rates.is_empty());
    }

    #[test]
    fn caps_are_unknown_without_descriptors() {
        let found = enumerate(&proc("unknown"));
        assert_eq!(found[0].caps(&DeviceProfile::default()), None);
    }

    #[test]
    fn degraded_rates_come_from_the_profile() {
        let found = enumerate(&proc("degraded"));
        let mut profile = DeviceProfile::default();
        profile.dsd_native.insert(11_289_600, RateVerdict::Degraded);
        profile.dsd_native.insert(2_822_400, RateVerdict::Clean);
        let caps = found[1].caps(&profile).unwrap();
        assert_eq!(caps.degraded_dsd_rates, [11_289_600]);
    }
}
