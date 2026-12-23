mod app;
mod audio;
mod db;
mod dsd;
mod mpris;
mod brugv;
mod scan;
mod state;
mod track_list;
mod utils;
mod waveform;

use anyhow::Result;
use app::App;
use db::{PlayerState, TrackDatabase};
use track_list::TrackListController;
use std::rc::Rc;

slint::include_modules!();

fn copy_dir_all(src: &std::path::Path, dst: &std::path::Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let target = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_all(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

fn main() -> Result<()> {
    let backend = i_slint_backend_winit::Backend::builder()
        .with_window_attributes_hook(|attrs| {
            attrs.with_theme(Some(i_slint_backend_winit::winit::window::Theme::Dark))
        })
        .build()?;
    slint::platform::set_platform(Box::new(backend))?;
    slint::set_xdg_app_id("aurum")?;

    let state_base = dirs::state_dir()
        .or_else(|| dirs::data_local_dir())
        .expect("could not determine data directory");
    let db_dir = state_base.join("aurum");

    // One-time migration from the slix-player state dir: copy, never move,
    // so the old data stays untouched as a fallback.
    if !db_dir.join("aurum.db").exists() {
        let old_db = state_base.join("slix-player").join("slix-player.db");
        if old_db.exists() {
            eprintln!("AURUM: migrating state from {}", old_db.display());
            copy_dir_all(&old_db, &db_dir.join("aurum.db"))?;
        }
    }

    std::fs::create_dir_all(&db_dir)?;

    eprintln!("reading db from {}", db_dir.display());

    let db = std::sync::Arc::new(TrackDatabase::open(db_dir.join("aurum.db"))?);

    let saved_state = db
        .get_player_state()
        .ok()
        .flatten()
        .unwrap_or(PlayerState::default());

    let window = AppWindow::new()?;

    let track_list = TrackListController::new(&window);
    track_list.register_callbacks();

    // Salida a la frecuencia elegida en ajustes, salvo que PipeWire la
    // cape: ahi se abre a la tasa permitida y remuestrea solo BRUGV.
    // Buffer amplio (~85 ms). Si el dispositivo lo rechaza, sink por defecto.
    let chosen_rate = db.get_output_rate();
    let rate = utils::effective_output_rate(chosen_rate);
    // PipeWire's default quantum is 1024 frames: 21 ms at 48 kHz but
    // only 2.7 ms at 384 kHz, too tight for track changes. Ask for a
    // quantum that keeps roughly the 48 kHz margin at high rates.
    if rate > 192000 && std::env::var_os("PIPEWIRE_LATENCY").is_none() {
        unsafe { std::env::set_var("PIPEWIRE_LATENCY", format!("16384/{}", rate)) };
    }
    if rate != chosen_rate {
        eprintln!("AURUM: {} Hz no esta en clock.allowed-rates de PipeWire, salida a {} Hz", chosen_rate, rate);
    }
    let mut stream = rodio::DeviceSinkBuilder::from_default_device()
        .and_then(|b| b.with_sample_rate(std::num::NonZero::new(rate).unwrap()).with_buffer_size(rodio::cpal::BufferSize::Fixed(4096 * rate / 48000)).open_stream())
        .or_else(|_| rodio::DeviceSinkBuilder::open_default_sink())
        .map_err(|e| anyhow::anyhow!("Failed to open audio output: {e}"))?;
    stream.log_on_drop(false);
    eprintln!("AURUM salida: {} Hz, {} canales", stream.config().sample_rate().get(), stream.config().channel_count().get());
    let sink = Rc::new(rodio::Player::connect_new(stream.mixer()));
    sink.pause();
    sink.set_volume(saved_state.volume);
    window
        .global::<PlayState>()
        .set_volume(saved_state.volume);

    let last_folder = saved_state.last_folder.clone().unwrap_or_default();
    let output_rate = stream.config().sample_rate().get();
    let app = App::build(&window, track_list, sink, db, last_folder, output_rate)?;
    app.register_all();
    app.restore_state(&saved_state);

    window.run()?;

    app.save_state();
    // Flush memtables and compact so write-ahead journals do not linger on disk.
    if let Err(e) = app.db.flush_and_compact() {
        eprintln!("Failed to flush database on exit: {e}");
        let _ = app.db.persist();
    }

    Ok(())
}
