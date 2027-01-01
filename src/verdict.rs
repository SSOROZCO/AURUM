// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (C) 2026 Orozco Sergio Sebastián — https://github.com/SSOROZCO/AURUM
// Parte de AURUM. Hecho en Mendoza, Argentina. Mate, los Andes y buen oído.
// src/verdict.rs
//! Veredicto de ruta de señal. La regla que ordena todo: la severidad sale
//! de lo medido, nunca de lo configurado. Sin medición no hay verde.
//!
//! Sobre las tasas: `carrier_rate` es la que el dispositivo debe correr
//! (tasa del archivo en PCM, portadora en DoP, tasa/divisor en nativo) y es
//! contra ella que se comparan negociación y medición. `dsd_rate` es la tasa
//! DSD del archivo (DSD64 = 2_822_400) y solo sirve para el perfil.
//!
//! Sobre los motivos: cada uno lleva su propio detalle y solo su línea lo
//! muestra. Un EBUSY de un intento no se imprime en motivos que no tienen nada
//! que ver. Los motivos de evento entran por `Facts::failures`, con el detalle
//! pegado al motivo, y quedan en el historial: no pintan la severidad mientras
//! haya una ruta viva. `RateUnstable` es condición medida, va por
//! `Facts::rate_unstable`.
#![allow(dead_code)]

use crate::probe::SampleFormat;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    BitPerfect,
    Degraded,
    NotBitPerfect,
}

/// Idioma del texto de pantalla. Inglés universal por defecto; LOSSLESS y LOSSY
/// quedan en inglés en los dos idiomas.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Lang {
    Es,
    #[default]
    En,
}

impl Severity {
    pub fn label(self, lang: Lang) -> &'static str {
        match (self, lang) {
            (Self::BitPerfect, _) => "BIT-PERFECT",
            (Self::Degraded, Lang::Es) => "DEGRADADO",
            (Self::Degraded, Lang::En) => "DEGRADED",
            (Self::NotBitPerfect, Lang::Es) => "NO BIT-PERFECT",
            (Self::NotBitPerfect, Lang::En) => "NOT BIT-PERFECT",
        }
    }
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
    DopUnconfirmed,
    DsdRateDegraded,
    BitDepthPadded,
    BitDepthTruncated,
    LossySource,
    InexactConversion,
    RateUnstable,
    DeviceReservedByOther,
    Preempted,
    DeviceBusy,
    DeviceGone,
    PackFailed,
    DeviceOpenFailed,
    RateRejected,
    FormatRejected,
    Xrun,
    IntegerViaFloat,
    IntegerViaFloatLossy,
    ReuseFailed,
    VolumeClipped,
    ServerClipping,
    Float64Narrowed,
}

