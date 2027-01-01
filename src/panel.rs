// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (C) 2026 Orozco Sergio Sebastián — https://github.com/SSOROZCO/AURUM
// Parte de AURUM. Hecho en Mendoza, Argentina. Mate, los Andes y buen oído.
//! Lo que la pantalla muestra del veredicto. Puro: sin hilos ni Slint.

use crate::decode::DecodeError;
use crate::i18n;
use crate::session::{Fallback, SessionError};
use crate::verdict::{self, DsdOutput, Finding, PathVerdict, Reason, Severity};

/// Nivel que pinta la interfaz; `HIDDEN` no muestra nada.
pub const HIDDEN: i32 = 0;
pub const GREEN: i32 = 1;
pub const AMBER: i32 = 2;
pub const RED: i32 = 3;
pub const MEASURING: i32 = 4;
/// El usuario soltó el dispositivo y el tema espera.
pub const RELEASED: i32 = 5;

/// Lo que publica el hilo de audio.
#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    pub verdict: PathVerdict,
    pub fallback: Option<Fallback>,
    /// Nombre del dispositivo: en pantalla va en lugar del nodo.
    pub device: Option<String>,
    /// El opt-in espera confirmación.
    pub reconfirm: bool,
    /// Solo en temas DSD.
    pub dsd: Option<DsdRates>,
}

/// Con el camino del veredicto, alcanza para la etiqueta del tema.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DsdRates {
    /// Tasa de bits del archivo.
    pub file: u32,
    /// Tasa de cuadro que entrega AURUM; en CRIBA, la PCM que va al servidor.
    pub output: u32,
}

/// La etiqueta de tasa de un tema DSD. Vacía mientras no se sabe el camino:
/// antes de `play` la pantalla dice solo DSF o DFF.
pub fn rate_label(panel: &Panel) -> String {
    let Panel::Report(report) = panel else {
        return String::new();
    };
    let Some(rates) = report.dsd else {
        return String::new();
    };
    match report.verdict.dsd_path() {
        DsdOutput::None => String::new(),
        DsdOutput::Native | DsdOutput::Dop => {
            let base = if rates.file % 44_100 == 0 {
                44_100
            } else {
                48_000
            };
            format!("DSD{}", rates.file / base)
        }
        DsdOutput::Pcm if rates.output % 1000 == 0 => format!("{} kHz", rates.output / 1000),
        DsdOutput::Pcm => format!("{:.1} kHz", f64::from(rates.output) / 1000.0),
    }
}

