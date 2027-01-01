// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (C) 2026 Orozco Sergio Sebastián — https://github.com/SSOROZCO/AURUM
// Parte de AURUM. Hecho en Mendoza, Argentina. Mate, los Andes y buen oído.
//! Idiomas de la interfaz. Todos los textos traducibles viven acá.
use crate::Texts;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Lang {
    #[default]
    EnGb,
    EsRp,
}

impl Lang {
    pub fn as_u8(self) -> u8 {
        match self {
            Lang::EnGb => 0,
            Lang::EsRp => 1,
        }
    }

    /// Un valor desconocido vuelve al idioma por defecto.
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Lang::EsRp,
            _ => Lang::EnGb,
        }
    }
}

/// Textos fijos. Los struct van completos, sin `..Default::default()`:
/// si falta un texto en un idioma, no compila.
pub fn texts(lang: Lang) -> Texts {
    match lang {
        Lang::EnGb => english(),
        Lang::EsRp => castellano(),
    }
}

/// Aviso de OUTPUT cuando PipeWire no permite la tasa elegida.
pub fn output_capped(lang: Lang, chosen: &str, running: &str) -> String {
    match lang {
        Lang::EnGb => format!("{chosen} chosen · PipeWire caps it, running at {running}"),
        Lang::EsRp => format!("{chosen} elegida · PipeWire la limita; salida a {running}"),
    }
}

