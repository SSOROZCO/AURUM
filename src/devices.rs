// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (C) 2026 Orozco Sergio Sebastián — https://github.com/SSOROZCO/AURUM
// Parte de AURUM. Hecho en Mendoza, Argentina. Mate, los Andes y buen oído.
// src/devices.rs
//! Qué PCM de salida hay y qué acepta cada uno. Sale de `/proc/asound`, y el
//! número de serie de sysfs: no abre ningún PCM, así que no ocupa `hw:` ni
//! deja historial.
#![allow(dead_code)]

use std::path::Path;

use crate::hal::{Caps, DevicePath, DopRates, FormatRates, RateInterval, RateSet};
use crate::probe::{Altset, Device, SampleFormat, scan};
use crate::profile::{DeviceIdent, DeviceKey, DeviceProfile, RateVerdict, Serial};

/// Las tarjetas en sysfs, donde `cardN/device` es la interfaz USB.
pub const SYS_SOUND: &str = "/sys/class/sound";

/// Un PCM de reproducción. El perfil es por dispositivo: los PCM de una misma
/// tarjeta lo comparten.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutputDevice {
    pub ident: DeviceIdent,
    /// Índice ALSA. Vale solo para este sondeo.
    pub card: u32,
    pub device: u32,
    pub card_name: String,
    /// Cómo llama ALSA a este PCM. Solo es un rótulo: cambia solo (el nombre
    /// de un monitor HDMI) y no entra en la identidad.
    pub pcm_name: Option<String>,
    pub path: DevicePath,
    /// `None`: la tarjeta no publica descriptores (no es USB). Capacidad
    /// desconocida.
    pub descriptors: Option<Device>,
}

impl OutputDevice {
    pub fn key(&self) -> DeviceKey {
        self.ident.key()
    }

    /// `None` si la capacidad no se conoce.
    pub fn caps(&self, profile: &DeviceProfile) -> Option<Caps> {
        let mut caps = caps(self.descriptors.as_ref()?, profile)?;
        // Sin identidad USB legible no se ven las tasas que se midieron mal:
        // ni nativo ni DoP.
        if self.ident.usbid.is_none() || matches!(self.ident.serial, Serial::Unreadable(_)) {
            caps.native_rates.clear();
            caps.dop = DopRates::default();
        }
        Some(caps)
    }
}

/// Las tasas DSD del perfil cuyo veredicto de DoP cumple `keep`.
fn dop_rates(profile: &DeviceProfile, keep: impl Fn(RateVerdict) -> bool) -> Vec<u32> {
    profile
        .dop
        .iter()
        .filter(|&(_, &v)| keep(v))
        .map(|(&rate, _)| rate)
        .collect()
}

/// `cardN/usbid`, por ejemplo `2972:0035`. Cualquier otra cosa no sirve.
fn read_usbid(card: &Path) -> Option<String> {
    let text = std::fs::read_to_string(card.join("usbid")).ok()?;
    let id = text.trim().to_ascii_lowercase();
    let hex = |part: &str| part.len() == 4 && part.chars().all(|c| c.is_ascii_hexdigit());
    let (vendor, product) = id.split_once(':')?;
    (hex(vendor) && hex(product)).then_some(id)
}

