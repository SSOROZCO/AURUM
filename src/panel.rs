//! Lo que la pantalla muestra del veredicto. Puro: sin hilos ni Slint.

use crate::i18n;
use crate::session::Fallback;
use crate::verdict::{self, Finding, PathVerdict, Reason, Severity};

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
}

#[derive(Clone, Debug, PartialEq)]
pub enum Panel {
    Hidden,
    /// Pedido y todavía sin evidencia.
    Measuring,
    Released,
    /// Otro tiene el DAC; el tema espera.
    Busy,
    Report(Report),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct View {
    pub level: i32,
    pub headline: String,
    /// Un motivo por línea, el más grave primero.
    pub detail: String,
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
        Panel::Hidden => return View { level: HIDDEN, ..View::default() },
        Panel::Measuring => {
            return View { level: MEASURING, ..View::default() };
        }
        Panel::Released => {
            return View {
                level: RELEASED,
                headline: i18n::texts(lang).released_kept.to_string(),
                detail: String::new(),
            };
        }
        Panel::Busy => {
            return View {
                level: AMBER,
                headline: i18n::texts(lang).dac_busy.to_string(),
                detail: String::new(),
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
        headline: verdict.headline(lang).to_string(),
        detail: lines.join("\n"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resample::ResampleError;
    use crate::verdict::{Facts, Failure, Reason, assess};

    fn report(verdict: PathVerdict) -> Report {
        Report { verdict, fallback: None, device: None, reconfirm: false }
    }

    fn shown(facts: Facts) -> Panel {
        Panel::Report(report(assess(&facts)))
    }

    #[test]
    fn only_a_confirmed_exclusive_path_is_green() {
        let exact = view(&shown(Facts::default()), i18n::Lang::EnGb);
        assert_eq!((exact.level, exact.headline.as_str()), (GREEN, "BIT-PERFECT"));
        // Sin hw_params no hay verde.
        let unconfirmed = Facts { negotiated_rate: None, ..Facts::default() };
        assert_ne!(view(&shown(unconfirmed), i18n::Lang::EnGb).level, GREEN);
        let shared = Facts { exclusive: false, ..Facts::default() };
        let shared = view(&shown(shared), i18n::Lang::EnGb);
        assert_ne!(shared.level, GREEN);
        assert!(shared.detail.contains("PipeWire"));
    }

    #[test]
    fn worst_reason_comes_first_in_both_languages() {
        let facts = Facts { exclusive: false, xruns: 1, ..Facts::default() };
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
        let report = Report { fallback: Some(fallback), ..report(assess(&facts)) };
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
    fn a_released_device_is_said_in_both_languages() {
        let en = view(&Panel::Released, i18n::Lang::EnGb);
        assert_eq!((en.level, en.headline.as_str()), (RELEASED, "Device released, position kept"));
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
        let named = Report { device: Some("Mi DAC".into()), ..report(assess(&facts)) };
        let text = view(&Panel::Report(named), i18n::Lang::EnGb).detail;
        assert!(text.contains("Mi DAC") && !text.contains("alsa_output"));
    }

    #[test]
    fn a_pending_confirmation_is_said_first() {
        let pending = Report { reconfirm: true, ..report(assess(&Facts::default())) };
        let text = view(&Panel::Report(pending), i18n::Lang::EsRp).detail;
        assert!(text.starts_with("El modo exclusivo queda apagado"));
    }
}