fn english() -> Texts {
    Texts {
        quit: "Quit".into(),
        app_menu: "AURUM menu".into(),
        settings_title: "Settings".into(),
        background_heading: "BACKGROUND".into(),
        builtin_background: "Built-in Libertad".into(),
        custom_background: "Custom image".into(),
        background_hint: "JPG or WebP, around 1920 × 1080 works best. Larger images are scaled down automatically.".into(),
        choose_image: "Choose image…".into(),
        reset: "Reset".into(),
        choose_image_title: "Choose background image".into(),
        images_filter: "Images".into(),
        off: "Off".into(),
        on: "On".into(),
        dim: "Dim".into(),
        soft: "Soft".into(),
        balanced: "Balanced".into(),
        deep: "Deep".into(),
        rate_hint: "kHz · applies on restart".into(),
        device_gone: "Not saved: the device is no longer connected.".into(),
        dsd_rate_heading: "DSD CONVERSION RATE".into(),
        dsd_rate_note: "Only used to convert DSD; PCM does not use it. A change applies on restart.".into(),
        shortcuts_heading: "SHORTCUTS".into(),
        shortcuts_left: "Space — Play / Pause\n← → — Seek 5 s\nShift ← → — Seek 30 s\n0–9 — Jump to 0–90%\nHome — Restart track\nCtrl ← → — Previous / Next\n↑ ↓ — Volume\nM — Mute".into(),
        shortcuts_right: "S — Shuffle\nR — Repeat Off → All → One\nL — Go to playing track\nCtrl+F or / — Search\nEnter — Play first match\nEsc — Clear search\nCtrl+O — Open Folder\nCtrl+B — Library\nCtrl+, — Settings\nCtrl+Q — Quit".into(),
        add_folder: "Add folder".into(),
        add_folder_title: "Add folder to library".into(),
        library_folders: "Library folders".into(),
        remove_named: "Remove ".into(),
        confirm_before: "Remove ".into(),
        confirm_after: " from the library? It will be removed from the index; your files will not be touched.".into(),
        cancel: "Cancel".into(),
        remove: "Remove".into(),
        rescan: "Rescan".into(),
        no_folders: "No folders yet.".into(),
        scanning: "Scanning…".into(),
        no_match: "No folder matches your search".into(),
        empty_library: "Your library is empty.".into(),
        no_tracks: "No tracks were found in your folders. Check that they contain audio and that the disk is connected.".into(),
        search_folders: "Search folders…".into(),
        clear_library: "Empty library".into(),
        clear_confirm: "Empty the library? Only AURUM's index and its list of folders will be removed; your files will not be touched.".into(),
        clear: "Empty".into(),
        about_title: "About".into(),
        search_music: "Search music...".into(),
        back: "Back".into(),
        library: "Library".into(),
        select_folder_title: "Select music folder".into(),
        open_folder_about: "About Open Folder".into(),
        open_folder_info: "Opens a folder without adding it to your library folders. AURUM remembers the last folder you opened.".into(),
        repeat_off: "Repeat: Off".into(),
        repeat_all: "Repeat: All".into(),
        repeat_one: "Repeat: One".into(),
        now_playing: "Now playing".into(),
        paused: "Paused".into(),
        verdict_measuring: "Measuring…".into(),
        device_held: "Paused: the device is still held.".into(),
        device_heading: "DEVICE".into(),
        device_hint: "Changing it releases the current one. Press play to carry on.".into(),
        exclusive_mode: "Exclusive mode".into(),
        exclusive_volume: "To protect your hearing, AURUM never raises the volume on its own. For bit-perfect, turn it up to maximum and adjust from the DAC.".into(),
        exclusive_hint: "In exclusive mode AURUM takes the device and other apps cannot use it.".into(),
        confirm: "Confirm".into(),
        keep_off: "Leave off".into(),
        reconfirm: "Exclusive mode was turned off when this device's profile was updated. Confirm it, or leave it off.".into(),
        reconfirm_notice: "Exclusive mode is off until you confirm it in Settings.".into(),
        shared_only: "Shared only: this card does not publish its capabilities.".into(),
        no_node: "No PipeWire node: shared audio goes to the default device.".into(),
        not_present: "The chosen device is not connected, so audio plays shared through the default output. Pick another, or reconnect it.".into(),
        none_found: "No output devices found.".into(),
        no_profiles: "Profiles are unavailable: everything plays shared.".into(),
        weak_identity: "No readable serial number: identical units share this setting.".into(),
        unverified: "This device could not be verified, so exclusive mode is off for now.".into(),
        serial_unreadable: "Not saved: the serial number of this device could not be read.".into(),
        save_failed: "Not saved".into(),
        stream_held: "Paused: the stream stays open.".into(),
        released_kept: "Device released, position kept".into(),
        fix_server_volume: "Bring it to 100%".into(),
        engine_stalled: "BYLGJA is not responding. Close AURUM and open it again.".into(),
        failed_open: "Could not play this track".into(),
        failed_playing: "Playback stopped".into(),
        failed_seek: "Could not jump".into(),
        failed_hint: "Press play to try again, or next to skip.".into(),
        failed_rate: "sample rate conversion is not possible".into(),
        failed_internal: "internal audio error".into(),
        volume_locked: "Set the volume on the DAC".into(),
        dac_busy: "DAC busy: another application is using it".into(),
        pick_track: "Pick a track from the queue".into(),
        open_a_folder: "Open a folder with music".into(),
        queue: "Queue".into(),
        col_artist: "Artist".into(),
        col_title: "Title".into(),
        col_time: "Time".into(),
        col_date: "Date".into(),
        unknown_artist: "Unknown Artist".into(),
        version: "Version".into(),
        tagline: "A lightweight, folder-based hi-fi player for Linux.".into(),
        dsd_by: "DSD decoding by ".into(),
        dsd_detail: "A custom CIC + polyphase FIR decimator built for AURUM.".into(),
        developed_by: "Developed by Orozco Sergio Sebastián".into(),
        built_in_rust: "BUILT IN RUST".into(),
        desc_rust: "The language AURUM is written in".into(),
        desc_slint: "Native interface, no web engine".into(),
        desc_symphonia: "FLAC, MP3, M4A and more, decoded in Rust".into(),
        desc_bylgja: "AURUM's own audio engine, bit-perfect all the way to the DAC".into(),
        made_in: "Made in Mendoza, Argentina. Mate, the Andes, and a good ear.".into(),
        desc_dsd: "DSD decoding written for AURUM, single audio pipeline".into(),
        desc_fjall: "Folder cache, opens at light speed".into(),
        desc_souvlaki: "Media keys and system Now Playing (MPRIS)".into(),
        origin: "AURUM grew from slix-player by cetra3. The idea and its spirit live on here; the audio engine, BYLGJA, and the DSD support are its own.".into(),
        license: "Free software under the AGPL-3.0 license.".into(),
    }
}

