// src/verdict.rs
//! Veredicto de ruta de señal. La regla que ordena todo: la severidad sale
//! de lo medido, nunca de lo configurado. Sin medición no hay verde.
//!
//! Sobre las tasas: `carrier_rate` es la que el dispositivo debe correr
//! (tasa del archivo en PCM, portadora en DoP, tasa/divisor en nativo) y es
//! contra ella que se comparan negociación y medición. `dsd_rate` es la tasa
//! DSD del archivo (DSD64 = 2_822_400) y solo sirve para el perfil.
#![allow(dead_code)]

use crate::probe::SampleFormat;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    BitPerfect,
    Degraded,
    NotBitPerfect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    SharedServer,
    PlugHw,
    UnknownRate,
    Unmeasured,
    Resampled,
    SoftwareVolume,
    ReplayGain,
    DspActive,
    DsdToPcm,
    DopInsteadOfNative,
    DsdRateDegraded,
    BitDepthPadded,
    BitDepthTruncated,
}

impl Reason {
    pub fn code(self) -> &'static str {
        match self {
            Self::SharedServer => "shared_server",
            Self::PlugHw => "plug_hw",
            Self::UnknownRate => "unknown_rate",
            Self::Unmeasured => "unmeasured",
            Self::Resampled => "resampled",
            Self::SoftwareVolume => "software_volume",
            Self::ReplayGain => "replay_gain",
            Self::DspActive => "dsp_active",
            Self::DsdToPcm => "dsd_to_pcm",
            Self::DopInsteadOfNative => "dop_instead_of_native",
            Self::DsdRateDegraded => "dsd_rate_degraded",
            Self::BitDepthPadded => "bit_depth_padded",
            Self::BitDepthTruncated => "bit_depth_truncated",
        }
    }

    pub fn severity(self) -> Severity {
        match self {
            Self::BitDepthPadded => Severity::BitPerfect,
            Self::SharedServer
            | Self::PlugHw
            | Self::Unmeasured
            | Self::DopInsteadOfNative
            | Self::DsdRateDegraded => Severity::Degraded,
            Self::UnknownRate
            | Self::Resampled
            | Self::SoftwareVolume
            | Self::ReplayGain
            | Self::DspActive
            | Self::DsdToPcm
            | Self::BitDepthTruncated => Severity::NotBitPerfect,
        }
    }

    pub fn describe_es(self) -> &'static str {
        match self {
            Self::SharedServer => "sale por PipeWire, no por el DAC",
            Self::PlugHw => "el dispositivo es un plugin, no hw:",
            Self::UnknownRate => "no se pudo negociar ninguna tasa",
            Self::Unmeasured => "sin medición de la frecuencia real",
            Self::Resampled => "remuestreado: la tasa no coincide con el archivo",
            Self::SoftwareVolume => "volumen por software fuera de la unidad",
            Self::ReplayGain => "ReplayGain activo",
            Self::DspActive => "DSP activo en la ruta",
            Self::DsdToPcm => "DSD convertido a PCM",
            Self::DopInsteadOfNative => "DoP cuando el DAC acepta nativo",
            Self::DsdRateDegraded => "esa tasa DSD está marcada degradada en el DAC",
            Self::BitDepthPadded => "relleno de ceros hasta la palabra del dispositivo",
            Self::BitDepthTruncated => "truncado: el contenedor es más angosto que el archivo",
        }
    }

    pub fn describe_en(self) -> &'static str {
        match self {
            Self::SharedServer => "routed through PipeWire, not the DAC",
            Self::PlugHw => "device is a plugin, not hw:",
            Self::UnknownRate => "no rate could be negotiated",
            Self::Unmeasured => "no measurement of the real rate",
            Self::Resampled => "resampled: rate does not match the file",
            Self::SoftwareVolume => "software volume away from unity",
            Self::ReplayGain => "ReplayGain active",
            Self::DspActive => "DSP active in the path",
            Self::DsdToPcm => "DSD converted to PCM",
            Self::DopInsteadOfNative => "DoP although the DAC accepts native",
            Self::DsdRateDegraded => "that DSD rate is marked degraded on this DAC",
            Self::BitDepthPadded => "zero-padded to the device word",
            Self::BitDepthTruncated => "truncated: container narrower than the file",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DsdOutput {
    None,
    Pcm,
    Dop,
    Native,
}

/// Portadora DoP de una tasa DSD: 16 bits DSD por muestra de 24.
pub fn carrier_for_dop(dsd_rate: u32) -> Option<u32> {
    if dsd_rate % 16 == 0 { Some(dsd_rate / 16) } else { None }
}

/// Tasa ALSA de DSD nativo: bits DSD por muestra según el formato.
pub fn carrier_for_native(dsd_rate: u32, divisor: u32) -> Option<u32> {
    if divisor > 0 && dsd_rate % divisor == 0 { Some(dsd_rate / divisor) } else { None }
}

#[derive(Clone, Debug)]
pub struct Facts {
    pub exclusive: bool,
    pub hw_device: bool,
    /// Tasa que el dispositivo debe correr. Ver la nota del módulo.
    pub carrier_rate: u32,
    /// Tasa DSD del archivo, solo si `dsd_source`.
    pub dsd_rate: Option<u32>,
    pub source_bits: u32,
    pub negotiated_rate: Option<u32>,
    pub measured_rate: Option<f64>,
    pub written_format: Option<SampleFormat>,
    pub dsd_source: bool,
    pub dsd_output: DsdOutput,
    pub native_dsd_available: bool,
    pub software_volume_db: f64,
    pub replay_gain: bool,
    pub dsp_active: bool,
    pub rate_degraded: bool,
}

impl Default for Facts {
    /// Ruta ideal: exclusiva, hw:, misma tasa, 24 bits en contenedor de 24,
    /// sin volumen ni DSP, medición presente. Los tests la degradan.
    fn default() -> Self {
        Self {
            exclusive: true,
            hw_device: true,
            carrier_rate: 44_100,
            dsd_rate: None,
            source_bits: 24,
            negotiated_rate: Some(44_100),
            measured_rate: Some(44_100.0),
            written_format: Some(SampleFormat::S24_3Le),
            dsd_source: false,
            dsd_output: DsdOutput::None,
            native_dsd_available: false,
            software_volume_db: 0.0,
            replay_gain: false,
            dsp_active: false,
            rate_degraded: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PathVerdict {
    severity: Severity,
    reasons: Vec<Reason>,
}

impl PathVerdict {
    pub fn severity(&self) -> Severity {
        self.severity
    }

    pub fn reasons(&self) -> &[Reason] {
        &self.reasons
    }

    pub fn is_bit_perfect(&self) -> bool {
        self.severity == Severity::BitPerfect
    }

    pub fn lines_es(&self) -> Vec<String> {
        self.reasons.iter().map(|r| r.describe_es().to_string()).collect()
    }

    pub fn lines_en(&self) -> Vec<String> {
        self.reasons.iter().map(|r| r.describe_en().to_string()).collect()
    }
}

const TOLERANCE: f64 = 0.002;

fn close(measured: f64, wanted: u32) -> bool {
    let wanted = wanted as f64;
    (measured - wanted).abs() <= wanted * TOLERANCE
}

pub fn assess(facts: &Facts) -> PathVerdict {
    let mut reasons: Vec<Reason> = Vec::new();
    let mut push = |r: Reason| {
        if !reasons.contains(&r) {
            reasons.push(r);
        }
    };

    if !facts.hw_device {
        push(Reason::PlugHw);
    }
    if !facts.exclusive {
        push(Reason::SharedServer);
    }
    if facts.carrier_rate == 0 {
        push(Reason::UnknownRate);
    }
    match facts.negotiated_rate {
        None => push(Reason::UnknownRate),
        Some(rate) if rate != facts.carrier_rate => push(Reason::Resampled),
        Some(_) => {}
    }
    match facts.measured_rate {
        None => push(Reason::Unmeasured),
        Some(m) if !close(m, facts.carrier_rate) => push(Reason::Resampled),
        Some(_) => {}
    }
    if facts.software_volume_db.abs() > 0.01 {
        push(Reason::SoftwareVolume);
    }
    if facts.replay_gain {
        push(Reason::ReplayGain);
    }
    if facts.dsp_active {
        push(Reason::DspActive);
    }
    if facts.dsd_source {
        match facts.dsd_output {
            DsdOutput::Pcm => push(Reason::DsdToPcm),
            DsdOutput::Dop if facts.native_dsd_available => push(Reason::DopInsteadOfNative),
            _ => {}
        }
    }
    if facts.rate_degraded {
        push(Reason::DsdRateDegraded);
    }
    if let Some(fmt) = facts.written_format {
        if let Some(bits) = fmt.bits() {
            if bits < facts.source_bits {
                push(Reason::BitDepthTruncated);
            } else if bits > facts.source_bits {
                push(Reason::BitDepthPadded);
            }
        }
    }

    let severity = reasons
        .iter()
        .map(|r| r.severity())
        .max()
        .unwrap_or(Severity::BitPerfect);

    PathVerdict { severity, reasons }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ideal_path_is_bit_perfect() {
        let v = assess(&Facts::default());
        assert!(v.is_bit_perfect());
        assert!(v.reasons().is_empty());
    }

    #[test]
    fn padding_alone_stays_bit_perfect() {
        let mut f = Facts::default();
        f.source_bits = 16;
        f.written_format = Some(SampleFormat::S32Le);
        let v = assess(&f);
        assert!(v.is_bit_perfect());
        assert_eq!(v.reasons(), &[Reason::BitDepthPadded]);
        assert_eq!(v.lines_es().len(), 1);
        assert_eq!(v.lines_en().len(), 1);
    }

    #[test]
    fn s24_le_for_24_bits_is_neither_padded_nor_truncated() {
        let mut f = Facts::default();
        f.source_bits = 24;
        f.written_format = Some(SampleFormat::S24Le);
        assert!(assess(&f).reasons().is_empty());
    }

    #[test]
    fn truncation_is_red() {
        let mut f = Facts::default();
        f.source_bits = 24;
        f.written_format = Some(SampleFormat::S16Le);
        let v = assess(&f);
        assert_eq!(v.severity(), Severity::NotBitPerfect);
        assert!(v.reasons().contains(&Reason::BitDepthTruncated));
        assert!(!v.reasons().contains(&Reason::BitDepthPadded));
    }

    #[test]
    fn rate_mismatch_is_not_bit_perfect() {
        let mut f = Facts::default();
        f.negotiated_rate = Some(48_000);
        let v = assess(&f);
        assert_eq!(v.severity(), Severity::NotBitPerfect);
        assert!(v.reasons().contains(&Reason::Resampled));
    }

    #[test]
    fn measured_mismatch_is_not_bit_perfect() {
        let mut f = Facts::default();
        f.measured_rate = Some(48_000.0);
        let v = assess(&f);
        assert_eq!(v.severity(), Severity::NotBitPerfect);
        assert!(v.reasons().contains(&Reason::Resampled));
    }

    #[test]
    fn measured_within_tolerance_is_fine() {
        let mut f = Facts::default();
        f.measured_rate = Some(44_098.0);
        assert!(assess(&f).is_bit_perfect());
    }

    #[test]
    fn zero_carrier_is_unknown_rate() {
        let mut f = Facts::default();
        f.carrier_rate = 0;
        f.negotiated_rate = Some(44_100);
        assert!(assess(&f).reasons().contains(&Reason::UnknownRate));
    }

    #[test]
    fn shared_is_degraded_not_red() {
        let mut f = Facts::default();
        f.exclusive = false;
        let v = assess(&f);
        assert_eq!(v.severity(), Severity::Degraded);
        assert!(v.reasons().contains(&Reason::SharedServer));
    }

    #[test]
    fn plugin_name_is_degraded() {
        let mut f = Facts::default();
        f.hw_device = false;
        assert_eq!(assess(&f).severity(), Severity::Degraded);
    }

    #[test]
    fn unmeasured_is_never_green() {
        let mut f = Facts::default();
        f.measured_rate = None;
        let v = assess(&f);
        assert!(!v.is_bit_perfect());
        assert!(v.reasons().contains(&Reason::Unmeasured));
    }

    #[test]
    fn any_volume_away_from_unity_is_red() {
        for db in [-6.0, 3.0, 0.5, -0.02] {
            let mut f = Facts::default();
            f.software_volume_db = db;
            let v = assess(&f);
            assert_eq!(v.severity(), Severity::NotBitPerfect, "db={db}");
            assert!(v.reasons().contains(&Reason::SoftwareVolume), "db={db}");
        }
    }

    #[test]
    fn unity_volume_is_green() {
        let mut f = Facts::default();
        f.software_volume_db = 0.0;
        assert!(assess(&f).is_bit_perfect());
    }

    #[test]
    fn replaygain_and_dsp_are_red() {
        for mutate in [
            (|f: &mut Facts| f.replay_gain = true) as fn(&mut Facts),
            |f: &mut Facts| f.dsp_active = true,
        ] {
            let mut f = Facts::default();
            mutate(&mut f);
            assert_eq!(assess(&f).severity(), Severity::NotBitPerfect);
        }
    }

    #[test]
    fn dsd_to_pcm_is_red() {
        let mut f = Facts::default();
        f.dsd_source = true;
        f.dsd_rate = Some(2_822_400);
        f.dsd_output = DsdOutput::Pcm;
        assert_eq!(assess(&f).severity(), Severity::NotBitPerfect);
    }

    #[test]
    fn dop_with_native_available_is_degraded() {
        let mut f = Facts::default();
        f.dsd_source = true;
        f.dsd_rate = Some(5_644_800);
        f.carrier_rate = carrier_for_dop(5_644_800).unwrap();
        f.negotiated_rate = Some(f.carrier_rate);
        f.measured_rate = Some(f.carrier_rate as f64);
        f.dsd_output = DsdOutput::Dop;
        f.native_dsd_available = true;
        let v = assess(&f);
        assert_eq!(v.severity(), Severity::Degraded);
        assert!(v.reasons().contains(&Reason::DopInsteadOfNative));
    }

    #[test]
    fn dop_without_native_is_fine() {
        let mut f = Facts::default();
        f.dsd_source = true;
        f.dsd_rate = Some(2_822_400);
        f.carrier_rate = carrier_for_dop(2_822_400).unwrap();
        f.negotiated_rate = Some(f.carrier_rate);
        f.measured_rate = Some(f.carrier_rate as f64);
        f.dsd_output = DsdOutput::Dop;
        assert!(assess(&f).is_bit_perfect());
    }

    #[test]
    fn dop_carrier_does_not_trip_resampled() {
        let mut f = Facts::default();
        f.dsd_source = true;
        f.dsd_rate = Some(5_644_800);
        f.carrier_rate = 352_800;
        f.negotiated_rate = Some(352_800);
        f.measured_rate = Some(352_800.0);
        f.dsd_output = DsdOutput::Dop;
        let v = assess(&f);
        assert!(!v.reasons().contains(&Reason::Resampled));
    }

    #[test]
    fn native_carrier_and_dop_carrier_are_right() {
        assert_eq!(carrier_for_dop(2_822_400), Some(176_400));
        assert_eq!(carrier_for_dop(5_644_800), Some(352_800));
        assert_eq!(carrier_for_dop(7), None);
        assert_eq!(carrier_for_native(2_822_400, 32), Some(88_200));
        assert_eq!(carrier_for_native(11_289_600, 32), Some(352_800));
        assert_eq!(carrier_for_native(2_822_400, 0), None);
        assert_eq!(carrier_for_native(7, 32), None);
    }

    #[test]
    fn degraded_rate_is_degraded() {
        let mut f = Facts::default();
        f.rate_degraded = true;
        assert_eq!(assess(&f).severity(), Severity::Degraded);
    }

    #[test]
    fn reasons_are_deduped_and_coded() {
        let mut f = Facts::default();
        f.negotiated_rate = Some(48_000);
        f.measured_rate = Some(48_000.0);
        let v = assess(&f);
        assert_eq!(v.reasons().iter().filter(|r| **r == Reason::Resampled).count(), 1);
        assert_eq!(Reason::Resampled.code(), "resampled");
    }

    #[test]
    fn severity_is_ordered() {
        assert!(Severity::NotBitPerfect > Severity::Degraded);
        assert!(Severity::Degraded > Severity::BitPerfect);
    }

    #[test]
    fn lossy_pick_below_source_bits_is_red() {
        let mut f = Facts::default();
        f.source_bits = 24;
        f.written_format = crate::probe::pick_pcm_format_lossy(&[SampleFormat::S16Le], 24);
        assert_eq!(f.written_format, Some(SampleFormat::S16Le));
        let v = assess(&f);
        assert_eq!(v.severity(), Severity::NotBitPerfect);
        assert!(v.reasons().contains(&Reason::BitDepthTruncated));
    }
}
