// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (C) 2026 Orozco Sergio Sebastián — https://github.com/SSOROZCO/AURUM
// Parte de AURUM. Hecho en Mendoza, Argentina. Mate, los Andes y buen oído.
// src/server_sink.rs
//! El sink del servidor compartido: PipeWire por su PCM de ALSA. Todavía sin
//! conectar a la app.
//!
//! Lo que el plug diga de sí mismo es información, no prueba. La prueba sale
//! del `hw_params`, el estado y el `stream` del dispositivo en `/proc`.
#![allow(dead_code)]

use std::path::{Path, PathBuf};

use alsa::pcm::{Access, HwParams, PCM, State};
use alsa::{Direction, ValueOr};

use crate::alsa_sink::{
    BUFFER, CLOSE_WAIT_LIMIT, PERIOD, Stage, alsa_format, closer, drain_pcm, failed, flush_pcm,
    not_open, pending_pcm, release, sample_bytes, sample_format, write_frames,
};
use crate::hal::{
    Attempt, DevicePath, PcmSink, Prepared, ServerEvidence, SinkError, SinkErrorKind, Target,
    Written, block_matches,
};
use crate::packer::SampleBlock;
use crate::probe::{
    PROC_ASOUND, SampleFormat, parse_device_hw_params, parse_momentary_freq, parse_status,
};

/// El PCM de PipeWire y, si no está el plugin, el mismo detrás de `plug`.
/// Nunca `default`.
const SERVER_PCMS: [&str; 2] = ["pipewire", "plug:pipewire"];

/// Qué dice el dispositivo de la tasa. Sin tasa o sin formato no es lectura.
pub fn server_evidence(
    device_rate: Option<u32>,
    device_format: Option<SampleFormat>,
    carrier: u32,
) -> ServerEvidence {
    match (device_rate, device_format) {
        (Some(rate), Some(_)) if rate == carrier => ServerEvidence::Matches,
        (Some(rate), Some(_)) if rate > 0 => ServerEvidence::Resampled(rate),
        _ => ServerEvidence::Unreadable,
    }
}

/// El readback del plug nunca rechaza: se anota lo que difiera y se informa.
fn server_readback(rate: u32, format: SampleFormat, got: Prepared) -> Prepared {
    if got.rate != Some(rate) || got.format != Some(format) {
        eprintln!(
            "server_sink: el plug informa {:?} {:?}; se pidió {rate} {format:?}",
            got.rate, got.format
        );
    }
    got
}

/// Carpeta de la tarjeta en `/proc/asound` y número de dispositivo, desde
/// `hw:CARD=Q1,DEV=0` o `hw:1,0`. `/proc/asound/<id>` enlaza a `cardN`.
fn card_of(device: &DevicePath) -> Option<(String, u32)> {
    let rest = device.0.strip_prefix("hw:")?;
    let mut parts = rest.split(',');
    let card = parts.next()?;
    let card = match card.strip_prefix("CARD=") {
        Some(id) => id.to_string(),
        None => format!("card{}", card.parse::<u32>().ok()?),
    };
    let dev = match parts.next() {
        Some(d) => d.strip_prefix("DEV=").unwrap_or(d).parse().ok()?,
        None => 0,
    };
    if card.is_empty() || card.contains(['/', '.']) {
        return None;
    }
    Some((card, dev))
}

fn running_status(card: &Path, device: u32) -> bool {
    std::fs::read_to_string(card.join(format!("pcm{device}p/sub0/status")))
        .is_ok_and(|text| parse_status(&text).is_flowing())
}

/// El dispositivo de reproducción de la tarjeta que está en `Running`,
/// empezando por el elegido.
fn running_device(card: &Path, preferred: u32) -> Option<u32> {
    if running_status(card, preferred) {
        return Some(preferred);
    }
    let mut others: Vec<u32> = std::fs::read_dir(card)
        .ok()?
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
    others.sort_unstable();
    others.into_iter().find(|&d| running_status(card, d))
}