impl Reason {
    pub const ALL: [Reason; 32] = [
        Reason::SharedServer,
        Reason::PlugHw,
        Reason::UnknownRate,
        Reason::Unmeasured,
        Reason::Resampled,
        Reason::SoftwareVolume,
        Reason::ReplayGain,
        Reason::DspActive,
        Reason::DsdToPcm,
        Reason::DopInsteadOfNative,
        Reason::DopUnconfirmed,
        Reason::DsdRateDegraded,
        Reason::BitDepthPadded,
        Reason::BitDepthTruncated,
        Reason::LossySource,
        Reason::InexactConversion,
        Reason::RateUnstable,
        Reason::DeviceReservedByOther,
        Reason::Preempted,
        Reason::DeviceBusy,
        Reason::DeviceGone,
        Reason::PackFailed,
        Reason::DeviceOpenFailed,
        Reason::RateRejected,
        Reason::FormatRejected,
        Reason::Xrun,
        Reason::IntegerViaFloat,
        Reason::IntegerViaFloatLossy,
        Reason::ReuseFailed,
        Reason::VolumeClipped,
        Reason::ServerClipping,
        Reason::Float64Narrowed,
    ];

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
            Self::DopUnconfirmed => "dop_unconfirmed",
            Self::DsdRateDegraded => "dsd_rate_degraded",
            Self::BitDepthPadded => "bit_depth_padded",
            Self::BitDepthTruncated => "bit_depth_truncated",
            Self::LossySource => "lossy_source",
            Self::InexactConversion => "inexact_conversion",
            Self::RateUnstable => "rate_unstable",
            Self::DeviceReservedByOther => "device_reserved_by_other",
            Self::Preempted => "preempted",
            Self::DeviceBusy => "device_busy",
            Self::DeviceGone => "device_gone",
            Self::PackFailed => "pack_failed",
            Self::DeviceOpenFailed => "device_open_failed",
            Self::RateRejected => "rate_rejected",
            Self::FormatRejected => "format_rejected",
            Self::Xrun => "xrun",
            Self::IntegerViaFloat => "integer_via_float",
            Self::IntegerViaFloatLossy => "integer_via_float_lossy",
            Self::ReuseFailed => "reuse_failed",
            Self::VolumeClipped => "volume_clipped",
            Self::ServerClipping => "server_clipping",
            Self::Float64Narrowed => "float_narrowed",
        }
    }

    pub fn severity(self) -> Severity {
        match self {
            Self::BitDepthPadded | Self::LossySource | Self::IntegerViaFloat => {
                Severity::BitPerfect
            }
            Self::SharedServer
            | Self::PlugHw
            | Self::Unmeasured
            | Self::DopInsteadOfNative
            | Self::DopUnconfirmed
            | Self::DsdRateDegraded
            | Self::DeviceReservedByOther
            | Self::Preempted
            | Self::DeviceBusy
            | Self::DeviceGone
            | Self::PackFailed
            | Self::DeviceOpenFailed
            | Self::ReuseFailed
            | Self::ServerClipping => Severity::Degraded,
            Self::UnknownRate
            | Self::Resampled
            | Self::SoftwareVolume
            | Self::ReplayGain
            | Self::DspActive
            | Self::DsdToPcm
            | Self::BitDepthTruncated
            | Self::InexactConversion
            | Self::RateUnstable
            | Self::RateRejected
            | Self::FormatRejected
            | Self::Xrun
            | Self::IntegerViaFloatLossy
            | Self::VolumeClipped
            | Self::Float64Narrowed => Severity::NotBitPerfect,
        }
    }

    pub fn describe_es(self) -> &'static str {
        match self {
            Self::SharedServer => "sale por PipeWire hacia el DAC",
            Self::PlugHw => "el dispositivo es un plugin, no hw:",
            Self::UnknownRate => "no se pudo negociar ninguna tasa",
            Self::Unmeasured => "sin medición de la frecuencia real",
            Self::Resampled => "remuestreado: la tasa no coincide con el archivo",
            Self::SoftwareVolume => "volumen por software fuera de la unidad",
            Self::ReplayGain => "ReplayGain activo",
            Self::DspActive => "DSP activo en la ruta",
            Self::DsdToPcm => "DSD convertido a PCM",
            Self::DopInsteadOfNative => "DoP cuando el DAC acepta nativo",
            Self::DopUnconfirmed => "DoP no está confirmado en este DAC",
            Self::DsdRateDegraded => "esa tasa DSD está marcada degradada en el DAC",
            Self::BitDepthPadded => "relleno de ceros hasta la palabra del dispositivo",
            Self::BitDepthTruncated => "truncado: el contenedor es más angosto que el archivo",
            Self::LossySource => "el archivo tiene pérdida; la ruta entregó exacto lo decodificado",
            Self::InexactConversion => "flotante a entero: la muestra no vuelve exacta",
            Self::RateUnstable => "la tasa medida no se mantiene estable",
            Self::DeviceReservedByOther => "el dispositivo está reservado por otro proceso",
            Self::Preempted => "otro reproductor tomó el dispositivo",
            Self::DeviceBusy => "el dispositivo está ocupado (EBUSY)",
            Self::DeviceGone => "el dispositivo desapareció",
            Self::PackFailed => "no se pudo empaquetar la muestra",
            Self::DeviceOpenFailed => "no se pudo abrir el dispositivo exclusivo",
            Self::RateRejected => "el dispositivo rechazó la tasa pedida",
            Self::FormatRejected => "el dispositivo rechazó el formato pedido",
            Self::Xrun => "corte de audio: el búfer se quedó sin datos (xrun)",
            Self::IntegerViaFloat => "entero vía flotante: la muestra vuelve exacta",
            Self::IntegerViaFloatLossy => "entero vía flotante: se pierde precisión",
            Self::ReuseFailed => "no se pudo reutilizar el dispositivo; se reabrió",
            Self::VolumeClipped => "el volumen saturó muestras",
            Self::ServerClipping => "PipeWire por encima del 100%: la señal se recorta",
            Self::Float64Narrowed => "float de 64 bits convertido a 32: se pierde precisión",
        }
    }

    pub fn describe_en(self) -> &'static str {
        match self {
            Self::SharedServer => "routed through PipeWire to the DAC",
            Self::PlugHw => "device is a plugin, not hw:",
            Self::UnknownRate => "no rate could be negotiated",
            Self::Unmeasured => "no measurement of the real rate",
            Self::Resampled => "resampled: rate does not match the file",
            Self::SoftwareVolume => "software volume away from unity",
            Self::ReplayGain => "ReplayGain active",
            Self::DspActive => "DSP active in the path",
            Self::DsdToPcm => "DSD converted to PCM",
            Self::DopInsteadOfNative => "DoP although the DAC accepts native",
            Self::DopUnconfirmed => "DoP is not confirmed on this DAC",
            Self::DsdRateDegraded => "that DSD rate is marked degraded on this DAC",
            Self::BitDepthPadded => "zero-padded to the device word",
            Self::BitDepthTruncated => "truncated: container narrower than the file",
            Self::LossySource => "lossy file; the path delivered exactly what was decoded",
            Self::InexactConversion => "float to integer: the sample does not round-trip",
            Self::RateUnstable => "measured rate is not stable",
            Self::DeviceReservedByOther => "device is reserved by another process",
            Self::Preempted => "another player took the device",
            Self::DeviceBusy => "device busy (EBUSY)",
            Self::DeviceGone => "device is gone",
            Self::PackFailed => "packing the sample failed",
            Self::DeviceOpenFailed => "exclusive open failed",
            Self::RateRejected => "the device rejected the requested rate",
            Self::FormatRejected => "the device rejected the requested format",
            Self::Xrun => "audio dropout: the buffer ran out of data (xrun)",
            Self::IntegerViaFloat => "integer via float: the sample round-trips",
            Self::IntegerViaFloatLossy => "integer via float: precision is lost",
            Self::ReuseFailed => "the device could not be reused; it was reopened",
            Self::VolumeClipped => "the volume clipped samples",
            Self::ServerClipping => "PipeWire above 100%: the signal clips",
            Self::Float64Narrowed => "64-bit float converted to 32-bit: precision is lost",
        }
    }

    pub fn describe(self, lang: Lang) -> &'static str {
        match lang {
            Lang::Es => self.describe_es(),
            Lang::En => self.describe_en(),
        }
    }
}

/// Margen alrededor de 0 dB que se toma como volumen máximo. El empaquetador
/// escala exactamente cuando el veredicto lo pinta: por eso es uno solo.
pub const UNITY_TOLERANCE_DB: f64 = 0.01;

/// Profundidad del origen, separada de la pérdida.
///
/// Un WAV f32 es lossless y no debe caer en `LossySource`. Que el archivo tenga
/// pérdida lo dice el códec, en `Facts::lossy_codec`, y solo eso lo dispara.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceDepth {
    Integer(u32),
    Float(u32),
}

impl SourceDepth {
    pub fn bits(self) -> u32 {
        match self {
            Self::Integer(bits) | Self::Float(bits) => bits,
        }
    }

    pub fn is_float(self) -> bool {
        matches!(self, Self::Float(_))
    }

    pub fn is_integer(self) -> bool {
        matches!(self, Self::Integer(_))
    }
}

/// Fallo de un intento de la escalera, con su detalle pegado.
#[derive(Clone, Debug, PartialEq)]
pub struct Failure {
    pub reason: Reason,
    pub detail: Option<String>,
}

impl Failure {
    pub fn new(reason: Reason) -> Self {
        Self {
            reason,
            detail: None,
        }
    }

    pub fn with_detail(reason: Reason, detail: impl Into<String>) -> Self {
        Self {
            reason,
            detail: Some(detail.into()),
        }
    }
}

/// Un motivo ya empujado, con su detalle y solo el suyo.
#[derive(Clone, Debug, PartialEq)]
pub struct Finding {
    pub reason: Reason,
    pub detail: Option<String>,
    /// Casi siempre la del motivo. `Unmeasured` puede bajar a nota verde.
    severity: Severity,
}

impl Finding {
    pub fn new(reason: Reason) -> Self {
        Self {
            reason,
            detail: None,
            severity: reason.severity(),
        }
    }