fn castellano() -> Texts {
    Texts {
        quit: "Salir".into(),
        app_menu: "Menú de AURUM".into(),
        settings_title: "Configuración".into(),
        background_heading: "FONDO".into(),
        builtin_background: "Libertad incluida".into(),
        custom_background: "Imagen personalizada".into(),
        background_hint: "JPG o WebP; se recomienda un tamaño cercano a 1920 × 1080. Las imágenes más grandes se reducen automáticamente.".into(),
        choose_image: "Elegir imagen…".into(),
        reset: "Restablecer".into(),
        choose_image_title: "Elegir imagen de fondo".into(),
        images_filter: "Imágenes".into(),
        off: "No".into(),
        on: "Sí".into(),
        dim: "Atenuación".into(),
        soft: "Suave".into(),
        balanced: "Equilibrada".into(),
        deep: "Intensa".into(),
        rate_hint: "kHz · se aplica al reiniciar".into(),
        device_gone: "No se guardó: el dispositivo ya no está conectado.".into(),
        dsd_rate_heading: "TASA DE CONVERSIÓN DSD".into(),
        dsd_rate_note: "Solo se usa para convertir DSD; el PCM no la usa. El cambio se aplica al reiniciar.".into(),
        shortcuts_heading: "ATAJOS DE TECLADO".into(),
        shortcuts_left: "Space — Reproducir / Pausar\n← → — Desplazarse 5 s\nShift ← → — Desplazarse 30 s\n0–9 — Saltar al 0–90 %\nHome — Reiniciar el tema\nCtrl ← → — Anterior / Siguiente\n↑ ↓ — Volumen\nM — Silenciar".into(),
        shortcuts_right: "S — Orden aleatorio\nR — Repetir: No → Todo → Uno\nL — Ir al tema en reproducción\nCtrl+F o / — Buscar\nEnter — Reproducir la primera coincidencia\nEsc — Borrar la búsqueda\nCtrl+O — Open Folder\nCtrl+B — Biblioteca\nCtrl+, — Configuración\nCtrl+Q — Salir".into(),
        add_folder: "Agregar carpeta".into(),
        add_folder_title: "Agregar carpeta a la biblioteca".into(),
        library_folders: "Carpetas de la biblioteca".into(),
        remove_named: "Quitar ".into(),
        confirm_before: "¿Quitar ".into(),
        confirm_after: " de la biblioteca? Se borrará del índice; sus archivos no se tocan.".into(),
        cancel: "Cancelar".into(),
        remove: "Quitar".into(),
        rescan: "Reescanear".into(),
        no_folders: "Todavía no hay carpetas.".into(),
        scanning: "Escaneando…".into(),
        no_match: "Ninguna carpeta coincide con la búsqueda".into(),
        empty_library: "Su biblioteca está vacía.".into(),
        no_tracks: "No se encontraron temas en sus carpetas. Compruebe que tengan audio y que el disco esté conectado.".into(),
        search_folders: "Buscar carpeta…".into(),
        clear_library: "Vaciar biblioteca".into(),
        clear_confirm: "¿Vaciar la biblioteca? Se borran solo el índice de AURUM y su lista de carpetas; sus archivos no se tocan.".into(),
        clear: "Vaciar".into(),
        about_title: "Acerca de".into(),
        search_music: "Buscar música...".into(),
        back: "Volver".into(),
        library: "Biblioteca".into(),
        select_folder_title: "Elegir carpeta de música".into(),
        open_folder_about: "Acerca de Open Folder".into(),
        open_folder_info: "Abre una carpeta sin agregarla a las de la biblioteca. AURUM recuerda la última carpeta abierta.".into(),
        repeat_off: "Repetir: No".into(),
        repeat_all: "Repetir: Todo".into(),
        repeat_one: "Repetir: Uno".into(),
        now_playing: "En reproducción".into(),
        paused: "En pausa".into(),
        verdict_measuring: "Midiendo…".into(),
        device_held: "En pausa: el dispositivo sigue tomado.".into(),
        device_heading: "DISPOSITIVO".into(),
        device_hint: "Al cambiarlo se libera el actual. Presione reproducir para seguir.".into(),
        exclusive_mode: "Modo exclusivo".into(),
        exclusive_volume: "Por protección auditiva, AURUM no sube el volumen solo. Para bit-perfect, súbalo al máximo y regule desde el DAC.".into(),
        exclusive_hint: "En modo exclusivo, AURUM toma el dispositivo y las demás aplicaciones no pueden usarlo.".into(),
        confirm: "Confirmar".into(),
        keep_off: "Dejar apagado".into(),
        reconfirm: "El modo exclusivo se apagó al actualizar el perfil de este dispositivo. Confírmelo o déjelo apagado.".into(),
        reconfirm_notice: "El modo exclusivo queda apagado hasta que lo confirme en Configuración.".into(),
        shared_only: "Solo compartido: esta tarjeta no publica sus capacidades.".into(),
        no_node: "Sin nodo de PipeWire: el audio compartido va al dispositivo predeterminado.".into(),
        not_present: "El dispositivo elegido no está conectado: el audio suena compartido por la salida predeterminada. Elija otro o vuelva a conectarlo.".into(),
        none_found: "No se encontraron dispositivos de salida.".into(),
        no_profiles: "Los perfiles no están disponibles: todo suena en compartido.".into(),
        weak_identity: "Sin número de serie legible: las unidades iguales comparten este ajuste.".into(),
        unverified: "No se pudo verificar este dispositivo: por ahora el modo exclusivo queda apagado.".into(),
        serial_unreadable: "No se guardó: no se pudo leer el número de serie de este dispositivo.".into(),
        save_failed: "No se guardó".into(),
        stream_held: "En pausa: el flujo sigue abierto.".into(),
        released_kept: "Dispositivo liberado, posición guardada".into(),
        fix_server_volume: "Bajarlo a 100%".into(),
        engine_stalled: "BYLGJA no responde. Cierre AURUM y vuelva a abrirlo.".into(),
        failed_open: "No se pudo reproducir el tema".into(),
        failed_playing: "La reproducción se detuvo".into(),
        failed_seek: "No se pudo saltar".into(),
        failed_hint: "Pulse reproducir para reintentar, o siguiente para pasar de tema.".into(),
        failed_rate: "no es posible convertir la frecuencia de muestreo".into(),
        failed_internal: "error interno de audio".into(),
        volume_locked: "Regule el volumen en el DAC".into(),
        dac_busy: "DAC ocupado por otra aplicación".into(),
        pick_track: "Elija un tema de la cola".into(),
        open_a_folder: "Abra una carpeta con música".into(),
        queue: "Cola".into(),
        col_artist: "Artista".into(),
        col_title: "Título".into(),
        col_time: "Duración".into(),
        col_date: "Fecha".into(),
        unknown_artist: "Artista desconocido".into(),
        version: "Versión".into(),
        tagline: "Un reproductor hi-fi para Linux, liviano y organizado por carpetas.".into(),
        dsd_by: "Decodificación DSD con ".into(),
        dsd_detail: "Un decimador CIC + FIR polifásico propio, creado para AURUM.".into(),
        developed_by: "Desarrollado por Orozco Sergio Sebastián".into(),
        built_in_rust: "HECHO EN RUST".into(),
        desc_rust: "El lenguaje en el que está escrito AURUM".into(),
        desc_slint: "Interfaz nativa, sin motor web".into(),
        desc_symphonia: "FLAC, MP3, M4A y más, decodificados en Rust".into(),
        desc_bylgja: "Motor de audio propio, bit-perfect hasta el DAC".into(),
        made_in: "Hecho en Mendoza, Argentina. Mate, los Andes y buen oído.".into(),
        desc_dsd: "Decodificación DSD escrita para AURUM, con una sola cadena de audio".into(),
        desc_fjall: "Caché de carpetas; se abren a la velocidad de la luz".into(),
        desc_souvlaki: "Teclas multimedia y controles del sistema (MPRIS)".into(),
        origin: "AURUM nació de slix-player, de cetra3. De aquel espíritu queda la idea; el motor de audio, BYLGJA, y el soporte DSD son propios.".into(),
        license: "Software libre bajo la licencia AGPL-3.0.".into(),
    }
}