/// Los PCM a probar. El nodo va en el nombre. `plug` exige el esclavo entre
/// comillas: sin ellas ALSA lee `pipewire:NODE` como un parámetro suyo.
fn server_pcms(node: Option<&str>) -> [String; 2] {
    match node {
        None => SERVER_PCMS.map(String::from),
        Some(n) => [
            format!("pipewire:NODE={n}"),
            format!("plug:SLAVE=\"pipewire:NODE={n}\""),
        ],
    }
}

/// El nodo tiene que llegar a ALSA tal cual. `=` y la coma parten los
/// argumentos, las comillas y la barra cambian el texto y un espacio inicial
/// se pierde.
pub(crate) fn nameable(node: &str) -> bool {
    !node.is_empty()
        && !node.contains(|c: char| {
            c.is_control() || c.is_whitespace() || matches!(c, ',' | '\'' | '"' | '\\' | '=')
        })
}

/// Abre el primer PCM que exista. Solo `Gone` pasa al siguiente.
fn open_first(names: &[String]) -> Result<PCM, SinkError> {
    let mut last = SinkError::new(SinkErrorKind::OpenFailed);
    for name in names {
        match PCM::new(name, Direction::Playback, true) {
            Ok(pcm) => return Ok(pcm),
            Err(e) => {
                eprintln!("server_sink: {name}: {e}");
                last = failed(Stage::Open, e);
                if last.kind != SinkErrorKind::Gone {
                    break;
                }
            }
        }
    }
    // Falta el plugin o el servidor: no es que "desapareció" el DAC.
    Err(SinkError {
        kind: SinkErrorKind::OpenFailed,
        ..last
    })
}

struct Open {
    pcm: PCM,
    format: SampleFormat,
    channels: usize,
    rate: u32,
    can_pause: bool,
    paused: bool,
}

pub struct ServerSink {
    device: DevicePath,
    node: Option<String>,
    pcm_name: Option<String>,
    proc_root: PathBuf,
    open: Option<Open>,
    xruns: u64,
}

impl ServerSink {
    /// `device` es el DAC por donde se espera que salga: ahí se mide.
    pub fn new(device: DevicePath, node: Option<String>) -> Self {
        Self {
            device,
            node,
            pcm_name: None,
            proc_root: PathBuf::from(PROC_ASOUND),
            open: None,
            xruns: 0,
        }
    }

    /// Otro PCM en lugar de los de PipeWire, para pruebas.
    pub fn with_pcm(mut self, name: &str) -> Self {
        self.pcm_name = Some(name.to_string());
        self
    }

    #[cfg(test)]
    fn with_proc_root(mut self, root: PathBuf) -> Self {
        self.proc_root = root;
        self
    }

    fn open_pcm(&self) -> Result<PCM, SinkError> {
        // Un nodo que no se puede nombrar es un error, no "sin nodo".
        if self.node.as_deref().is_some_and(|n| !nameable(n)) {
            return Err(SinkError::new(SinkErrorKind::OpenFailed)
                .noted("el nombre del nodo no se puede pasar a ALSA"));
        }
        match &self.pcm_name {
            Some(name) => open_first(std::slice::from_ref(name)),
            None => open_first(&server_pcms(self.node.as_deref())),
        }
    }

    /// Con qué nombre espera el cerrador los cierres de este sink: por
    /// dispositivo, como `AlsaSink`.
    fn close_key(&self) -> String {
        format!("servidor:{}", self.device.0)
    }

    fn close(&mut self) {
        if let Some(open) = self.open.take() {
            release(&self.close_key(), open.pcm);
        }
    }

    /// Carpeta de la tarjeta y el dispositivo que está corriendo.
    fn running_pcm(&self) -> Option<(PathBuf, u32)> {
        let (card, preferred) = card_of(&self.device)?;
        let card = self.proc_root.join(card);
        let device = running_device(&card, preferred)?;
        Some((card, device))
    }
}