fn path_name(path: DsdOutput, lang: verdict::Lang) -> Option<&'static str> {
    let es = lang == verdict::Lang::Es;
    match path {
        DsdOutput::None => None,
        DsdOutput::Native => Some(if es { "DSD nativo" } else { "Native DSD" }),
        DsdOutput::Dop => Some("DoP"),
        DsdOutput::Pcm => Some(if es { "CRIBA a PCM" } else { "CRIBA to PCM" }),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Panel {
    Hidden,
    /// Pedido y todavía sin evidencia.
    Measuring,
    Released,
    /// Otro tiene el DAC; el tema espera.
    Busy,
    /// El hilo de audio no contesta.
    Stalled,
    /// El tema no suena; `play` lo reintenta.
    Failed(Failed),
    Report(Report),
}

/// En qué momento falló.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Open,
    Playing,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Failed {
    stage: Stage,
    cause: SessionError,
}

impl Failed {
    pub fn new(stage: Stage, cause: SessionError) -> Self {
        Self { stage, cause }
    }

    /// Desde dónde reintenta `play`. Si falló el dispositivo, donde iba. Si
    /// falló el archivo o el salto, desde el principio: volver al mismo punto
    /// repetiría el error. Al abrir todavía no se llegó a ningún punto malo.
    pub fn retry_at(&self, at: f64) -> f64 {
        match self.cause {
            SessionError::Decode(_) if self.stage == Stage::Playing => 0.0,
            _ => at,
        }
    }

    fn headline(&self, lang: i18n::Lang) -> String {
        let texts = i18n::texts(lang);
        match (&self.cause, self.stage) {
            (SessionError::Decode(DecodeError::Seek(_)), _) => texts.failed_seek,
            (_, Stage::Open) => texts.failed_open,
            (_, Stage::Playing) => texts.failed_playing,
        }
        .to_string()
    }

    /// El motivo y qué hacer.
    fn detail(&self, lang: i18n::Lang) -> String {
        let texts = i18n::texts(lang);
        let verdict_lang = verdict_lang(lang);
        let mut lines = match &self.cause {
            SessionError::Decode(e) => vec![e.describe(verdict_lang)],
            SessionError::Sink(e) => vec![match e.to_failure() {
                Some(failure) => failure.reason.describe(verdict_lang).to_string(),
                None => Reason::Xrun.describe(verdict_lang).to_string(),
            }],
            SessionError::NoRoute(verdict) => verdict
                .findings()
                .iter()
                .filter(|f| f.reason != Reason::DopUnconfirmed)
                .map(|f| f.render_line(verdict_lang))
                .collect(),
            SessionError::Resample(_) => vec![texts.failed_rate.to_string()],
            SessionError::Ring(_) | SessionError::DecoderDied | SessionError::NoTrack => {
                vec![texts.failed_internal.to_string()]
            }
        };
        // La indicación va primero: el detalle se corta si es largo.
        lines.insert(0, texts.failed_hint.to_string());
        lines.join("\n")
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct View {
    pub level: i32,
    pub headline: String,
    /// Un motivo por línea, el más grave primero.
    pub detail: String,
    /// Nodo de PipeWire pasado del 100%: el botón que lo baja a la unidad.
    pub fix_node: Option<String>,
}

/// El único borde entre el idioma de la app y el del veredicto.
pub fn verdict_lang(lang: i18n::Lang) -> verdict::Lang {
    match lang {
        i18n::Lang::EnGb => verdict::Lang::En,
        i18n::Lang::EsRp => verdict::Lang::Es,
    }
}

/// `armed`: tema sin abrir. `stale`: lo publicado es de antes del último
/// pedido de abrir o de stop.
pub fn choose(armed: bool, stale: bool, stopping: bool, report: Option<&Report>) -> Panel {
    match report {
        _ if armed || (stale && stopping) => Panel::Hidden,
        _ if stale => Panel::Measuring,
        Some(report) => Panel::Report(report.clone()),
        None => Panel::Hidden,
    }
}

fn rank(finding: &Finding) -> u8 {
    match finding.reason.severity() {
        Severity::NotBitPerfect => 0,
        Severity::Degraded => 1,
        Severity::BitPerfect => 2,
    }
}

pub fn view(panel: &Panel, lang: i18n::Lang) -> View {
    let report = match panel {
        Panel::Hidden => {
            return View {
                level: HIDDEN,
                ..View::default()
            };
        }
        Panel::Measuring => {
            return View {
                level: MEASURING,
                ..View::default()
            };
        }
        Panel::Released => {
            return View {
                level: RELEASED,
                headline: i18n::texts(lang).released_kept.to_string(),
                detail: String::new(),
                fix_node: None,
            };
        }
        Panel::Busy => {
            return View {
                level: AMBER,
                headline: i18n::texts(lang).dac_busy.to_string(),
                detail: String::new(),
                fix_node: None,
            };
        }
        Panel::Stalled => {
            return View {
                level: AMBER,
                headline: Severity::Degraded.label(verdict_lang(lang)).to_string(),
                detail: i18n::texts(lang).engine_stalled.to_string(),
                fix_node: None,
            };
        }
        Panel::Failed(failed) => {
            return View {
                level: RED,
                headline: failed.headline(lang),
                detail: failed.detail(lang),
                fix_node: None,
            };
        }
        Panel::Report(report) => report,
    };
    // Primero: el detalle se corta si es largo.
    let notice = report
        .reconfirm
        .then(|| i18n::texts(lang).reconfirm_notice.to_string());
    let lang = verdict_lang(lang);
    let verdict = &report.verdict;
    let mut findings: Vec<&Finding> = verdict.findings().iter().collect();
    findings.sort_by_key(|f| rank(f));
    // DoP no se ofrece: avisar que falta confirmarlo sería prometer algo que no
    // se puede hacer. El veredicto conserva el motivo.
    findings.retain(|f| f.reason != Reason::DopUnconfirmed);
    let clipping = findings.iter().any(|f| f.reason == Reason::ServerClipping);
    if clipping {
        findings.sort_by_key(|f| f.reason != Reason::ServerClipping);
    }
    let mut lines: Vec<String> = notice.into_iter().collect();
    lines.extend(findings.iter().map(|f| match &report.device {
        Some(name) if f.reason == Reason::SharedServer && f.detail.is_some() => {
            Finding::with_detail(f.reason, name.clone()).render_line(lang)
        }
        _ => f.render_line(lang),
    }));
    if let Some(fallback) = &report.fallback {
        lines.push(fallback.describe(lang));
    }
    // Por qué no se llegó más arriba en la escalera.
    let before = match lang {
        verdict::Lang::Es => "Antes",
        verdict::Lang::En => "Earlier",
    };
    lines.extend(
        verdict
            .history()
            .iter()
            .map(|f| format!("{before}: {}", f.render_line(lang))),
    );
    View {
        level: match verdict.severity() {
            Severity::BitPerfect => GREEN,
            Severity::Degraded => AMBER,
            Severity::NotBitPerfect => RED,
        },
        headline: if clipping {
            let what = match lang {
                verdict::Lang::Es => "RECORTE DIGITAL",
                verdict::Lang::En => "DIGITAL CLIPPING",
            };
            format!("{} · {what}", verdict.headline(lang))
        } else {
            match path_name(verdict.dsd_path(), lang) {
                Some(path) => format!("{} · {path}", verdict.headline(lang)),
                None => verdict.headline(lang).to_string(),
            }
        },
        detail: lines.join("\n"),
        fix_node: clipping
            .then(|| verdict.server_node().map(str::to_string))
            .flatten(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resample::ResampleError;
    use crate::verdict::{Facts, Failure, Reason, assess};

    fn report(verdict: PathVerdict) -> Report {
        Report {
            verdict,
            fallback: None,
            device: None,
            reconfirm: false,
            dsd: None,
        }
    }

    fn shown(facts: Facts) -> Panel {
        Panel::Report(report(assess(&facts)))
    }

    #[test]
    fn only_a_confirmed_exclusive_path_is_green() {
        let exact = view(&shown(Facts::default()), i18n::Lang::EnGb);
        assert_eq!(
            (exact.level, exact.headline.as_str()),
            (GREEN, "BIT-PERFECT")
        );
        // Sin hw_params no hay verde.
        let unconfirmed = Facts {
            negotiated_rate: None,
            ..Facts::default()
        };
        assert_ne!(view(&shown(unconfirmed), i18n::Lang::EnGb).level, GREEN);
        let shared = Facts {
            exclusive: false,
            ..Facts::default()
        };
        let shared = view(&shown(shared), i18n::Lang::EnGb);
        assert_ne!(shared.level, GREEN);
        assert!(shared.detail.contains("PipeWire"));
    }

    #[test]
    fn worst_reason_comes_first_in_both_languages() {
        let facts = Facts {
            exclusive: false,
            xruns: 1,
            ..Facts::default()
        };
        let panel = shown(facts);
        let en = view(&panel, i18n::Lang::EnGb);
        let es = view(&panel, i18n::Lang::EsRp);
        assert_eq!((en.level, es.level), (RED, RED));
        assert!(en.detail.starts_with(Reason::Xrun.describe_en()));
        assert!(es.detail.starts_with(Reason::Xrun.describe_es()));
    }

    #[test]
    fn fallback_and_attempt_history_are_shown() {
        let facts = Facts {
            exclusive: false,
            failures: vec![Failure::new(Reason::DeviceBusy)],
            ..Facts::default()
        };
        let fallback = Fallback {
            from: 44_101,
            to: 44_100,
            cause: ResampleError::TooLarge { coefficients: 9 },
        };
        let report = Report {
            fallback: Some(fallback),
            ..report(assess(&facts))
        };
        let text = view(&Panel::Report(report), i18n::Lang::EsRp).detail;
        assert!(text.contains("44101"));
        assert!(text.contains(&format!("Antes: {}", Reason::DeviceBusy.describe_es())));
    }

    #[test]
    fn nothing_is_promised_before_the_engine_answers() {
        let report = report(assess(&Facts::default()));
        // Armado sin abrir, o parando: nada.
        assert_eq!(choose(true, false, false, Some(&report)), Panel::Hidden);
        assert_eq!(choose(false, true, true, Some(&report)), Panel::Hidden);
        // El veredicto del tema anterior no se muestra para el nuevo.
        assert_eq!(choose(false, true, false, Some(&report)), Panel::Measuring);
        assert_eq!(choose(false, false, false, None), Panel::Hidden);
        assert_eq!(view(&Panel::Hidden, i18n::Lang::EnGb), View::default());
    }

    #[test]
    fn a_busy_dac_is_said_in_both_languages() {
        let en = view(&Panel::Busy, i18n::Lang::EnGb);
        assert_eq!(
            (en.level, en.headline.as_str()),
            (AMBER, "DAC busy: another application is using it")
        );
        let es = view(&Panel::Busy, i18n::Lang::EsRp);
        assert_eq!(es.headline, "DAC ocupado por otra aplicación");
    }

    #[test]
    fn a_failed_track_is_said_in_both_languages() {
        let cause = SessionError::Decode(DecodeError::Open("x".into()));
        let panel = Panel::Failed(Failed::new(Stage::Open, cause));
        let en = view(&panel, i18n::Lang::EnGb);
        let es = view(&panel, i18n::Lang::EsRp);
        assert_eq!((en.level, es.level), (RED, RED));
        assert_eq!(en.headline, "Could not play this track");
        assert_eq!(es.headline, "No se pudo reproducir el tema");
        assert!(en.detail.starts_with("Press play") && en.detail.contains("could not be opened"));
        assert!(
            es.detail.starts_with("Pulse reproducir") && es.detail.contains("no se pudo abrir")
        );
        let seek = SessionError::Decode(DecodeError::Seek("x".into()));
        let seek = view(
            &Panel::Failed(Failed::new(Stage::Playing, seek)),
            i18n::Lang::EsRp,
        );
        assert_eq!(seek.headline, "No se pudo saltar");
    }

    #[test]
    fn a_released_device_is_said_in_both_languages() {
        let en = view(&Panel::Released, i18n::Lang::EnGb);
        assert_eq!(
            (en.level, en.headline.as_str()),
            (RELEASED, "Device released, position kept")
        );
        let es = view(&Panel::Released, i18n::Lang::EsRp);
        assert_eq!(es.headline, "Dispositivo liberado, posición guardada");
    }

    #[test]
    fn the_screen_names_the_device_not_the_node() {
        let facts = Facts {
            exclusive: false,
            server_node: Some("alsa_output.usb-largo.analog-stereo".into()),
            ..Facts::default()
        };
        let named = Report {
            device: Some("Mi DAC".into()),
            ..report(assess(&facts))
        };
        let text = view(&Panel::Report(named), i18n::Lang::EnGb).detail;
        assert!(text.contains("Mi DAC") && !text.contains("alsa_output"));
    }

    #[test]
    fn a_pending_confirmation_is_said_first() {
        let pending = Report {
            reconfirm: true,
            ..report(assess(&Facts::default()))
        };
        let text = view(&Panel::Report(pending), i18n::Lang::EsRp).detail;
        assert!(text.starts_with("El modo exclusivo queda apagado"));
    }

    fn dsd(output: DsdOutput) -> Facts {
        Facts {
            dsd_source: true,
            dsd_output: output,
            ..Facts::default()
        }
    }

    #[test]
    fn the_headline_names_the_dsd_path_in_both_languages() {
        for (output, en, es) in [
            (DsdOutput::Native, "Native DSD", "DSD nativo"),
            (DsdOutput::Dop, "DoP", "DoP"),
            (DsdOutput::Pcm, "CRIBA to PCM", "CRIBA a PCM"),
        ] {
            let panel = shown(dsd(output));
            assert!(
                view(&panel, i18n::Lang::EnGb)
                    .headline
                    .ends_with(&format!("· {en}"))
            );
            assert!(
                view(&panel, i18n::Lang::EsRp)
                    .headline
                    .ends_with(&format!("· {es}"))
            );
        }
        let pcm = view(&shown(Facts::default()), i18n::Lang::EnGb);
        assert_eq!(pcm.headline, "BIT-PERFECT");
    }

    #[test]
    fn the_unconfirmed_dop_reason_is_not_shown() {
        let facts = Facts {
            exclusive: false,
            dop_unconfirmed: true,
            ..dsd(DsdOutput::Pcm)
        };
        assert!(assess(&facts).reasons().contains(&Reason::DopUnconfirmed));
        let panel = shown(facts);
        for lang in [i18n::Lang::EnGb, i18n::Lang::EsRp] {
            let view = view(&panel, lang);
            assert!(!view.detail.contains("DoP"), "{}", view.detail);
            // La conversión se sigue declarando.
            assert!(view.detail.contains("PCM"), "{}", view.detail);
        }
    }

    #[test]
    fn the_rate_label_follows_the_path() {
        let label = |output, file, rate| {
            let dsd_rates = Some(DsdRates { file, output: rate });
            let report = Report {
                dsd: dsd_rates,
                ..report(assess(&dsd(output)))
            };
            rate_label(&Panel::Report(report))
        };
        assert_eq!(label(DsdOutput::Native, 11_289_600, 352_800), "DSD256");
        assert_eq!(label(DsdOutput::Native, 3_072_000, 96_000), "DSD64");
        assert_eq!(label(DsdOutput::Dop, 5_644_800, 352_800), "DSD128");
        assert_eq!(label(DsdOutput::Native, 22_579_200, 705_600), "DSD512");
        assert_eq!(label(DsdOutput::Pcm, 11_289_600, 88_200), "88.2 kHz");
        assert_eq!(label(DsdOutput::Pcm, 2_822_400, 48_000), "48 kHz");
        // Sin informe todavía: solo el formato.
        assert_eq!(rate_label(&Panel::Measuring), "");
        assert_eq!(rate_label(&Panel::Hidden), "");
    }
}
