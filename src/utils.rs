use crate::db::TrackMeta;
use crate::TrackEntry;
use slint::SharedString;

pub fn format_duration_secs(secs: f64) -> String {
    let total = secs as u64;
    let mins = total / 60;
    let s = total % 60;
    format!("{}:{:02}", mins, s)
}

pub fn format_mtime(secs: i64) -> String {
    if secs == 0 {
        return String::from("—");
    }
    chrono::DateTime::from_timestamp(secs, 0)
        .map(|dt| dt.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|| String::from("—"))
}

pub fn meta_to_track_entry(meta: &TrackMeta) -> TrackEntry {
    TrackEntry {
        artist: SharedString::from(&meta.artist),
        title: SharedString::from(&meta.title),
        duration_text: SharedString::from(format_duration_secs(meta.total_duration_secs)),
        duration_secs: meta.total_duration_secs as f32,
        modified_text: SharedString::from(format_mtime(meta.mtime_secs)),
        mtime_secs: meta.mtime_secs as i32,
        path: SharedString::from(meta.path.to_string_lossy().as_ref()),
    }
}

/// Badge labels derived from data the backend already has (file extension and
/// the cached symphonia metadata). Returns empty strings when a value is unknown.
pub fn tech_labels(path: &str, meta: Option<&TrackMeta>) -> (String, String, String) {
    let format = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_uppercase())
        .unwrap_or_default();
    let (rate, channels) = match meta {
        Some(m) => {
            let hz = m.sample_rate as f64 / 1000.0;
            let rate = if m.sample_rate % 1000 == 0 {
                format!("{} kHz", m.sample_rate / 1000)
            } else {
                format!("{:.1} kHz", hz)
            };
            let channels = match m.channels {
                1 => "Mono".to_string(),
                2 => "Stereo".to_string(),
                n => format!("{n} ch"),
            };
            (rate, channels)
        }
        None => (String::new(), String::new()),
    };
    (format, rate, channels)
}

/// "N tracks · H:MM:SS" summary for the queue header.
pub fn queue_summary(count: usize, total_secs: f64) -> String {
    if count == 0 {
        return String::new();
    }
    let total = total_secs as u64;
    let (h, m, s) = (total / 3600, (total % 3600) / 60, total % 60);
    let dur = if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    };
    let noun = if count == 1 { "track" } else { "tracks" };
    format!("{count} {noun} · {dur}")
}

/// Tasas que PipeWire permite al grafo (clock.allowed-rates), si se puede leer.
pub fn pipewire_allowed_rates() -> Option<Vec<u32>> {
    let out = std::process::Command::new("pw-metadata")
        .args(["-n", "settings"]).output().ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    let line = text.lines().find(|l| l.contains("clock.allowed-rates"))?;
    let inside = line.split('[').nth(1)?.split(']').next()?;
    Some(inside.split(|c: char| !c.is_ascii_digit())
        .filter_map(|w| w.parse::<u32>().ok()).collect())
}

/// Tasa a la que conviene abrir de verdad: si PipeWire no permite la
/// elegida, abrir a la elegida solo logra que el servidor remuestree
/// con su filtro despues de que BRUGV ya subio todo. Mejor abrir a
/// una tasa permitida y que el unico remuestreo sea el nuestro.
pub fn effective_output_rate(chosen: u32) -> u32 {
    match pipewire_allowed_rates() {
        Some(list) if !list.contains(&chosen) => {
            if list.contains(&48000) { 48000 }
            else { list.iter().copied()
                .find(|r| [48000, 88200, 96000, 176400, 192000, 352800, 384000].contains(r))
                .unwrap_or(chosen) }
        }
        _ => chosen,
    }
}
