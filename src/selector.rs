// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (C) 2026 Orozco Sergio Sebastián — https://github.com/SSOROZCO/AURUM
// Parte de AURUM. Hecho en Mendoza, Argentina. Mate, los Andes y buen oído.
// src/selector.rs
//! Qué entrada concreta vale y qué muestra el selector. Puro: sin hilos ni
//! Slint; el hilo de audio publica `Devices` y la pantalla lo traduce.

use crate::i18n::{self, Lang};

/// Una tarjeta y un PCM. La clave sola no alcanza: dos unidades sin serie la
/// comparten.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub card_id: String,
    pub device: u32,
    pub key: String,
}

impl Choice {
    pub fn encode(&self) -> String {
        format!("{}\t{}\t{}", self.card_id, self.device, self.key)
    }

    pub fn decode(text: &str) -> Option<Self> {
        let mut parts = text.splitn(3, '\t');
        Some(Self {
            card_id: parts.next()?.to_string(),
            device: parts.next()?.parse().ok()?,
            key: parts.next()?.to_string(),
        })
    }
}

/// La entrada elegida entre las presentes. El id de tarjeta cambia según el
/// orden de enchufe: si no coincide, vale la única con la misma clave y PCM.
/// Nunca una de otra clave.
pub fn find(present: &[&Choice], wanted: &Choice) -> Option<usize> {
    if let Some(exact) = present.iter().position(|c| **c == *wanted) {
        return Some(exact);
    }
    let mut same = present
        .iter()
        .enumerate()
        .filter(|(_, c)| c.key == wanted.key && c.device == wanted.device);
    match (same.next(), same.next()) {
        (Some((only, _)), None) => Some(only),
        _ => None,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub choice: Choice,
    pub name: String,
    /// Rótulo de ALSA. No está en `choice`: puede cambiar sin cambiar la fila.
    pub pcm_name: Option<String>,
    pub node: bool,
    /// La tarjeta publica descriptores: sin ellos no hay exclusivo.
    pub capable: bool,
}

/// Lo que dice el perfil de la entrada en uso.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OptIn {
    pub exclusive: bool,
    pub reconfirm: bool,
    /// Sin serie: las unidades iguales comparten el ajuste.
    pub weak: bool,
    pub unverified: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fault {
    SerialUnreadable,
    DeviceMissing,
    ProfilesUnavailable,
    Save(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Devices {
    pub rows: Vec<Row>,
    pub current: Option<usize>,
    /// Hay una elección guardada y no está conectada.
    pub missing: bool,
    /// `None`: no hay perfiles o no se pudo leer.
    pub opt_in: Option<OptIn>,
    pub fault: Option<Fault>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct View {
    pub labels: Vec<String>,
    pub current: Option<usize>,
    pub notes: Vec<String>,
    /// Se ofrece el interruptor.
    pub toggle: bool,
    pub exclusive: bool,
    /// Se ofrece confirmar o dejar apagado.
    pub reconfirm: bool,
    pub error: String,
}

/// El nombre, lo justo para distinguir dos filas iguales y el nombre ALSA.
fn labels(rows: &[Row]) -> Vec<String> {
    rows.iter()
        .map(|row| {
            let same_name = rows.iter().filter(|r| r.name == row.name).count();
            let same_pcm = rows
                .iter()
                .filter(|r| r.name == row.name && r.choice.device == row.choice.device)
                .count();
            let mut label = row.name.clone();
            if same_name > same_pcm {
                label.push_str(&format!(" · PCM {}", row.choice.device));
            }
            if same_pcm > 1 {
                label.push_str(&format!(" ({})", row.choice.card_id));
            }
            if let Some(pcm) = &row.pcm_name {
                label.push_str(&format!(" · {pcm}"));
            }
            label
        })
        .collect()
}

pub fn view(devices: &Devices, lang: Lang) -> View {
    let t = i18n::texts(lang);
    let mut out = View {
        labels: labels(&devices.rows),
        current: devices.current,
        ..View::default()
    };
    let mut note = |text: &str| out.notes.push(text.to_string());
    let (mut toggle, mut exclusive, mut reconfirm) = (false, false, false);
    if devices.rows.is_empty() {
        note(&t.none_found);
    }
    if devices.missing {
        note(&t.not_present);
    }
    if let Some(row) = devices.current.and_then(|i| devices.rows.get(i)) {
        if !row.capable {
            note(&t.shared_only);
        }
        if !row.node {
            note(&t.no_node);
        }
        match devices.opt_in {
            None => note(&t.no_profiles),
            Some(opt) => {
                if opt.unverified {
                    note(&t.unverified);
                }
                // Sin verificar no se ofrece nada que cambie el opt-in.
                if row.capable && !opt.unverified {
                    if opt.reconfirm {
                        note(&t.reconfirm);
                        reconfirm = true;
                    } else {
                        note(&t.exclusive_hint);
                        toggle = true;
                        exclusive = opt.exclusive;
                    }
                    if opt.weak {
                        note(&t.weak_identity);
                    }
                }
            }
        }
    }
    (out.toggle, out.exclusive, out.reconfirm) = (toggle, exclusive, reconfirm);
    out.error = match &devices.fault {
        None => String::new(),
        Some(Fault::SerialUnreadable) => t.serial_unreadable.to_string(),
        Some(Fault::DeviceMissing) => t.device_gone.to_string(),
        Some(Fault::ProfilesUnavailable) => t.no_profiles.to_string(),
        Some(Fault::Save(cause)) => format!("{}: {cause}", t.save_failed),
    };
    // Lo que ya se dice como error no se repite como nota.
    out.notes.retain(|n| *n != out.error);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choice(card_id: &str, key: &str) -> Choice {
        Choice {
            card_id: card_id.into(),
            device: 0,
            key: key.into(),
        }
    }

    fn one(capable: bool, opt_in: OptIn) -> Devices {
        Devices {
            rows: vec![Row {
                choice: choice("A", "USB=1111:0001"),
                name: "DAC".into(),
                pcm_name: None,
                node: true,
                capable,
            }],
            current: Some(0),
            opt_in: Some(opt_in),
            ..Devices::default()
        }
    }

    #[test]
    fn the_saved_choice_survives_a_round_trip() {
        let c = choice("Q1_1", "USB=2972:0035:AB:CD");
        assert_eq!(Choice::decode(&c.encode()), Some(c));
        assert_eq!(Choice::decode("basura"), None);
    }

    #[test]
    fn the_pcm_name_is_only_added_to_the_label() {
        let mut devices = one(true, OptIn::default());
        let mut hdmi = devices.rows[0].clone();
        hdmi.choice.device = 3;
        hdmi.pcm_name = Some("HDMI 0 · Smart M50D".into());
        devices.rows.push(hdmi);
        let shown = view(&devices, Lang::EnGb);
        // Sin nombre, la fila queda como antes.
        assert_eq!(
            shown.labels,
            ["DAC · PCM 0", "DAC · PCM 3 · HDMI 0 · Smart M50D"]
        );
        let saved = devices.rows[1].choice.clone();
        devices.rows[1].pcm_name = None;
        assert_eq!(
            find(&[&devices.rows[0].choice, &devices.rows[1].choice], &saved),
            Some(1)
        );
    }

    #[test]
    fn twins_are_picked_by_the_concrete_entry() {
        let (a, b) = (choice("X", "USB=1:1"), choice("X_1", "USB=1:1"));
        assert_eq!(find(&[&a, &b], &b), Some(1));
        assert_eq!(find(&[&a, &b], &a), Some(0));
    }

    #[test]
    fn a_choice_never_lands_on_another_device() {
        let wanted = choice("X", "USB=1:1");
        let other = choice("X", "USB=2:2");
        assert_eq!(find(&[&other], &wanted), None);
        // Cambió de id: la única con su clave.
        let moved = choice("X_1", "USB=1:1");
        assert_eq!(find(&[&other, &moved], &wanted), Some(1));
        // Dos candidatas: no se adivina.
        let twin = choice("X_2", "USB=1:1");
        assert_eq!(find(&[&moved, &twin], &wanted), None);
    }

    #[test]
    fn exclusive_is_offered_only_where_it_can_happen() {
        let off = view(&one(true, OptIn::default()), Lang::EnGb);
        assert!(off.toggle && !off.exclusive);
        let unknown = view(&one(false, OptIn::default()), Lang::EnGb);
        assert!(!unknown.toggle && !unknown.reconfirm);
        assert!(unknown.notes.iter().any(|n| n.starts_with("Shared only")));
    }

    #[test]
    fn a_pending_confirmation_is_asked_not_toggled() {
        let pending = OptIn {
            reconfirm: true,
            ..OptIn::default()
        };
        let es = view(&one(true, pending), Lang::EsRp);
        assert!(es.reconfirm && !es.toggle);
        assert!(es.notes.iter().any(|n| n.contains("Confírmelo")));
    }

    #[test]
    fn an_unverified_device_gets_no_toggle() {
        let opt_in = OptIn {
            unverified: true,
            ..OptIn::default()
        };
        let shown = view(&one(true, opt_in), Lang::EnGb);
        assert!(!shown.toggle && !shown.reconfirm);
        assert!(
            shown
                .notes
                .iter()
                .any(|n| n.contains("could not be verified"))
        );
    }

    #[test]
    fn an_unverified_device_is_not_asked_to_confirm() {
        let opt_in = OptIn {
            unverified: true,
            reconfirm: true,
            ..OptIn::default()
        };
        let shown = view(&one(true, opt_in), Lang::EnGb);
        assert!(!shown.reconfirm && !shown.toggle);
    }

    #[test]
    fn a_failed_toggle_is_said_once() {
        let mut devices = one(true, OptIn::default());
        devices.missing = true;
        devices.opt_in = None;
        for (fault, text) in [
            (Fault::DeviceMissing, "no longer connected"),
            (Fault::ProfilesUnavailable, "Profiles are"),
        ] {
            devices.fault = Some(fault);
            let shown = view(&devices, Lang::EnGb);
            assert!(shown.error.contains(text));
            assert!(!shown.notes.contains(&shown.error));
        }
    }

    #[test]
    fn a_refused_save_is_shown() {
        let mut devices = one(true, OptIn::default());
        devices.fault = Some(Fault::SerialUnreadable);
        assert!(view(&devices, Lang::EnGb).error.contains("serial number"));
        assert!(view(&devices, Lang::EsRp).error.contains("número de serie"));
        devices.fault = Some(Fault::Save("disco lleno".into()));
        assert!(view(&devices, Lang::EnGb).error.ends_with("disco lleno"));
    }
}