/// Artista para mostrar fuera de Slint (MPRIS).
pub fn artist(lang: Lang, name: &str) -> String {
    if name == "Unknown Artist" {
        texts(lang).unknown_artist.to_string()
    } else {
        name.to_string()
    }
}

/// Canales del archivo. Mono y Stereo son términos técnicos.
pub fn channels(lang: Lang, n: u64) -> String {
    match (n, lang) {
        (1, _) => "Mono".to_string(),
        (2, _) => "Stereo".to_string(),
        (_, Lang::EnGb) => format!("{n} ch"),
        (_, Lang::EsRp) => format!("{n} canales"),
    }
}

/// Cantidad de temas de la cola. Singular solo con 1.
pub fn track_count(lang: Lang, n: u64) -> String {
    let noun = match (lang, n) {
        (Lang::EnGb, 1) => "track",
        (Lang::EnGb, _) => "tracks",
        (Lang::EsRp, 1) => "tema",
        (Lang::EsRp, _) => "temas",
    };
    format!("{} {noun}", thousands(lang, n))
}

/// Progreso del análisis de una carpeta.
pub fn analysing(lang: Lang, done: u64, total: u64) -> String {
    let verb = match lang {
        Lang::EnGb => "Analysing...",
        Lang::EsRp => "Analizando...",
    };
    format!(
        "{verb} {}/{}",
        thousands(lang, done),
        thousands(lang, total)
    )
}