    pub fn with_detail(reason: Reason, detail: impl Into<String>) -> Self {
        Self {
            reason,
            detail: Some(detail.into()),
            severity: reason.severity(),
        }
    }

    pub fn severity(&self) -> Severity {
        self.severity
    }

    pub fn describe_es(&self) -> String {
        self.render_line(Lang::Es)
    }

    pub fn describe_en(&self) -> String {
        self.render_line(Lang::En)
    }

    pub fn render_line(&self, lang: Lang) -> String {
        // `SharedServer` sin detalle es sin nodo. Se arma acá para que salga
        // en el idioma pedido.
        if self.reason == Reason::SharedServer && self.detail.is_none() {
            // Sin nodo no se sabe adónde va: no se nombra el DAC.
            return match lang {
                Lang::Es => "sale por PipeWire: sin nodo fijado",
                Lang::En => "routed through PipeWire: no node pinned",
            }
            .to_string();
        }
        if self.reason == Reason::ServerClipping
            && let Some(percent) = &self.detail
        {
            return match lang {
                Lang::Es => {
                    format!("PipeWire en {percent}: por encima del 100% la señal se recorta")
                }
                Lang::En => format!("PipeWire at {percent}: above 100% the signal clips"),
            };
        }
        match &self.detail {
            Some(detail) if !detail.is_empty() => {
                format!("{}: {}", self.reason.describe(lang), detail)
            }
            _ => self.reason.describe(lang).to_string(),
        }
    }
}

