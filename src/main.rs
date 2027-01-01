mod alsa_sink;
mod app;
mod audio;
mod brugv;
mod db;
mod decode;
mod devices;
mod dsd;
mod engine;
mod hal;
mod i18n;
mod ladder;
mod library;
mod mpris;
mod nodes;
mod packer;
mod panel;
mod player;
mod probe;
mod profile;
mod registry;
mod resample;
mod ring;
mod scan;
mod selector;
mod server_sink;
mod session;
mod state;
mod track_list;
mod utils;
mod verdict;
mod waveform;

use anyhow::Result;
use app::App;
use db::{PlayerState, TrackDatabase};
use player::Bylgja;
use track_list::TrackListController;

slint::include_modules!();

#[cfg(test)]
mod quit_tests;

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

/// Un `PIPEWIRE_NODE` heredado pisa a `pipewire:NODE=` y saca el audio por
/// otro DAC. Solo se llama antes de que exista otro hilo.
fn drop_inherited_node() {
    if let Some(value) = std::env::var_os("PIPEWIRE_NODE") {
        // SAFETY: es lo primero de `main`; el proceso todavía tiene un hilo.
        unsafe { std::env::remove_var("PIPEWIRE_NODE") };
        eprintln!("AURUM: se ignora PIPEWIRE_NODE heredado: {value:?}");
    }
}

fn main() -> Result<()> {
    drop_inherited_node();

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
    let library = library::LibraryController::new(&window, db.clone());

    if library.is_first_run() {
        window.set_show_library(true);
    }

    // La frecuencia elegida en ajustes solo decide a qué PCM convierte CRIBA
    // el DSD. Si PipeWire no la permite, se usa una permitida.
    let chosen_rate = db.get_output_rate();
    let output_rate = utils::effective_output_rate(chosen_rate);
    if output_rate != chosen_rate {
        eprintln!(
            "AURUM: {} Hz no esta en clock.allowed-rates de PipeWire, conversión DSD a {} Hz",
            chosen_rate, output_rate
        );
    }
    eprintln!("AURUM: BYLGJA");
    let sink = Bylgja::spawn(db_dir.join("profiles.db"), output_rate);
    // La elección guardada va antes de que se pueda reproducir.
    if let Some(choice) = db
        .get_output_device()
        .and_then(|t| selector::Choice::decode(&t))
    {
        sink.select(choice, false);
    }
    sink.pause();
    sink.set_volume(saved_state.volume);
    window.global::<PlayState>().set_volume(saved_state.volume);

    let last_folder = saved_state.last_folder.clone().unwrap_or_default();
    let app = App::build(
        &window,
        track_list,
        sink,
        db,
        last_folder,
        output_rate,
        library,
    )?;
    app.register_all();
    app.restore_state(&saved_state);

    window.run()?;

    app.save_state();
    app.sink.shutdown();
    // Flush memtables and compact so write-ahead journals do not linger on disk.
    if let Err(e) = app.db.flush_and_compact() {
        eprintln!("Failed to flush database on exit: {e}");
        let _ = app.db.persist();
    }

    Ok(())
}