/// Avisos de la Biblioteca. Se guarda el motivo y no la frase, para poder
/// repetirlos en el otro idioma.
#[derive(Clone, Debug, PartialEq)]
pub enum Notice {
    AlreadyAdded,
    InsideAnother,
    ContainsAnother,
    Unreadable,
    ScanNotStarted,
    NotSaved,
    NotRemoved,
    NotCleared,
    NotCleaned(String),
    ReadFailed(String),
    NoMusic(String),
    DiskMissing(String),
    Skipped(usize),
}

impl Notice {
    pub fn text(&self, lang: Lang) -> String {
        use Lang::{EnGb, EsRp};
        use Notice::*;
        let fixed = |en: &str, es: &str| match lang {
            EnGb => en.to_string(),
            EsRp => es.to_string(),
        };
        match self {
            AlreadyAdded => fixed(
                "That folder is already in the library.",
                "Esa carpeta ya está en la biblioteca.",
            ),
            InsideAnother => fixed(
                "That folder is inside one already added.",
                "Esa carpeta está dentro de otra ya agregada.",
            ),
            ContainsAnother => fixed(
                "That folder contains one already added.",
                "Esa carpeta contiene a otra ya agregada.",
            ),
            Unreadable => fixed(
                "That folder cannot be read.",
                "No se puede leer esa carpeta.",
            ),
            ScanNotStarted => fixed(
                "The scan could not be started.",
                "No se pudo iniciar el escaneo.",
            ),
            NotSaved => fixed(
                "The folder could not be saved.",
                "No se pudo guardar la carpeta.",
            ),
            NotRemoved => fixed(
                "The folder could not be removed.",
                "No se pudo quitar la carpeta.",
            ),
            NotCleared => fixed(
                "The library could not be emptied.",
                "No se pudo vaciar la biblioteca.",
            ),
            NotCleaned(name) => match lang {
                EnGb => format!("{name} could not be cleaned up."),
                EsRp => format!("No se pudo limpiar {name}."),
            },
            ReadFailed(name) => match lang {
                EnGb => format!("{name} could not be read; it has been kept as it was."),
                EsRp => format!("No se pudo leer {name}, se conserva como estaba."),
            },
            NoMusic(name) => match lang {
                EnGb => format!("No music found in {name}; it has been kept as it was."),
                EsRp => format!("No se encontró música en {name}, se conserva como estaba."),
            },
            DiskMissing(name) => match lang {
                EnGb => format!(
                    "The disk for {name} does not seem to be connected. It has been kept as it was."
                ),
                EsRp => format!(
                    "Parece que el disco de {name} no está conectado. Se conserva como estaba."
                ),
            },
            Skipped(1) => fixed(
                "Skipped 1 folder that could not be read.",
                "Se saltó 1 carpeta que no se pudo leer.",
            ),
            Skipped(n) => {
                let n = thousands(lang, *n as u64);
                match lang {
                    EnGb => format!("Skipped {n} folders that could not be read."),
                    EsRp => format!("Se saltaron {n} carpetas que no se pudieron leer."),
                }
            }
        }
    }
}