fn negotiate(pcm: &PCM, attempt: &Attempt) -> Result<Prepared, SinkError> {
    let Some(format) = alsa_format(attempt.format) else {
        return Err(SinkError::new(SinkErrorKind::FormatRejected));
    };
    let run = || -> alsa::Result<Prepared> {
        {
            let hwp = HwParams::any(pcm)?;
            hwp.set_access(Access::RWInterleaved)?;
            hwp.set_format(format)?;
            hwp.set_channels(attempt.channels)?;
            hwp.set_rate(attempt.rate, ValueOr::Nearest)?;
            hwp.set_period_size_near(PERIOD, ValueOr::Nearest)?;
            hwp.set_buffer_size_near(BUFFER)?;
            pcm.hw_params(&hwp)?;
        }
        let got = pcm.hw_params_current()?;
        let swp = pcm.sw_params_current()?;
        swp.set_start_threshold(got.get_buffer_size()?)?;
        pcm.sw_params(&swp)?;
        Ok(Prepared {
            rate: got.get_rate().ok(),
            format: got.get_format().ok().map(sample_format),
        })
    };
    run().map_err(|e| failed(Stage::Negotiate, e))
}

impl PcmSink for ServerSink {
    fn device(&self) -> &DevicePath {
        &self.device
    }

    fn prepare(&mut self, attempt: &Attempt) -> Result<Prepared, SinkError> {
        self.close();
        self.xruns = 0;
        if attempt.target != Target::Server {
            return Err(SinkError::new(SinkErrorKind::OpenFailed));
        }
        if !closer().wait(&self.close_key(), CLOSE_WAIT_LIMIT) {
            return Err(SinkError::new(SinkErrorKind::Busy)
                .noted("nuestro cierre anterior sigue pendiente tras 2 s"));
        }
        let pcm = self.open_pcm()?;
        let got = match negotiate(&pcm, attempt) {
            Ok(got) => got,
            Err(error) => {
                release(&self.close_key(), pcm);
                return Err(error);
            }
        };
        let prepared = server_readback(attempt.rate, attempt.format, got);
        let can_pause = pcm.hw_params_current().is_ok_and(|h| h.can_pause());
        self.open = Some(Open {
            pcm,
            format: attempt.format,
            channels: attempt.channels as usize,
            rate: attempt.rate,
            can_pause,
            paused: false,
        });
        Ok(prepared)
    }

    fn write(&mut self, block: &SampleBlock<'_>) -> Result<Written, SinkError> {
        let open = self.open.as_ref().ok_or_else(|| not_open("write"))?;
        if open.paused {
            return Err(not_open("write").noted("en pausa"));
        }
        let bytes = block.to_bytes();
        let frame = sample_bytes(open.format) * open.channels;
        if !block_matches(block, open.format) || bytes.len() % frame != 0 {
            return Err(SinkError::new(SinkErrorKind::PackFailed));
        }
        write_frames(
            &open.pcm,
            open.format,
            open.channels,
            &bytes,
            &mut self.xruns,
        )
    }

    /// Mide el dispositivo que está corriendo en la tarjeta elegida.
    fn momentary_hz(&mut self) -> Option<f64> {
        self.open.as_ref()?;
        let (card, device) = self.running_pcm()?;
        let path = card.join(format!("stream{device}"));
        match std::fs::read_to_string(&path) {
            Ok(text) => parse_momentary_freq(&text),
            Err(e) => {
                eprintln!("server_sink: {}: {e}", path.display());
                None
            }
        }
    }

    fn evidence(&mut self) -> Option<ServerEvidence> {
        let carrier = self.open.as_ref()?.rate;
        let params = self.running_pcm().and_then(|(card, device)| {
            std::fs::read_to_string(card.join(format!("pcm{device}p/sub0/hw_params"))).ok()
        });
        let params = parse_device_hw_params(&params.unwrap_or_default());
        Some(server_evidence(params.rate, params.format, carrier))
    }

    fn server_node(&self) -> Option<&str> {
        self.node.as_deref()
    }

    fn running(&mut self) -> bool {
        self.open
            .as_ref()
            .is_some_and(|o| o.pcm.state() == State::Running)
    }

    fn pause(&mut self) -> Result<(), SinkError> {
        let open = self.open.as_mut().ok_or_else(|| not_open("pause"))?;
        if open.pcm.state() == State::Running {
            let result = if open.can_pause {
                open.pcm.pause(true)
            } else {
                // Sin pausa real se descarta lo encolado, para no contar un
                // corte que no fue.
                open.pcm.drop().and_then(|()| open.pcm.prepare())
            };
            result.map_err(|e| failed(Stage::Control, e))?;
        }
        open.paused = true;
        Ok(())
    }

