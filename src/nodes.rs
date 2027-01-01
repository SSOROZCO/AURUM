// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (C) 2026 Orozco Sergio Sebastián — https://github.com/SSOROZCO/AURUM
// Parte de AURUM. Hecho en Mendoza, Argentina. Mate, los Andes y buen oído.
// src/nodes.rs
//! De un PCM de ALSA a su nodo de PipeWire, por `pw-dump`. Nunca adivina: o
//! hay un único nodo que dice ser de ese PCM, o no hay nombre.
#![allow(dead_code)]

use std::io::Read;
use std::process::{Command, Output, Stdio};
use std::sync::mpsc::channel;
use std::time::Duration;

use serde_json::Value;

use crate::server_sink::nameable;

/// El nodo de PipeWire de un PCM. Solo `Found` se usa.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NodeLookup {
    Found(String),
    Absent,
    /// Varios candidatos, o uno que no dice de qué PCM es.
    Ambiguous(Vec<String>),
    /// Es único pero no se puede escribir en un nombre de PCM.
    Unusable(String),
    /// `pw-dump` falló o devolvió algo que no se entiende.
    Unavailable(String),
}

impl NodeLookup {
    pub fn name(&self) -> Option<&str> {
        match self {
            Self::Found(name) => Some(name),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SinkNode {
    pub name: String,
    pub card: u32,
    pub device: Option<u32>,
}

/// Según la versión, `pw-dump` escribe los números como número o como texto.
fn number(value: &Value) -> Option<u32> {
    match value {
        Value::Number(n) => n.as_u64().and_then(|n| u32::try_from(n).ok()),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

/// Los nodos `alsa_output.*` de clase `Audio/Sink` que dicen su tarjeta.
pub fn parse_dump(json: &str) -> Result<Vec<SinkNode>, String> {
    let root: Value = serde_json::from_str(json).map_err(|e| format!("pw-dump: {e}"))?;
    let objects = root.as_array().ok_or("pw-dump: no es una lista")?;
    let nodes = objects
        .iter()
        .filter(|o| o["type"] == "PipeWire:Interface:Node")
        .filter_map(|o| {
            let props = &o["info"]["props"];
            let name = props["node.name"].as_str()?;
            if props["media.class"] != "Audio/Sink" || !name.starts_with("alsa_output.") {
                return None;
            }
            let card = number(&props["api.alsa.pcm.card"]);
            let other = number(&props["alsa.card"]);
            // Si las dos están y no coinciden, no se sabe de quién es.
            if card.is_some() && other.is_some() && card != other {
                return None;
            }
            Some(SinkNode {
                name: name.to_string(),
                card: card.or(other)?,
                // `card.profile.device` y `api.alsa.path` no sirven: no son
                // el número de PCM.
                device: number(&props["alsa.device"]),
            })
        })
        .collect();
    Ok(nodes)
}

/// Volumen de un nodo en la escala del sistema: 100 es la unidad.
/// PipeWire guarda la ganancia lineal en `channelVolumes` y el porcentaje
/// que muestra el escritorio es su raíz cúbica: 150% es 3,375 veces, +10,6 dB.
pub fn sink_volume_percent(json: &str, name: &str) -> Option<f64> {
    let root: Value = serde_json::from_str(json).ok()?;
    let node = root.as_array()?.iter().find(|o| {
        o["type"] == "PipeWire:Interface:Node" && o["info"]["props"]["node.name"] == name
    })?;
    let props = node["info"]["params"]["Props"].as_array()?.first()?;
    let volume = props["volume"].as_f64().unwrap_or(1.0);
    let gain = props["channelVolumes"]
        .as_array()?
        .iter()
        .filter_map(Value::as_f64)
        .fold(0.0_f64, f64::max)
        * volume;
    (gain > 0.0).then(|| gain.cbrt() * 100.0)
}

/// Id numérico de un nodo, para `wpctl`.
fn sink_id(json: &str, name: &str) -> Option<u32> {
    let root: Value = serde_json::from_str(json).ok()?;
    root.as_array()?
        .iter()
        .find(|o| o["type"] == "PipeWire:Interface:Node" && o["info"]["props"]["node.name"] == name)
        .and_then(|o| number(&o["id"]))
}

/// Volumen medido del nodo, o `None` si no se pudo saber. Nunca adivina.
pub fn read_volume_percent(name: &str) -> Option<f64> {
    sink_volume_percent(&PwDump.dump().ok()?, name)
}

/// Baja el nodo a la unidad. Solo se llama si el usuario lo pide.
pub fn bring_to_unity(name: &str) -> bool {
    let Some(id) = PwDump.dump().ok().and_then(|json| sink_id(&json, name)) else {
        return false;
    };
    output_within(
        {
            let mut cmd = Command::new("wpctl");
            cmd.args(["set-volume", &id.to_string(), "1.0"]);
            cmd
        },
        DUMP_LIMIT,
    )
    .is_ok_and(|out| out.status.success())
}

pub fn resolve(nodes: &[SinkNode], card: u32, device: u32) -> NodeLookup {
    let found: Vec<&SinkNode> = nodes
        .iter()
        .filter(|n| n.card == card && n.device.is_none_or(|d| d == device))
        .collect();
    match found.as_slice() {
        [] => NodeLookup::Absent,
        [n] if n.device.is_some() && nameable(&n.name) => NodeLookup::Found(n.name.clone()),
        [n] if n.device.is_some() => NodeLookup::Unusable(n.name.clone()),
        many => NodeLookup::Ambiguous(many.iter().map(|n| n.name.clone()).collect()),
    }
}

/// De dónde sale el JSON.
pub trait DumpSource: Send {
    fn dump(&self) -> Result<String, String>;
}

pub struct PwDump;

/// Con PipeWire trabado `pw-dump` no vuelve, y lo llama el hilo de audio.
const DUMP_LIMIT: Duration = Duration::from_secs(3);

/// Como `Command::output`, pero si no termina en `limit` se lo mata.
fn output_within(mut command: Command, limit: Duration) -> std::io::Result<Output> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut pipe = child.stdout.take();
    // La salida se lee aparte: si llena el tubo, el hijo no terminaría nunca.
    let (send, receive) = channel();
    std::thread::spawn(move || {
        let mut out = Vec::new();
        let read = pipe.as_mut().map_or(Ok(0), |p| p.read_to_end(&mut out));
        let _ = send.send(read.map(|_| out));
    });
    match receive.recv_timeout(limit) {
        Ok(stdout) => Ok(Output {
            status: child.wait()?,
            stdout: stdout?,
            stderr: Vec::new(),
        }),
        Err(_) => {
            child.kill()?;
            child.wait()?;
            Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "no contestó a tiempo",
            ))
        }
    }
}

impl DumpSource for PwDump {
    /// Bloquea hasta que `pw-dump` termina: no llamar desde el hilo de la UI.
    fn dump(&self) -> Result<String, String> {
        let out = output_within(Command::new("pw-dump"), DUMP_LIMIT)
            .map_err(|e| format!("pw-dump: {e}"))?;
        if !out.status.success() {
            return Err(format!("pw-dump: {}", out.status));
        }
        String::from_utf8(out.stdout).map_err(|e| format!("pw-dump: {e}"))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Un nodo recortado de `pw-dump`.
    pub(crate) fn node(name: &str, props: &str) -> String {
        format!(
            r#"{{"id":50,"type":"PipeWire:Interface:Node","info":{{"props":{{
            "media.class":"Audio/Sink","node.name":"{name}",{props}}}}}}}"#
        )
    }

    pub(crate) fn dump(nodes: &[String]) -> String {
        let device = r#"{"id":40,"type":"PipeWire:Interface:Device","info":{"props":{}}}"#;
        format!("[{device},{}]", nodes.join(","))
    }

    /// Números como texto en uno y como número en el otro.
    pub(crate) fn alpha() -> String {
        node(
            "alsa_output.usb-Alpha-00.analog-stereo",
            r#""api.alsa.pcm.card":"1","alsa.card":"1","alsa.device":"0""#,
        )
    }

    fn beta() -> String {
        node(
            "alsa_output.usb-Beta-00.pro-output-0",
            r#""api.alsa.pcm.card":2,"alsa.device":0"#,
        )
    }

    fn lookup(json: &str, card: u32) -> NodeLookup {
        resolve(&parse_dump(json).unwrap(), card, 0)
    }

    #[test]
    fn a_dump_that_never_ends_is_killed() {
        let mut sleep = Command::new("sleep");
        sleep.arg("30");
        let started = std::time::Instant::now();
        let err = output_within(sleep, Duration::from_millis(100)).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn one_dac_resolves() {
        assert_eq!(
            lookup(&dump(&[alpha()]), 1),
            NodeLookup::Found("alsa_output.usb-Alpha-00.analog-stereo".into())
        );
    }

    #[test]
    fn two_dacs_resolve_each_to_its_own() {
        let json = dump(&[beta(), alpha()]);
        assert_eq!(
            lookup(&json, 1).name(),
            Some("alsa_output.usb-Alpha-00.analog-stereo")
        );
        assert_eq!(
            lookup(&json, 2).name(),
            Some("alsa_output.usb-Beta-00.pro-output-0")
        );
    }

    #[test]
    fn a_missing_node_is_absent() {
        assert_eq!(lookup(&dump(&[alpha()]), 2), NodeLookup::Absent);
        assert_eq!(
            resolve(&parse_dump(&dump(&[alpha()])).unwrap(), 1, 1),
            NodeLookup::Absent
        );
    }

    #[test]
    fn what_cannot_be_told_apart_is_ambiguous() {
        let twice = dump(&[alpha(), alpha()]);
        assert!(matches!(lookup(&twice, 1), NodeLookup::Ambiguous(n) if n.len() == 2));
        let blind = node("alsa_output.x", r#""api.alsa.pcm.card":"1""#);
        assert!(matches!(lookup(&dump(&[blind]), 1), NodeLookup::Ambiguous(n) if n.len() == 1));
    }

    #[test]
    fn a_name_alsa_cannot_take_is_unusable() {
        let odd = node("alsa_output.a,b", r#""alsa.card":1,"alsa.device":0"#);
        assert_eq!(
            lookup(&dump(&[odd]), 1),
            NodeLookup::Unusable("alsa_output.a,b".into())
        );
    }
}