/// Etiqueta de un álbum con más de un formato.
pub fn mixed(lang: Lang) -> &'static str {
    match lang {
        Lang::EnGb => "MIXED",
        Lang::EsRp => "MIXTO",
    }
}

/// Estadísticas de la Biblioteca. Singular solo con 1.
pub fn stats(lang: Lang, albums: u64, tracks: u64, bytes: u64) -> String {
    let (album, track) = match lang {
        Lang::EnGb => (["album", "albums"], ["track", "tracks"]),
        Lang::EsRp => (["álbum", "álbumes"], ["tema", "temas"]),
    };
    let count =
        |n: u64, noun: [&str; 2]| format!("{} {}", thousands(lang, n), noun[usize::from(n != 1)]);
    format!(
        "{} · {} · {} GB",
        count(albums, album),
        count(tracks, track),
        gb_text(lang, bytes)
    )
}

/// Entero con separador de miles según el idioma.
fn thousands(lang: Lang, n: u64) -> String {
    let separator = match lang {
        Lang::EnGb => ',',
        Lang::EsRp => '.',
    };
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(separator);
        }
        out.push(c);
    }
    out
}

/// GB decimales con un decimal. Se redondea en enteros antes de separar.
fn gb_text(lang: Lang, bytes: u64) -> String {
    let tenths = bytes.saturating_add(50_000_000) / 100_000_000;
    let decimal = match lang {
        Lang::EnGb => '.',
        Lang::EsRp => ',',
    };
    format!("{}{decimal}{}", thousands(lang, tenths / 10), tenths % 10)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idioma_guardado() {
        assert_eq!(Lang::from_u8(Lang::EsRp.as_u8()), Lang::EsRp);
        assert_eq!(Lang::from_u8(Lang::EnGb.as_u8()), Lang::EnGb);
        assert_eq!(Lang::from_u8(200), Lang::EnGb);
    }

    #[test]
    fn miles_y_gigas() {
        assert_eq!(thousands(Lang::EsRp, 999), "999");
        assert_eq!(thousands(Lang::EsRp, 1_000_000), "1.000.000");
        assert_eq!(thousands(Lang::EnGb, 17251), "17,251");
        assert_eq!(gb_text(Lang::EsRp, 1_543_300_000_000), "1.543,3");
        assert_eq!(gb_text(Lang::EnGb, 1_543_970_000_000), "1,544.0");
        assert_eq!(gb_text(Lang::EsRp, 999_950_000), "1,0");
    }

    #[test]
    fn textos_del_reproductor() {
        assert_eq!(channels(Lang::EsRp, 2), "Stereo");
        assert_eq!(channels(Lang::EsRp, 6), "6 canales");
        assert_eq!(channels(Lang::EnGb, 6), "6 ch");
        assert_eq!(track_count(Lang::EsRp, 1), "1 tema");
        assert_eq!(track_count(Lang::EnGb, 1200), "1,200 tracks");
        assert_eq!(analysing(Lang::EsRp, 3, 1500), "Analizando... 3/1.500");
    }

    #[test]
    fn singular_y_plural() {
        let gb = 31_100_000_000;
        assert_eq!(stats(Lang::EsRp, 1, 1, gb), "1 álbum · 1 tema · 31,1 GB");
        assert_eq!(stats(Lang::EnGb, 1, 1, gb), "1 album · 1 track · 31.1 GB");
        assert_eq!(
            stats(Lang::EsRp, 1388, 0, gb),
            "1.388 álbumes · 0 temas · 31,1 GB"
        );
        assert_eq!(
            stats(Lang::EnGb, 1388, 2, gb),
            "1,388 albums · 2 tracks · 31.1 GB"
        );
    }
}
