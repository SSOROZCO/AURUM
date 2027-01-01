use crate::TrackEntry;
use crate::db::TrackDatabase;
use crate::utils::meta_to_track_entry;
use std::collections::HashSet;
use std::path::PathBuf;

pub enum ScanMsg {
    Total(usize),
    Track(TrackEntry),
    Done(ScanSummary),
}

#[derive(Default)]
pub struct ScanSummary {
    /// Archivos de audio encontrados, nuevos o no.
    pub found: usize,
    pub skipped: usize,
    /// No se pudo leer la carpeta escaneada.
    pub failed: bool,
}

/// Spawn a background thread that discovers and analyzes audio files in `folder`.
/// Tracks already present in `existing` are skipped. Results are sent over `tx`.
pub fn start_scan(
    folder: PathBuf,
    db: std::sync::Arc<TrackDatabase>,
    existing: HashSet<String>,
    tx: async_channel::Sender<ScanMsg>,
) {
    std::thread::spawn(move || {
        use rayon::prelude::*;

        let (paths, skipped) = match crate::audio::collect_audio_files(&folder) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("Error scanning folder: {e}");
                let summary = ScanSummary {
                    failed: true,
                    ..Default::default()
                };
                let _ = tx.try_send(ScanMsg::Done(summary));
                return;
            }
        };
        let found = paths.len();

        paths.par_iter().for_each(|path| {
            if existing.contains(&*path.to_string_lossy()) {
                store_year(&db, path);
                store_album(&db, path);
            }
        });

        let new_paths: Vec<_> = paths
            .into_iter()
            .filter(|p| !existing.contains(&*p.to_string_lossy()))
            .collect();

        let _ = tx.try_send(ScanMsg::Total(new_paths.len()));

        new_paths.par_iter().for_each(|path| {
            if let Ok(Some(meta)) = db.get_track_meta(path) {
                // Indexado antes de guardar el año: se completa al reescanear.
                store_year(&db, path);
                store_album(&db, path);
                let _ = tx.try_send(ScanMsg::Track(meta_to_track_entry(&meta)));
                return;
            }

            match crate::audio::read_metadata(path) {
                Ok((meta, cover_art)) => {
                    let entry = meta_to_track_entry(&meta);
                    if let Err(e) = db.put_meta(&meta) {
                        eprintln!("Failed to cache track meta: {e}");
                    }
                    // Antes de enviar el tema, para que ya se pueda mostrar.
                    store_year(&db, path);
                    store_album(&db, path);
                    if let Some(bytes) = cover_art {
                        if let Err(e) = db.put_cover(path, &bytes) {
                            eprintln!("Failed to cache cover art: {e}");
                        }
                    }
                    let _ = tx.try_send(ScanMsg::Track(entry));
                }
                Err(e) => {
                    eprintln!("Failed to read metadata for {}: {e}", path.display());
                }
            }
        });

        let summary = ScanSummary {
            found,
            skipped,
            failed: false,
        };
        let _ = tx.try_send(ScanMsg::Done(summary));
    });
}

/// Lee y guarda el año una sola vez por archivo, también si no tiene.
fn store_year(db: &TrackDatabase, path: &std::path::Path) {
    if !matches!(db.get_year(path), Ok(None)) {
        return;
    }
    match crate::audio::read_year(path) {
        Ok(year) => {
            if let Err(e) = db.put_year(path, year.unwrap_or(0)) {
                eprintln!("Failed to cache track year: {e}");
            }
        }
        // Sin anotar: se reintenta en el próximo escaneo.
        Err(e) => eprintln!("Failed to read year for {}: {e}", path.display()),
    }
}

fn store_album(db: &TrackDatabase, path: &std::path::Path) {
    if matches!(db.get_album(path), Ok(Some(_))) {
        return;
    }
    match crate::audio::read_album(path) {
        Ok(album) => {
            if let Err(e) = db.put_album(path, album.as_deref().unwrap_or_default()) {
                eprintln!("Failed to cache track album: {e}");
            }
        }
        Err(e) => eprintln!("Failed to read album for {}: {e}", path.display()),
    }
}
