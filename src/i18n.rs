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
        settings_title: "Settings".into(),
        background_heading: "BACKGROUND".into(),
        builtin_background: "Built-in mountain".into(),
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
        output_heading: "OUTPUT".into(),
        rate_hint: "kHz · applies on restart".into(),
        shortcuts_heading: "SHORTCUTS".into(),
        shortcuts_left: "Space — Play / Pause\n← → — Seek 5 s\nShift ← → — Seek 30 s\n0–9 — Jump to 0–90%\nHome — Restart track\nCtrl ← → — Previous / Next\n↑ ↓ — Volume\nM — Mute".into(),
        shortcuts_right: "S — Shuffle\nR — Repeat Off → All → One\nL — Go to playing track\nCtrl+F or / — Search\nEnter — Play first match\nEsc — Clear search\nCtrl+O — Open Folder\nCtrl+B — Library\nCtrl+Q — Quit".into(),
    }
}

fn castellano() -> Texts {
    Texts {
        settings_title: "Configuración".into(),
        background_heading: "FONDO".into(),
        builtin_background: "Montaña incluida".into(),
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
        output_heading: "SALIDA".into(),
        rate_hint: "kHz · se aplica al reiniciar".into(),
        shortcuts_heading: "ATAJOS DE TECLADO".into(),
        shortcuts_left: "Space — Reproducir / Pausar\n← → — Desplazarse 5 s\nShift ← → — Desplazarse 30 s\n0–9 — Saltar al 0–90 %\nHome — Reiniciar el tema\nCtrl ← → — Anterior / Siguiente\n↑ ↓ — Volumen\nM — Silenciar".into(),
        shortcuts_right: "S — Orden aleatorio\nR — Repetir: No → Todo → Uno\nL — Ir al tema en reproducción\nCtrl+F o / — Buscar\nEnter — Reproducir la primera coincidencia\nEsc — Borrar la búsqueda\nCtrl+O — Open Folder\nCtrl+B — Biblioteca\nCtrl+Q — Salir".into(),
    }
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
}