    fn resume(&mut self) -> Result<(), SinkError> {
        let open = self.open.as_mut().ok_or_else(|| not_open("resume"))?;
        let result = match open.pcm.state() {
            State::Paused => open.pcm.pause(false),
            State::Suspended => open.pcm.prepare(),
            _ => Ok(()),
        };
        result.map_err(|e| failed(Stage::Control, e))?;
        open.paused = false;
        Ok(())
    }

    fn drain(&mut self) -> Result<(), SinkError> {
        self.resume()?;
        let open = self.open.as_ref().ok_or_else(|| not_open("drain"))?;
        drain_pcm(&open.pcm, open.rate)
    }

    /// Si el plug no admite el rewind se declara; el motor reabre.
    fn flush(&mut self) -> Result<(), SinkError> {
        let open = self.open.as_ref().ok_or_else(|| not_open("flush"))?;
        flush_pcm(&open.pcm).inspect_err(|e| {
            eprintln!("server_sink: el plug no pudo descartar la cola: {e:?}");
        })
    }

    fn pending_frames(&mut self) -> Option<u64> {
        pending_pcm(&self.open.as_ref()?.pcm)
    }

    fn stop(&mut self) {
        self.close();
    }

    fn xruns(&self) -> u64 {
        self.xruns
    }
}

impl Drop for ServerSink {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hal::{DspState, RungId};

    const Q1: &str = "hw:CARD=Q1,DEV=0";

    fn attempt(target: Target) -> Attempt {
        Attempt {
            rung: RungId::Shared,
            target,
            rate: 44_100,
            format: SampleFormat::S32Le,
            channels: 2,
            resampler: None,
            dsp: DspState::default(),
        }
    }

    fn null() -> ServerSink {
        ServerSink::new(DevicePath(Q1.into()), None).with_pcm("null")
    }

