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