impl From<Failure> for Finding {
    fn from(failure: Failure) -> Self {
        Self {
            reason: failure.reason,
            detail: failure.detail,
            severity: failure.reason.severity(),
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
    if dsd_rate % 16 == 0 {
        Some(dsd_rate / 16)
    } else {
        None
    }
}

/// Tasa ALSA de DSD nativo: bits DSD por muestra según el formato.
pub fn carrier_for_native(dsd_rate: u32, divisor: u32) -> Option<u32> {
    if divisor > 0 && dsd_rate % divisor == 0 {
        Some(dsd_rate / divisor)
    } else {
        None
    }
}

#[derive(Clone, Debug)]
pub struct Facts {
    pub exclusive: bool,
    pub hw_device: bool,
    /// Tasa que el dispositivo debe correr. Ver la nota del módulo.
    pub carrier_rate: u32,
    /// Tasa del archivo. En DSD es la portadora que ese camino necesita, no la
    /// tasa DSD cruda: si difiere de `carrier_rate`, hay remuestreo.
    pub file_rate: u32,
    /// Tasa DSD del archivo, solo si `dsd_source`.
    pub dsd_rate: Option<u32>,
    /// Profundidad del origen. La pérdida no vive acá.
    pub source_depth: SourceDepth,
    pub negotiated_rate: Option<u32>,
    pub measured_rate: Option<f64>,
    pub written_format: Option<SampleFormat>,
    pub dsd_source: bool,
    pub dsd_output: DsdOutput,
    pub native_dsd_available: bool,
    /// DoP se habría intentado y falta la confirmación del usuario.
    pub dop_unconfirmed: bool,
    pub software_volume_db: f64,
    pub replay_gain: bool,
    /// Ganancia de ReplayGain, si se conoce. `Some(0.0)` no pinta.
    pub replay_gain_db: Option<f64>,
    pub dsp_active: bool,
    /// Bandas activas del EQ. Cero bandas no pinta.
    pub eq_bands: u32,
    pub rate_degraded: bool,
    /// La tasa medida no se mantiene. Condición medida, no evento.
    pub rate_unstable: bool,
    /// Cortes contados en la ruta viva. Medición, no evento.
    pub xruns: u64,
    /// El códec del archivo tiene pérdida. Único disparador de `LossySource`.
    pub lossy_codec: bool,
    /// El origen era float de 64 bits y se convirtió a 32.
    pub source_narrowed: bool,
    /// Fallos de los intentos, cada uno con su detalle. Van al historial.
    pub failures: Vec<Failure>,
    /// Se perdió el testigo de la medición: ya no se puede confirmar la ruta.
    pub witness_lost: bool,
    /// La fuente viajó en flotante hasta la salida.
    pub source_through_float: bool,
    /// Nodo del servidor compartido, si se eligió uno. Detalle de `SharedServer`.
    pub server_node: Option<String>,
    /// Volumen del nodo de PipeWire en la escala del sistema (100 = unidad).
    /// Solo ruta compartida; `None` si no se pudo medir.
    pub server_volume_percent: Option<f64>,
    /// Muestras que el volumen por software tuvo que saturar.
    pub clipped_samples: u64,
}

impl Default for Facts {
    /// Ruta ideal: exclusiva, hw:, misma tasa, 24 bits en contenedor de 24,
    /// sin volumen ni DSP, medición presente. Los tests la degradan.
    fn default() -> Self {
        Self {
            exclusive: true,
            hw_device: true,
            carrier_rate: 44_100,
            file_rate: 44_100,
            dsd_rate: None,
            source_depth: SourceDepth::Integer(24),
            negotiated_rate: Some(44_100),
            measured_rate: Some(44_100.0),
            written_format: Some(SampleFormat::S24_3Le),
            dsd_source: false,
            dsd_output: DsdOutput::None,
            native_dsd_available: false,
            dop_unconfirmed: false,
            software_volume_db: 0.0,
            replay_gain: false,
            replay_gain_db: None,
            dsp_active: false,
            eq_bands: 0,
            rate_degraded: false,
            rate_unstable: false,
            xruns: 0,
            lossy_codec: false,
            source_narrowed: false,
            failures: Vec::new(),
            witness_lost: false,
            source_through_float: false,
            server_node: None,
            server_volume_percent: None,
            clipped_samples: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PathVerdict {
    severity: Severity,
    /// Solo la ruta viva: de acá salen la severidad y el titular.
    findings: Vec<Finding>,
    history: Vec<Finding>,
    /// Camino de un tema DSD en la ruta viva.
    dsd_path: DsdOutput,
    server_node: Option<String>,
}

impl PathVerdict {
    pub fn server_node(&self) -> Option<&str> {
        self.server_node.as_deref()
    }

    pub fn dsd_path(&self) -> DsdOutput {
        self.dsd_path
    }

    pub fn severity(&self) -> Severity {
        self.severity
    }

    pub fn findings(&self) -> &[Finding] {
        &self.findings
    }

    pub fn history(&self) -> &[Finding] {
        &self.history
    }

    pub fn reasons(&self) -> Vec<Reason> {
        self.findings.iter().map(|f| f.reason).collect()
    }

    pub fn is_bit_perfect(&self) -> bool {
        self.severity == Severity::BitPerfect
    }

    pub fn headline(&self, lang: Lang) -> &'static str {
        self.severity.label(lang)
    }

    pub fn lines(&self, lang: Lang) -> Vec<String> {
        self.findings.iter().map(|f| f.render_line(lang)).collect()
    }

    pub fn lines_es(&self) -> Vec<String> {
        self.lines(Lang::Es)
    }

    pub fn lines_en(&self) -> Vec<String> {
        self.lines(Lang::En)
    }

    /// Texto de pantalla. Nunca vacío. Ruta viva primero, historial aparte.
    pub fn render(&self, lang: Lang) -> String {
        let mut out = self.headline(lang).to_string();
        if self.findings.is_empty() {
            out.push('\n');
            out.push_str(match lang {
                Lang::Es => "ruta exacta, sin observaciones",
                Lang::En => "exact path, no remarks",
            });
        }
        for finding in &self.findings {
            out.push('\n');
            out.push_str(&finding.render_line(lang));
        }
        if !self.history.is_empty() {
            out.push('\n');
            out.push_str(HISTORY_SEPARATOR);
            out.push('\n');
            out.push_str(match lang {
                Lang::Es => "Historial de intentos",
                Lang::En => "Attempt history",
            });
            for finding in &self.history {
                out.push('\n');
                out.push_str(&finding.render_line(lang));
            }
        }
        out
    }
}

const HISTORY_SEPARATOR: &str = "────────";

const TOLERANCE: f64 = 0.002;

fn close(measured: f64, wanted: u32) -> bool {
    let wanted = wanted as f64;
    (measured - wanted).abs() <= wanted * TOLERANCE
}

fn findings_from(failures: &[Failure]) -> Vec<Finding> {
    let mut out: Vec<Finding> = Vec::new();
    for failure in failures {
        let finding = Finding::from(failure.clone());
        if !out.contains(&finding) {
            out.push(finding);
        }
    }
    out
}

fn worst(findings: &[Finding]) -> Severity {
    findings
        .iter()
        .map(|f| f.severity())
        .max()
        .unwrap_or(Severity::BitPerfect)
}

/// Veredicto cuando se agotó la escalera y no quedó ruta viva: es el único
/// caso en que un fallo pinta la severidad. Nunca sale verde ni vacío.
pub fn assess_exhausted(failures: &[Failure]) -> PathVerdict {
    let mut findings = findings_from(failures);
    if worst(&findings) == Severity::BitPerfect {
        findings.push(Finding::new(Reason::Unmeasured));
    }
    findings.sort_by(|a, b| b.severity().cmp(&a.severity()));
    let severity = worst(&findings);
    PathVerdict {
        severity,
        findings,
        history: Vec::new(),
        dsd_path: DsdOutput::None,
        server_node: None,
    }
}

pub fn assess(facts: &Facts) -> PathVerdict {
    let mut findings: Vec<Finding> = Vec::new();
    let mut push = |f: Finding| {
        if !findings.iter().any(|e| e.reason == f.reason) {
            findings.push(f);
        }
    };

    if !facts.hw_device {
        push(Finding::new(Reason::PlugHw));
    }
    if !facts.exclusive {
        push(match &facts.server_node {
            Some(node) => Finding::with_detail(Reason::SharedServer, node.clone()),
            None => Finding::new(Reason::SharedServer),
        });
    }
    if facts.carrier_rate == 0 {
        push(Finding::new(Reason::UnknownRate));
    }
    // Va antes que las otras causas de Resampled para que quede el detalle.
    // Con portadora 0 ya se informa UnknownRate: "→ 0 Hz" no aporta.
    if facts.carrier_rate != 0 && facts.file_rate != facts.carrier_rate {
        push(Finding::with_detail(
            Reason::Resampled,
            format!("{} → {} Hz", facts.file_rate, facts.carrier_rate),
        ));
    }
    match facts.negotiated_rate {
        None => push(Finding::new(Reason::UnknownRate)),
        Some(rate) if rate != facts.carrier_rate => push(Finding::new(Reason::Resampled)),
        Some(_) => {}
    }
    if let Some(m) = facts.measured_rate {
        if !close(m, facts.carrier_rate) {
            push(Finding::new(Reason::Resampled));
        }
    }
    // Sin medición, sin contenedor informado o sin testigo: se dice. Es nota
    // verde solo si contenedor y tasa negociada confirman la ruta.
    if facts.measured_rate.is_none() || facts.written_format.is_none() || facts.witness_lost {
        let confirmed = facts.written_format.is_some()
            && facts.negotiated_rate == Some(facts.carrier_rate)
            && !facts.witness_lost;
        let mut finding = Finding::new(Reason::Unmeasured);
        if confirmed {
            finding.severity = Severity::BitPerfect;
        }
        push(finding);
    }
    let scaled = facts.software_volume_db.abs() > UNITY_TOLERANCE_DB;
    if scaled {
        push(Finding::with_detail(
            Reason::SoftwareVolume,
            format!("{:+.1} dB", facts.software_volume_db),
        ));
    }
    // El servidor amplificando por encima de la unidad recorta antes del DAC.
    if !facts.exclusive
        && let Some(percent) = facts.server_volume_percent
        && percent > 100.5
    {
        push(Finding::with_detail(
            Reason::ServerClipping,
            format!("{percent:.0}%"),
        ));
    }
    if facts.clipped_samples > 0 {
        push(Finding::with_detail(
            Reason::VolumeClipped,
            facts.clipped_samples.to_string(),
        ));
    }
    let replay_gain_paints =
        facts.replay_gain && facts.replay_gain_db.map_or(true, |db| db.abs() > 0.01);
    if replay_gain_paints {
        push(Finding::new(Reason::ReplayGain));
    }
    if facts.dsp_active || facts.eq_bands > 0 {
        if facts.eq_bands > 0 {
            push(Finding::with_detail(
                Reason::DspActive,
                format!("{} EQ", facts.eq_bands),
            ));
        } else {
            push(Finding::new(Reason::DspActive));
        }
    }
    if facts.dsd_source {
        match facts.dsd_output {
            DsdOutput::Pcm => {
                push(Finding::new(Reason::DsdToPcm));
                // Con volumen bajo iba por CRIBA igual: no hay nada que avisar.
                if facts.dop_unconfirmed && facts.software_volume_db.abs() <= UNITY_TOLERANCE_DB {
                    push(Finding::new(Reason::DopUnconfirmed));
                }
            }
            DsdOutput::Dop if facts.native_dsd_available => {
                push(Finding::new(Reason::DopInsteadOfNative))
            }
            _ => {}
        }
    }
    if facts.rate_degraded {
        push(Finding::new(Reason::DsdRateDegraded));
    }
    if facts.rate_unstable {
        push(Finding::new(Reason::RateUnstable));
    }
    if facts.xruns > 0 {
        push(Finding::with_detail(Reason::Xrun, facts.xruns.to_string()));
    }
    // Profundidad: se decide por bits significativos, nunca por variante.
    // S24_LE y S32_LE rellenan exacto igual; lo que cambia es el empaquetado.
    if let Some(fmt) = facts.written_format {
        if let Some(bits) = fmt.bits() {
            let source = facts.source_depth.bits();
            if bits < source {
                push(Finding::with_detail(
                    Reason::BitDepthTruncated,
                    format!("{source} → {bits} bits"),
                ));
            // Con volumen la muestra usa la palabra entera: no hay ceros
            // abajo que anunciar.
            } else if bits > source && !scaled {
                push(Finding::with_detail(
                    Reason::BitDepthPadded,
                    // Sin palabras: el idioma lo pone la razón.
                    format!("{source} bits → {}", fmt.as_str()),
                ));
            } else if bits == source && facts.source_depth.is_float() && !facts.lossy_codec {
                push(Finding::new(Reason::InexactConversion));
            }
        }
    }
    // Entero que viajó en flotante: f32 tiene 24 bits de mantisa.
    if facts.source_through_float {
        if let SourceDepth::Integer(bits) = facts.source_depth {
            if bits > 24 {
                push(Finding::new(Reason::IntegerViaFloatLossy));
            } else if !scaled {
                // Con volumen la muestra ya no vuelve exacta.
                push(Finding::new(Reason::IntegerViaFloat));
            }
        }
    }
    if facts.source_narrowed {
        push(Finding::new(Reason::Float64Narrowed));
    }
    // Pérdida: la dice el códec, no la profundidad.
    if facts.lossy_codec {
        push(Finding::new(Reason::LossySource));
    }
    findings.sort_by(|a, b| b.severity().cmp(&a.severity()));

    // La severidad sale solo de la ruta viva: se calcula antes del historial.
    let severity = worst(&findings);
    let history = findings_from(&facts.failures);

    PathVerdict {
        severity,
        findings,
        history,
        dsd_path: if facts.dsd_source {
            facts.dsd_output
        } else {
            DsdOutput::None
        },
        server_node: facts.server_node.clone(),
    }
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
    fn padding_line_stays_in_one_language() {
        let mut f = Facts::default();
        f.source_depth = SourceDepth::Integer(16);
        f.written_format = Some(SampleFormat::S32Le);
        let v = assess(&f);
        assert_eq!(
            v.lines_es(),
            ["relleno de ceros hasta la palabra del dispositivo: 16 bits → S32_LE"]
        );
        assert_eq!(
            v.lines_en(),
            ["zero-padded to the device word: 16 bits → S32_LE"]
        );
    }

    #[test]
    fn padding_alone_stays_bit_perfect() {
        let mut f = Facts::default();
        f.source_depth = SourceDepth::Integer(16);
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
        f.source_depth = SourceDepth::Integer(24);
        f.written_format = Some(SampleFormat::S24Le);
        assert!(assess(&f).reasons().is_empty());
    }

    #[test]
    fn truncation_is_red() {
        let mut f = Facts::default();
        f.source_depth = SourceDepth::Integer(24);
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
    fn unmeasured_confirmed_is_a_green_note() {
        let mut f = Facts::default();
        f.measured_rate = None;
        let v = assess(&f);
        assert!(v.is_bit_perfect());
        assert_eq!(v.reasons(), &[Reason::Unmeasured]);
    }

    #[test]
    fn unmeasured_unconfirmed_blocks_green() {
        let mut f = Facts::default();
        f.measured_rate = None;
        f.written_format = None;
        let v = assess(&f);
        assert_eq!(v.severity(), Severity::Degraded);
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
        f.file_rate = f.carrier_rate;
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
        f.file_rate = f.carrier_rate;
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
        f.file_rate = f.carrier_rate;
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
        assert_eq!(
            v.reasons()
                .iter()
                .filter(|r| **r == Reason::Resampled)
                .count(),
            1
        );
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
        f.source_depth = SourceDepth::Integer(24);
        f.written_format = crate::probe::pick_pcm_format_lossy(&[SampleFormat::S16Le], 24);
        assert_eq!(f.written_format, Some(SampleFormat::S16Le));
        let v = assess(&f);
        assert_eq!(v.severity(), Severity::NotBitPerfect);
        assert!(v.reasons().contains(&Reason::BitDepthTruncated));
    }

    // --- los seis eventos son ámbar, no rojos ---

    #[test]
    fn device_reserved_by_other_is_degraded() {
        assert_eq!(Reason::DeviceReservedByOther.severity(), Severity::Degraded);
    }

    #[test]
    fn preempted_is_degraded() {
        assert_eq!(Reason::Preempted.severity(), Severity::Degraded);
    }

    #[test]
    fn device_busy_is_degraded() {
        assert_eq!(Reason::DeviceBusy.severity(), Severity::Degraded);
    }

    #[test]
    fn device_gone_is_degraded() {
        assert_eq!(Reason::DeviceGone.severity(), Severity::Degraded);
    }

    #[test]
    fn pack_failed_is_degraded() {
        assert_eq!(Reason::PackFailed.severity(), Severity::Degraded);
    }

    #[test]
    fn device_open_failed_is_degraded() {
        assert_eq!(Reason::DeviceOpenFailed.severity(), Severity::Degraded);
    }

    #[test]
    fn event_reasons_are_all_degraded() {
        for r in [
            Reason::DeviceReservedByOther,
            Reason::Preempted,
            Reason::DeviceBusy,
            Reason::DeviceGone,
            Reason::PackFailed,
            Reason::DeviceOpenFailed,
        ] {
            assert_eq!(r.severity(), Severity::Degraded, "{r:?}");
        }
    }

    // --- rate_unstable ---

    #[test]
    fn rate_unstable_defaults_false() {
        assert!(!Facts::default().rate_unstable);
    }

    #[test]
    fn rate_unstable_is_red() {
        let mut f = Facts::default();
        f.rate_unstable = true;
        let v = assess(&f);
        assert_eq!(v.severity(), Severity::NotBitPerfect);
        assert!(v.reasons().contains(&Reason::RateUnstable));
    }

    // --- failure ---

    #[test]
    fn failure_is_pushed() {
        let mut f = Facts::default();
        f.failures = vec![Failure::new(Reason::DeviceBusy)];
        assert!(
            assess(&f)
                .history()
                .iter()
                .any(|x| x.reason == Reason::DeviceBusy)
        );
    }

    #[test]
    fn failure_detail_travels_with_its_reason() {
        let mut f = Facts::default();
        f.failures = vec![Failure::with_detail(Reason::DeviceBusy, "EBUSY")];
        let v = assess(&f);
        let busy = v
            .history()
            .iter()
            .find(|x| x.reason == Reason::DeviceBusy)
            .expect("el fallo tiene que estar");
        assert_eq!(busy.detail.as_deref(), Some("EBUSY"));
    }

    #[test]
    fn failure_detail_appears_once() {
        let mut f = Facts::default();
        f.software_volume_db = -6.0;
        f.failures = vec![Failure::with_detail(Reason::DeviceBusy, "errno 16")];
        let v = assess(&f);
        assert_eq!(v.history().len(), 1);
        let rendered = v.render(Lang::Es);
        assert_eq!(rendered.matches("errno 16").count(), 1, "{rendered}");
    }

    #[test]
    fn detail_is_per_reason_not_global() {
        let mut f = Facts::default();
        f.software_volume_db = -3.0;
        f.eq_bands = 5;
        let lines = assess(&f).lines_en();
        let volume = lines
            .iter()
            .find(|l| l.contains("software volume"))
            .unwrap();
        let dsp = lines.iter().find(|l| l.contains("DSP active")).unwrap();
        assert!(volume.contains("-3.0 dB"));
        assert!(!volume.contains("bandas"));
        assert!(dsp.contains("5"));
        assert!(!dsp.contains("dB"));
    }

    // --- pérdida separada de la profundidad ---

    #[test]
    fn lossy_codec_sets_lossy_source() {
        let mut f = Facts::default();
        f.lossy_codec = true;
        assert!(assess(&f).reasons().contains(&Reason::LossySource));
    }

    #[test]
    fn lossy_source_is_green_note() {
        assert_eq!(Reason::LossySource.severity(), Severity::BitPerfect);
    }

    #[test]
    fn float_source_is_not_lossy() {
        let mut f = Facts::default();
        f.source_depth = SourceDepth::Float(32);
        f.written_format = Some(SampleFormat::S32Le);
        assert!(!assess(&f).reasons().contains(&Reason::LossySource));
    }

    #[test]
    fn wav_f32_is_inexact_red() {
        let mut f = Facts::default();
        f.source_depth = SourceDepth::Float(32);
        f.written_format = Some(SampleFormat::S32Le);
        let v = assess(&f);
        assert_eq!(v.severity(), Severity::NotBitPerfect);
        assert!(v.reasons().contains(&Reason::InexactConversion));
    }

    #[test]
    fn narrowed_f64_is_declared_in_both_languages() {
        let f = Facts {
            source_narrowed: true,
            ..Facts::default()
        };
        let v = assess(&f);
        assert_eq!(v.severity(), Severity::NotBitPerfect);
        assert!(v.lines_es()[0].starts_with("float de 64 bits"));
        assert!(v.lines_en()[0].starts_with("64-bit float"));
    }

    #[test]
    fn lossy_float_does_not_add_inexact() {
        let mut f = Facts::default();
        f.source_depth = SourceDepth::Float(32);
        f.written_format = Some(SampleFormat::S32Le);
        f.lossy_codec = true;
        let v = assess(&f);
        assert!(v.reasons().contains(&Reason::LossySource));
        assert!(!v.reasons().contains(&Reason::InexactConversion));
    }

    #[test]
    fn integer_source_never_inexact() {
        let mut f = Facts::default();
        f.source_depth = SourceDepth::Integer(32);
        f.written_format = Some(SampleFormat::S32Le);
        assert!(!assess(&f).reasons().contains(&Reason::InexactConversion));
    }

    // --- contenedor sin informar ---

    #[test]
    fn missing_written_format_is_unmeasured() {
        let mut f = Facts::default();
        f.written_format = None;
        let v = assess(&f);
        assert_eq!(v.severity(), Severity::Degraded);
        assert!(v.reasons().contains(&Reason::Unmeasured));
    }

    #[test]
    fn missing_written_format_never_silent() {
        let mut f = Facts::default();
        f.written_format = None;
        assert!(!assess(&f).render(Lang::Es).trim().is_empty());
    }

    // --- formato DSD nativo ---

    #[test]
    fn dsd_native_format_has_no_padding() {
        let mut f = Facts::default();
        f.dsd_source = true;
        f.dsd_rate = Some(5_644_800);
        f.carrier_rate = 176_400;
        f.file_rate = 176_400;
        f.negotiated_rate = Some(176_400);
        f.measured_rate = Some(176_400.0);
        f.source_depth = SourceDepth::Integer(1);
        f.written_format = Some(SampleFormat::DsdU32Le);
        f.dsd_output = DsdOutput::Native;
        let v = assess(&f);
        assert!(!v.reasons().contains(&Reason::BitDepthPadded));
        assert!(!v.reasons().contains(&Reason::BitDepthTruncated));
        assert!(!v.reasons().contains(&Reason::InexactConversion));
    }

    #[test]
    fn s24_le_from_s16_is_green_padding() {
        let mut f = Facts::default();
        f.source_depth = SourceDepth::Integer(16);
        f.written_format = Some(SampleFormat::S24Le);
        let v = assess(&f);
        assert!(v.is_bit_perfect());
        assert!(v.reasons().contains(&Reason::BitDepthPadded));
    }

    // --- unidad sin pintar ---

    #[test]
    fn zero_bands_eq_is_green() {
        let mut f = Facts::default();
        f.eq_bands = 0;
        assert!(assess(&f).is_bit_perfect());
    }

    #[test]
    fn replaygain_at_zero_db_is_green() {
        let mut f = Facts::default();
        f.replay_gain = true;
        f.replay_gain_db = Some(0.0);
        assert!(assess(&f).is_bit_perfect());
    }

    #[test]
    fn replaygain_unknown_gain_is_red() {
        let mut f = Facts::default();
        f.replay_gain = true;
        f.replay_gain_db = None;
        assert_eq!(assess(&f).severity(), Severity::NotBitPerfect);
    }

    // --- idioma y etiquetas ---

    #[test]
    fn lang_default_is_english() {
        assert_eq!(Lang::default(), Lang::En);
    }

    #[test]
    fn degraded_label_in_spanish() {
        assert_eq!(Severity::Degraded.label(Lang::Es), "DEGRADADO");
    }

    #[test]
    fn severity_labels_in_english() {
        assert_eq!(Severity::BitPerfect.label(Lang::En), "BIT-PERFECT");
        assert_eq!(Severity::Degraded.label(Lang::En), "DEGRADED");
        assert_eq!(Severity::NotBitPerfect.label(Lang::En), "NOT BIT-PERFECT");
    }

    #[test]
    fn every_reason_has_both_languages() {
        for r in Reason::ALL {
            assert!(!r.describe_es().is_empty(), "{r:?}");
            assert!(!r.describe_en().is_empty(), "{r:?}");
            assert_ne!(r.describe_es(), r.describe_en(), "{r:?}");
        }
    }

    #[test]
    fn every_reason_has_a_code() {
        for r in Reason::ALL {
            assert!(!r.code().is_empty(), "{r:?}");
            assert!(
                r.code().chars().all(|c| c.is_ascii_lowercase() || c == '_'),
                "{r:?}"
            );
        }
    }

    #[test]
    fn source_depth_reports_bits() {
        assert_eq!(SourceDepth::Integer(24).bits(), 24);
        assert_eq!(SourceDepth::Float(32).bits(), 32);
        assert!(SourceDepth::Float(32).is_float());
        assert!(SourceDepth::Integer(16).is_integer());
    }

    #[test]
    fn all_reasons_are_listed() {
        assert_eq!(Reason::ALL.len(), 32);
        let unique: std::collections::HashSet<_> = Reason::ALL.iter().map(|r| r.code()).collect();
        assert_eq!(unique.len(), Reason::ALL.len());
    }

    #[test]
    fn server_above_unity_clips_only_when_shared() {
        let mut f = Facts::default();
        f.exclusive = false;
        f.server_volume_percent = Some(150.0);
        let v = assess(&f);
        let c = v
            .findings()
            .iter()
            .find(|x| x.reason == Reason::ServerClipping)
            .unwrap();
        assert_eq!(c.severity(), Severity::Degraded);
        assert!(c.render_line(Lang::Es).contains("150%"));
        f.exclusive = true;
        assert!(
            !assess(&f)
                .findings()
                .iter()
                .any(|x| x.reason == Reason::ServerClipping)
        );
        f.exclusive = false;
        f.server_volume_percent = Some(100.0);
        assert!(
            !assess(&f)
                .findings()
                .iter()
                .any(|x| x.reason == Reason::ServerClipping)
        );
        f.server_volume_percent = None;
        assert!(
            !assess(&f)
                .findings()
                .iter()
                .any(|x| x.reason == Reason::ServerClipping)
        );
    }

    // --- Unmeasured según lo confirmado ---

    #[test]
    fn unmeasured_with_other_negotiated_rate_blocks() {
        let mut f = Facts::default();
        f.measured_rate = None;
        f.negotiated_rate = Some(48_000);
        let v = assess(&f);
        let u = v
            .findings()
            .iter()
            .find(|x| x.reason == Reason::Unmeasured)
            .unwrap();
        assert_eq!(u.severity(), Severity::Degraded);
    }

    #[test]
    fn unmeasured_without_negotiation_blocks() {
        let mut f = Facts::default();
        f.measured_rate = None;
        f.negotiated_rate = None;
        let v = assess(&f);
        let u = v
            .findings()
            .iter()
            .find(|x| x.reason == Reason::Unmeasured)
            .unwrap();
        assert_eq!(u.severity(), Severity::Degraded);
    }

    // --- testigo perdido ---

    #[test]
    fn witness_lost_defaults_false() {
        assert!(!Facts::default().witness_lost);
    }

    #[test]
    fn witness_lost_blocks_unmeasured() {
        let mut f = Facts::default();
        f.measured_rate = None;
        f.witness_lost = true;
        assert_eq!(assess(&f).severity(), Severity::Degraded);
    }

    #[test]
    fn witness_lost_blocks_even_with_a_measurement() {
        let mut f = Facts::default();
        f.witness_lost = true;
        let v = assess(&f);
        assert_eq!(v.severity(), Severity::Degraded);
        assert!(v.reasons().contains(&Reason::Unmeasured));
    }

    // --- tasa del archivo ---

    #[test]
    fn file_rate_defaults_to_44100() {
        assert_eq!(Facts::default().file_rate, 44_100);
    }

    #[test]
    fn file_rate_mismatch_is_resampled_with_detail() {
        let mut f = Facts::default();
        f.file_rate = 96_000;
        f.carrier_rate = 88_200;
        f.negotiated_rate = Some(88_200);
        f.measured_rate = Some(88_200.0);
        let v = assess(&f);
        assert_eq!(v.severity(), Severity::NotBitPerfect);
        assert_eq!(v.findings()[0].reason, Reason::Resampled);
        assert_eq!(v.findings()[0].detail.as_deref(), Some("96000 → 88200 Hz"));
    }

    #[test]
    fn file_rate_detail_survives_other_rate_mismatches() {
        let mut f = Facts::default();
        f.file_rate = 96_000;
        f.negotiated_rate = Some(48_000);
        let v = assess(&f);
        assert_eq!(v.reasons(), &[Reason::Resampled]);
        assert_eq!(v.findings()[0].detail.as_deref(), Some("96000 → 44100 Hz"));
    }

    #[test]
    fn dop_at_half_carrier_is_resampled() {
        let mut f = Facts::default();
        f.dsd_source = true;
        f.dsd_output = DsdOutput::Dop;
        f.file_rate = 176_400;
        f.carrier_rate = 88_200;
        f.negotiated_rate = Some(88_200);
        f.measured_rate = Some(88_200.0);
        let v = assess(&f);
        assert_eq!(v.severity(), Severity::NotBitPerfect);
        assert_eq!(v.reasons(), &[Reason::Resampled]);
        assert_eq!(v.findings()[0].detail.as_deref(), Some("176400 → 88200 Hz"));
    }

    // --- motivos nuevos ---

    fn exhausted_with(reason: Reason) -> Severity {
        assess_exhausted(&[Failure::new(reason)]).severity()
    }

    #[test]
    fn rate_rejected_is_red() {
        assert_eq!(
            exhausted_with(Reason::RateRejected),
            Severity::NotBitPerfect
        );
    }

    #[test]
    fn format_rejected_is_red() {
        assert_eq!(
            exhausted_with(Reason::FormatRejected),
            Severity::NotBitPerfect
        );
    }

    #[test]
    fn xrun_is_red() {
        assert_eq!(exhausted_with(Reason::Xrun), Severity::NotBitPerfect);
    }

    #[test]
    fn integer_via_float_is_a_green_note() {
        let mut f = Facts::default();
        f.source_through_float = true;
        let v = assess(&f);
        assert!(v.is_bit_perfect());
        assert_eq!(v.reasons(), &[Reason::IntegerViaFloat]);
    }

    #[test]
    fn integer_over_24_bits_via_float_is_red() {
        let mut f = Facts::default();
        f.source_through_float = true;
        f.source_depth = SourceDepth::Integer(32);
        f.written_format = Some(SampleFormat::S32Le);
        let v = assess(&f);
        assert_eq!(v.severity(), Severity::NotBitPerfect);
        assert_eq!(v.reasons(), &[Reason::IntegerViaFloatLossy]);
    }

    #[test]
    fn float_source_is_not_integer_via_float() {
        let mut f = Facts::default();
        f.source_through_float = true;
        f.source_depth = SourceDepth::Float(32);
        f.written_format = Some(SampleFormat::S32Le);
        assert_eq!(assess(&f).reasons(), &[Reason::InexactConversion]);
    }

    // --- historial ---

    #[test]
    fn history_does_not_poison_green() {
        let mut f = Facts::default();
        f.failures = vec![Failure::new(Reason::Xrun), Failure::new(Reason::DeviceBusy)];
        let v = assess(&f);
        assert!(v.is_bit_perfect());
        assert!(v.findings().is_empty());
        assert!(v.reasons().is_empty());
        assert!(v.lines_en().is_empty());
        assert_eq!(v.history().len(), 2);
        assert_eq!(v.headline(Lang::En), "BIT-PERFECT");
    }

    #[test]
    fn history_keeps_each_distinct_failure() {
        let mut f = Facts::default();
        let busy = Failure::with_detail(Reason::DeviceBusy, "hw:0");
        f.failures = vec![
            busy.clone(),
            busy,
            Failure::with_detail(Reason::DeviceBusy, "hw:1"),
        ];
        assert_eq!(assess(&f).history().len(), 2);
    }

    #[test]
    fn render_puts_history_after_its_own_header() {
        let mut f = Facts::default();
        f.software_volume_db = -6.0;
        f.failures = vec![Failure::new(Reason::Xrun)];
        let text = assess(&f).render(Lang::Es);
        let live = text.find("volumen por software").unwrap();
        let separator = text.find(HISTORY_SEPARATOR).unwrap();
        let header = text.find("Historial de intentos").unwrap();
        let old = text.find("(xrun)").unwrap();
        assert!(
            live < separator && separator < header && header < old,
            "{text}"
        );
    }

    #[test]
    fn render_without_history_has_no_separator() {
        let text = assess(&Facts::default()).render(Lang::En);
        assert!(!text.contains(HISTORY_SEPARATOR));
        assert!(!text.contains("Attempt history"));
    }

    // --- escalera agotada ---

    #[test]
    fn assess_exhausted_paints_the_failures() {
        let v = assess_exhausted(&[
            Failure::new(Reason::DeviceBusy),
            Failure::new(Reason::FormatRejected),
        ]);
        assert_eq!(v.severity(), Severity::NotBitPerfect);
        assert_eq!(v.reasons(), &[Reason::FormatRejected, Reason::DeviceBusy]);
        assert!(v.history().is_empty());
    }

    #[test]
    fn assess_exhausted_without_failures_is_unmeasured() {
        let v = assess_exhausted(&[]);
        assert_eq!(v.severity(), Severity::Degraded);
        assert_eq!(v.reasons(), &[Reason::Unmeasured]);
        assert!(!v.render(Lang::Es).trim().is_empty());
    }

    // --- xruns contados ---

    #[test]
    fn zero_xruns_does_not_paint() {
        assert_eq!(Facts::default().xruns, 0);
        let v = assess(&Facts::default());
        assert!(v.is_bit_perfect());
        assert!(!v.reasons().contains(&Reason::Xrun));
    }

    #[test]
    fn counted_xruns_are_red_with_detail() {
        let mut f = Facts::default();
        f.xruns = 3;
        let v = assess(&f);
        assert_eq!(v.severity(), Severity::NotBitPerfect);
        assert_eq!(v.reasons(), &[Reason::Xrun]);
        assert_eq!(v.findings()[0].detail.as_deref(), Some("3"));
    }

    #[test]
    fn shared_server_without_a_node_says_so() {
        let mut f = Facts::default();
        f.exclusive = false;
        let v = assess(&f);
        let shared = v
            .findings()
            .iter()
            .find(|x| x.reason == Reason::SharedServer)
            .unwrap();
        assert_eq!(shared.describe_es(), "sale por PipeWire: sin nodo fijado");
        assert_eq!(
            shared.describe_en(),
            "routed through PipeWire: no node pinned"
        );
    }

    #[test]
    fn shared_server_detail_is_the_node_when_there_is_one() {
        let mut f = Facts::default();
        f.exclusive = false;
        assert_eq!(assess(&f).findings()[0].detail, None);
        f.server_node = Some("alsa_output.usb-Q1".into());
        let v = assess(&f);
        assert_eq!(v.findings()[0].reason, Reason::SharedServer);
        assert_eq!(
            v.findings()[0].detail.as_deref(),
            Some("alsa_output.usb-Q1")
        );
    }

    #[test]
    fn software_volume_drops_the_exactness_notes() {
        let mut f = Facts::default();
        f.source_depth = SourceDepth::Integer(16);
        f.written_format = Some(SampleFormat::S32Le);
        assert!(assess(&f).reasons().contains(&Reason::BitDepthPadded));
        f.software_volume_db = -6.0;
        let v = assess(&f);
        assert!(!v.reasons().contains(&Reason::BitDepthPadded));
        assert!(v.reasons().contains(&Reason::SoftwareVolume));
        // La ida y vuelta por flotante tampoco es exacta ya.
        f.source_through_float = true;
        assert!(!assess(&f).reasons().contains(&Reason::IntegerViaFloat));
        f.software_volume_db = 0.0;
        assert!(assess(&f).reasons().contains(&Reason::IntegerViaFloat));
        // La pérdida de 32 bits se sigue diciendo con volumen.
        f.software_volume_db = -6.0;
        f.source_depth = SourceDepth::Integer(32);
        assert!(assess(&f).reasons().contains(&Reason::IntegerViaFloatLossy));
    }
}