    /// Un `/proc/asound` de mentira con la tarjeta Q1.
    fn proc(name: &str, status: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("aurum-srv-{}-{name}", std::process::id()));
        let sub = root.join("Q1/pcm0p/sub0");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::write(sub.join("status"), status).unwrap();
        std::fs::write(
            sub.join("hw_params"),
            "format: S32_LE\nrate: 48000 (48000/1)\n",
        )
        .unwrap();
        std::fs::write(
            root.join("Q1/stream0"),
            "  Momentary freq = 47999 Hz (0x5.ffff)\n",
        )
        .unwrap();
        root
    }

    #[test]
    fn evidence_matches_the_carrier() {
        let e = server_evidence(Some(44_100), Some(SampleFormat::S32Le), 44_100);
        assert_eq!(e, ServerEvidence::Matches);
    }

    #[test]
    fn evidence_gives_the_device_rate_when_resampled() {
        let e = server_evidence(Some(48_000), Some(SampleFormat::S16Le), 44_100);
        assert_eq!(e, ServerEvidence::Resampled(48_000));
    }

    #[test]
    fn evidence_without_rate_or_format_is_unreadable() {
        let s32 = Some(SampleFormat::S32Le);
        assert_eq!(
            server_evidence(None, s32, 44_100),
            ServerEvidence::Unreadable
        );
        assert_eq!(
            server_evidence(Some(0), s32, 44_100),
            ServerEvidence::Unreadable
        );
        assert_eq!(
            server_evidence(Some(44_100), None, 44_100),
            ServerEvidence::Unreadable
        );
    }

    #[test]
    fn a_different_plug_readback_is_not_a_failure() {
        let got = Prepared {
            rate: Some(48_000),
            format: Some(SampleFormat::S16Le),
        };
        assert_eq!(server_readback(44_100, SampleFormat::S32Le, got), got);
    }

    #[test]
    fn only_server_targets_are_accepted() {
        let mut sink = null();
        let exclusive = attempt(Target::Exclusive(DevicePath(Q1.into())));
        assert_eq!(
            sink.prepare(&exclusive).unwrap_err().kind,
            SinkErrorKind::OpenFailed
        );
        assert!(sink.prepare(&attempt(Target::Server)).is_ok());
    }

    #[test]
    fn default_is_never_used() {
        assert_eq!(SERVER_PCMS, ["pipewire", "plug:pipewire"]);
    }

    #[test]
    fn null_flushes_without_closing() {
        let mut sink = null();
        sink.prepare(&attempt(Target::Server)).unwrap();
        sink.write(&SampleBlock::S32(&[0; 4])).unwrap();
        sink.flush().unwrap();
        assert!(sink.open.is_some());
        assert_eq!(sink.write(&SampleBlock::S32(&[0; 4])).unwrap().samples, 4);
        sink.stop();
        assert!(sink.flush().is_err());
        assert_eq!(sink.pending_frames(), None);
    }

    #[test]
    fn null_opens_and_writes() {
        let mut sink = null();
        sink.prepare(&attempt(Target::Server)).unwrap();
        let written = sink.write(&SampleBlock::S32(&[0; 4])).unwrap();
        assert_eq!(written.samples, 4);
        sink.stop();
    }

    #[test]
    fn the_node_goes_in_the_pcm_name() {
        assert_eq!(server_pcms(None), ["pipewire", "plug:pipewire"]);
        assert_eq!(
            server_pcms(Some("alsa_output.usb-Q1")),
            [
                "pipewire:NODE=alsa_output.usb-Q1",
                "plug:SLAVE=\"pipewire:NODE=alsa_output.usb-Q1\"",
            ]
        );
    }

    #[test]
    fn a_node_that_cannot_be_named_is_an_error() {
        let bad = [
            "", "a\0b", "a,b", "a'b", "a\"b", "a\\b", "a=b", "a b", " ab", "a\nb",
        ];
        for node in bad {
            let node_name = Some(node.to_string());
            let mut sink = ServerSink::new(DevicePath(Q1.into()), node_name).with_pcm("null");
            let error = sink.prepare(&attempt(Target::Server)).unwrap_err();
            assert_eq!(error.kind, SinkErrorKind::OpenFailed, "{node:?}");
        }
        assert!(nameable("alsa_output.usb-FiiO_Q1-00.analog-stereo"));
    }

    #[test]
    fn a_missing_pcm_falls_to_the_next_name() {
        let missing = "aurum_no_existe".to_string();
        assert!(open_first(&[missing.clone(), "null".to_string()]).is_ok());
        let error = open_first(&[missing]).err().unwrap();
        assert_eq!(error.kind, SinkErrorKind::OpenFailed);
    }

    #[test]
    fn prepare_waits_for_its_own_pending_close() {
        // Dispositivo propio, para no frenar a las otras pruebas.
        let device = DevicePath("hw:CARD=Espera,DEV=0".into());
        let mut sink = ServerSink::new(device, None).with_pcm("null");
        let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen = std::sync::Arc::clone(&done);
        closer().close(&sink.close_key(), move || {
            std::thread::sleep(std::time::Duration::from_millis(200));
            seen.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        sink.prepare(&attempt(Target::Server)).unwrap();
        assert!(done.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn momentary_needs_a_running_stream() {
        for (name, status, expected) in [
            ("closed", "closed\n", None),
            ("prepared", "state: PREPARED\n", None),
            ("running", "state: RUNNING\n", Some(47_999.0)),
        ] {
            let mut sink = null().with_proc_root(proc(name, status));
            sink.prepare(&attempt(Target::Server)).unwrap();
            assert_eq!(sink.momentary_hz(), expected, "{name}");
        }
    }

    #[test]
    fn evidence_comes_from_the_running_device() {
        let mut sink = null().with_proc_root(proc("evidence", "state: RUNNING\n"));
        assert_eq!(sink.evidence(), None);
        sink.prepare(&attempt(Target::Server)).unwrap();
        assert_eq!(sink.evidence(), Some(ServerEvidence::Resampled(48_000)));
        let mut idle = null().with_proc_root(proc("idle", "closed\n"));
        idle.prepare(&attempt(Target::Server)).unwrap();
        assert_eq!(idle.evidence(), Some(ServerEvidence::Unreadable));
    }
}