/// La serie está en el dispositivo USB, el padre de la interfaz a la que
/// apunta `cardN/device`. El `..` lo resuelve el kernel después del enlace.
fn read_serial(sys_root: &Path, card: u32) -> Serial {
    let path = sys_root.join(format!("card{card}/device/../serial"));
    match std::fs::read(path) {
        Ok(bytes) => Serial::parse(&String::from_utf8_lossy(&bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Serial::Absent,
        Err(e) => Serial::Unreadable(e.to_string()),
    }
}

fn info_field<'a>(info: &'a str, key: &str) -> Option<&'a str> {
    info.lines()
        .find_map(|line| line.strip_prefix(key))
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

/// `id` y `name` de `cardN/pcmMp/info`, los mismos que muestra `aplay -l`.
/// Leerlo no abre el PCM. `None` si no se puede leer.
fn read_pcm_name(card: &Path, device: u32) -> Option<String> {
    let info = std::fs::read_to_string(card.join(format!("pcm{device}p/info"))).ok()?;
    match (info_field(&info, "id: "), info_field(&info, "name: ")) {
        (Some(id), Some(name)) if id != name => Some(format!("{id} · {name}")),
        (Some(one), _) | (None, Some(one)) => Some(one.to_string()),
        (None, None) => None,
    }
}

pub fn enumerate(root: &Path, sys_root: &Path) -> Vec<OutputDevice> {
    let mut out = Vec::new();
    for card in scan(root) {
        let dir = root.join(format!("card{}", card.index));
        let usbid = read_usbid(&dir);
        let ident = DeviceIdent {
            card_id: card.id.clone(),
            serial: match usbid {
                Some(_) => read_serial(sys_root, card.index),
                None => Serial::Absent,
            },
            usbid,
        };
        let mut numbers: Vec<u32> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let name = e.file_name();
                name.to_str()?
                    .strip_prefix("pcm")?
                    .strip_suffix('p')?
                    .parse()
                    .ok()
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
                ident: ident.clone(),
                card: card.index,
                device,
                card_name: card.name.clone(),
                pcm_name: read_pcm_name(&dir, device),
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
/// PCM. Cada formato lleva solo las tasas de sus propios altsets.
pub fn caps(descriptors: &Device, profile: &DeviceProfile) -> Option<Caps> {
    let pcm: Vec<&Altset> = descriptors
        .playback_altsets()
        .filter(|a| a.format.bits().is_some() && a.channels > 0)
        .collect();

    let mut formats: Vec<FormatRates> = Vec::new();
    for alt in &pcm {
        let mut rates: Vec<RateInterval> = alt
            .rates
            .discrete
            .iter()
            .map(|&r| RateInterval::single(r))
            .collect();
        if let Some((min, max)) = alt.rates.range {
            rates.push(RateInterval { min, max, step: 1 });
        }
        if rates.is_empty() {
            continue;
        }
        match formats.iter_mut().find(|f| f.format == alt.format) {
            Some(known) => known.rates.0.extend(rates),
            None => formats.push(FormatRates {
                format: alt.format,
                rates: RateSet(rates),
            }),
        }
    }
    formats.sort_unstable_by_key(|f| f.format);
    for f in &mut formats {
        f.rates.0.sort_unstable_by_key(|i| (i.min, i.max));
        f.rates.0.dedup();
    }

    let max_channels = pcm.iter().map(|a| a.channels).max()?;
    if formats.is_empty() {
        return None;
    }
    let mut native_rates: Vec<u32> = descriptors
        .playback_altsets()
        .filter(|a| a.format == SampleFormat::DsdU32Be && a.channels >= 2)
        .flat_map(|a| a.rates.candidates())
        .collect();
    native_rates.sort_unstable();
    native_rates.dedup();
    Some(Caps {
        formats,
        max_channels,
        native_rates,
        dop: DopRates {
            confirmed: dop_rates(profile, |v| v == RateVerdict::Clean),
            rejected: dop_rates(profile, |v| {
                matches!(v, RateVerdict::Degraded | RateVerdict::Unsupported)
            }),
        },
        // Sin `usbid` o con la serie ilegible, `OutputDevice::caps` quita las
        // tasas DSD: la clave no tiene las medidas y una `Degraded` se vería
        // como `Untested`.
        native_dsd: descriptors.has_native_dsd(),
        // El probe no las conoce: salen de lo que se midió y guardó.
        degraded_dsd_rates: profile
            .dsd_native
            .iter()
            .filter(|(_, v)| **v == RateVerdict::Degraded)
            .map(|(&rate, _)| rate)
            .collect(),
        // Solo lo lee `FakeSink`. `AlsaSink` mide `Momentary freq` del
        // `stream` en `Running`, y el verde sale del readback de `hw_params`.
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
        fs::write(root.join("card1/usbid"), "2972:0035\n").unwrap();
        root
    }

    /// Árbol sysfs falso con la forma del real: `cardN/device` es un enlace a
    /// la interfaz y la serie está un nivel más arriba. Devuelve la raíz de
    /// las tarjetas. `card1` tiene serie.
    pub(crate) fn sys(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("aurum-sys-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for card in 0..4 {
            let interface = root.join(format!("usb/{card}/{card}:1.0"));
            let entry = root.join(format!("sound/card{card}"));
            fs::create_dir_all(&interface).unwrap();
            fs::create_dir_all(&entry).unwrap();
            std::os::unix::fs::symlink(interface, entry.join("device")).unwrap();
        }
        fs::write(root.join("usb/1/serial"), "FA101293\n").unwrap();
        root.join("sound")
    }

    #[test]
    fn serial_is_read_through_the_device_link() {
        let proc = proc("serial");
        fs::write(proc.join("card2/usbid"), "2972:0035\n").unwrap();
        let sys = sys("serial");
        // La PCH no es USB: aunque hubiera un archivo, no se lee.
        fs::write(sys.join("../usb/0/serial"), "NOLEER1\n").unwrap();
        let found = enumerate(&proc, &sys);
        let keys: Vec<String> = found.iter().map(|d| d.key().as_str().to_string()).collect();
        assert_eq!(
            keys,
            ["CARD=PCH", "USB=2972:0035:FA101293", "USB=2972:0035"]
        );
        assert_eq!(found[2].ident.serial, Serial::Absent);
    }

    #[test]
    fn bad_serials_never_reach_the_key() {
        let proc = proc("bad-serial");
        let sys = sys("bad-serial");
        let serial = |raw: &[u8]| {
            fs::write(sys.join("../usb/1/serial"), raw).unwrap();
            enumerate(&proc, &sys)[1].clone()
        };
        for generic in [
            "0000",
            "00000001",
            "12345678",
            "0123456789ABCDEF",
            "ffffffff",
        ] {
            let found = serial(generic.as_bytes());
            assert_eq!(
                found.ident.serial,
                Serial::Generic(generic.into()),
                "{generic}"
            );
            assert_eq!(found.key().as_str(), "USB=2972:0035");
        }
        let long = "A1".repeat(64);
        for bad in [
            &b""[..],
            b"  \n",
            b"AB CD",
            b"AB\0CD",
            b"\xff\xfe",
            long.as_bytes(),
        ] {
            let found = serial(bad);
            assert!(matches!(found.ident.serial, Serial::Invalid(_)), "{bad:?}");
            assert_eq!(found.key().as_str(), "USB=2972:0035");
        }
        assert_eq!(serial(b"A:b+1_2\n").key().as_str(), "USB=2972:0035:A:b+1_2");
        // Está pero no se lee.
        fs::remove_file(sys.join("../usb/1/serial")).unwrap();
        fs::create_dir(sys.join("../usb/1/serial")).unwrap();
        let found = enumerate(&proc, &sys)[1].clone();
        assert!(matches!(found.ident.serial, Serial::Unreadable(_)));
    }

    #[test]
    fn lists_playback_devices_with_the_profile_key() {
        let found = enumerate(&proc("list"), &sys("list"));
        let keys: Vec<String> = found.iter().map(|d| d.key().as_str().to_string()).collect();
        assert_eq!(keys, ["CARD=PCH", "USB=2972:0035:FA101293", "CARD=Beta"]);
        assert_eq!(found[1].path.0, "hw:CARD=Alpha,DEV=0");
    }

    /// Lo que publica el kernel, recortado.
    fn info(id: &str, name: &str) -> String {
        format!(
            "card: 0\ndevice: 0\nstream: PLAYBACK\nid: {id}\nname: {name}\nsubname: subdevice #0\n"
        )
    }

    #[test]
    fn the_alsa_pcm_name_is_read_from_proc() {
        let root = proc("pcmname");
        fs::write(
            root.join("card0/pcm0p/info"),
            info("CS4206 Analog", "CS4206 Analog"),
        )
        .unwrap();
        fs::create_dir_all(root.join("card0/pcm3p")).unwrap();
        fs::write(root.join("card0/pcm3p/info"), info("HDMI 0", "Smart M50D")).unwrap();
        // Ilegible como texto: no se inventa nada.
        fs::write(root.join("card1/pcm0p/info"), [0xff, 0xfe]).unwrap();
        let names: Vec<Option<String>> = enumerate(&root, &sys("pcmname"))
            .into_iter()
            .map(|d| d.pcm_name)
            .collect();
        assert_eq!(
            names,
            [
                Some("CS4206 Analog".to_string()),
                Some("HDMI 0 · Smart M50D".to_string()),
                None,
                None,
            ]
        );
    }

    #[test]
    fn a_new_monitor_name_keeps_the_identity() {
        let root = proc("monitor");
        fs::write(root.join("card0/pcm0p/info"), info("HDMI 0", "Smart M50D")).unwrap();
        let on = enumerate(&root, &sys("monitor")).remove(0);
        fs::write(root.join("card0/pcm0p/info"), info("HDMI 0", "HDMI 0")).unwrap();
        let off = enumerate(&root, &sys("monitor")).remove(0);
        assert_eq!(off.pcm_name.as_deref(), Some("HDMI 0"));
        assert_ne!(on.pcm_name, off.pcm_name);
        assert_eq!(
            (&on.ident, on.device, &on.path),
            (&off.ident, off.device, &off.path)
        );
    }

    #[test]
    fn usbid_is_read_when_it_exists() {
        let root = proc("usbid");
        fs::write(root.join("card2/usbid"), "basura\n").unwrap();
        let ids: Vec<Option<String>> = enumerate(&root, &sys("usbid"))
            .into_iter()
            .map(|d| d.ident.usbid)
            .collect();
        assert_eq!(ids, [None, Some("2972:0035".to_string()), None]);
    }

    #[test]
    fn dsd_rates_need_a_readable_usb_identity() {
        let found = enumerate(&proc("dsd"), &sys("dsd"));
        let mut device = found
            .into_iter()
            .find(|d| d.descriptors.as_ref().is_some_and(Device::has_native_dsd))
            .unwrap();
        let blank = DeviceProfile::default();
        device.ident.usbid = Some("2972:0047".into());
        device.ident.serial = Serial::Usable("UNIDAD1".into());
        let known = device.caps(&blank).unwrap();
        // Los ocho canales del altset de prueba alcanzan para estéreo.
        assert_eq!(
            (known.native_rates, known.dop),
            (vec![352_800], DopRates::default())
        );
        device.ident.usbid = None;
        let unknown = device.caps(&blank).unwrap();
        assert_eq!(
            (unknown.native_rates, unknown.dop),
            (Vec::new(), DopRates::default())
        );
    }

    #[test]
    fn caps_come_from_the_pcm_altsets() {
        let found = enumerate(&proc("caps"), &sys("caps"));
        let caps = found[1].caps(&DeviceProfile::default()).unwrap();
        let formats: Vec<SampleFormat> = caps.formats.iter().map(|f| f.format).collect();
        assert_eq!(formats, [SampleFormat::S16Le, SampleFormat::S32Le]);
        assert_eq!(caps.formats_at(44_100), formats);
        // El rango es de S32: S16 no lo hereda.
        assert_eq!(caps.formats_at(22_050), [SampleFormat::S32Le]);
        // La portadora DSD y sus 8 canales no son PCM.
        assert!(!caps.has_rate(352_800));
        assert_eq!(caps.max_channels, 2);
        assert!(caps.native_dsd && !caps.momentary_available);
        assert!(caps.degraded_dsd_rates.is_empty());
    }

    #[test]
    fn caps_are_unknown_without_descriptors() {
        let found = enumerate(&proc("unknown"), &sys("unknown"));
        assert_eq!(found[0].caps(&DeviceProfile::default()), None);
    }

    #[test]
    fn degraded_rates_come_from_the_profile() {
        let found = enumerate(&proc("degraded"), &sys("degraded"));
        let mut profile = DeviceProfile::default();
        profile.dsd_native.insert(11_289_600, RateVerdict::Degraded);
        profile.dsd_native.insert(2_822_400, RateVerdict::Clean);
        let caps = found[1].caps(&profile).unwrap();
        assert_eq!(caps.degraded_dsd_rates, [11_289_600]);
    }

    #[test]
    fn only_confirmed_dop_reaches_the_caps_as_playable() {
        let device = enumerate(&proc("dop"), &sys("dop"))
            .into_iter()
            .find(|d| d.descriptors.as_ref().is_some_and(Device::has_native_dsd))
            .map(|mut d| {
                d.ident.usbid = Some("2972:0047".into());
                d.ident.serial = Serial::Usable("UNIDAD1".into());
                d
            })
            .unwrap();
        let mut profile = DeviceProfile::default();
        profile.dop.insert(2_822_400, RateVerdict::Clean);
        profile.dop.insert(5_644_800, RateVerdict::Degraded);
        profile.dop.insert(11_289_600, RateVerdict::Unsupported);
        profile.dop.insert(22_579_200, RateVerdict::Untested);
        let expected = DopRates {
            confirmed: vec![2_822_400],
            rejected: vec![5_644_800, 11_289_600],
        };
        assert_eq!(device.caps(&profile).unwrap().dop, expected);
    }
}
