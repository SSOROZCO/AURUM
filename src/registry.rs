// src/registry.rs
//! La foto de dispositivos y nodos, y la `Policy` que sale del perfil.
//!
//! Qué se sondea y cuándo: descriptores y un `pw-dump` al crear el `Registry`
//! y en cada `refresh()`. Nada lo refresca por tiempo y el testigo de 1 s no
//! pasa por acá. El perfil no va en la foto: se lee del `ProfileStore`.
//!
//! `refresh()` hay que llamarlo cuando cambian las tarjetas
//! (`cards_changed()`), al abrir el selector y después de un `DeviceGone`. No
//! mientras se tiene `hw:` en exclusiva: el nodo puede no estar publicado.
#![allow(dead_code)]

use std::path::PathBuf;

use crate::devices::{OutputDevice, enumerate};
use crate::hal::{DspState, Policy};
use crate::nodes::{DumpSource, NodeLookup, PwDump, parse_dump, resolve};
use crate::probe::PROC_ASOUND;
use crate::profile::{DeviceKey, DeviceProfile};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub output: OutputDevice,
    pub node: NodeLookup,
}

/// La foto de los dispositivos.
pub struct Registry {
    proc_root: PathBuf,
    source: Box<dyn DumpSource>,
    /// `/proc/asound/cards` de la foto.
    cards: String,
    devices: Vec<Entry>,
}

impl Registry {
    pub fn system() -> Self {
        Self::new(PathBuf::from(PROC_ASOUND), PwDump)
    }

    pub fn new(proc_root: PathBuf, source: impl DumpSource + 'static) -> Self {
        let mut registry = Self {
            proc_root,
            source: Box::new(source),
            cards: String::new(),
            devices: Vec::new(),
        };
        registry.refresh();
        registry
    }

    fn read_cards(&self) -> String {
        std::fs::read_to_string(self.proc_root.join("cards")).unwrap_or_default()
    }

    /// Una lectura barata, sin `pw-dump`.
    pub fn cards_changed(&self) -> bool {
        self.read_cards() != self.cards
    }

    /// Tarjetas y nodos se leen juntos: los índices ALSA cambian al
    /// enchufar y no se cruzan fotos de momentos distintos.
    pub fn refresh(&mut self) {
        self.cards = self.read_cards();
        let nodes = self.source.dump().and_then(|json| parse_dump(&json));
        if let Err(e) = &nodes {
            eprintln!("registry: {e}");
        }
        self.devices = enumerate(&self.proc_root)
            .into_iter()
            .map(|output| Entry {
                node: match &nodes {
                    Ok(nodes) => resolve(nodes, output.card, output.device),
                    Err(e) => NodeLookup::Unavailable(e.clone()),
                },
                output,
            })
            .collect();
    }

    pub fn devices(&self) -> &[Entry] {
        &self.devices
    }

    pub fn find(&self, key: &DeviceKey, device: u32) -> Option<&Entry> {
        self
            .devices
            .iter()
            .find(|e| e.output.key == *key && e.output.device == device)
    }
}

/// Con qué se arma la sesión. `node` va a `ServerSink::new`.
#[derive(Clone, Debug, PartialEq)]
pub struct Route {
    pub policy: Policy,
    pub node: NodeLookup,
}

/// El exclusivo sale del perfil y de ningún otro lado. El DSP no es parte del
/// perfil: lo pone quien llama.
pub fn route(profile: &DeviceProfile, node: &NodeLookup, dsp: DspState) -> Route {
    if node.name().is_none() {
        eprintln!("registry: el servidor va sin NODE=: {node:?}");
    }
    Route {
        policy: Policy {
            dsp,
            exclusive: profile.exclusive,
        },
        node: node.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::tests::proc;
    use crate::nodes::tests::{alpha, dump};
    use std::fs;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Fixed(String, Arc<AtomicUsize>);

    impl DumpSource for Fixed {
        fn dump(&self) -> Result<String, String> {
            self.1.fetch_add(1, Ordering::SeqCst);
            Ok(self.0.clone())
        }
    }

    fn registry(tag: &str, json: String) -> (Registry, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        (Registry::new(proc(tag), Fixed(json, calls.clone())), calls)
    }

    #[test]
    fn broken_json_is_unavailable() {
        assert!(parse_dump("[{\"id\":").is_err());
        assert!(parse_dump("{}").is_err());
        let (r, _) = registry("broken", "[{".into());
        assert_eq!(r.devices().len(), 3);
        assert!(matches!(r.devices()[1].node, NodeLookup::Unavailable(_)));
    }

    #[test]
    fn the_route_follows_the_profile() {
        let mut profile = DeviceProfile::default();
        let off = route(&profile, &NodeLookup::Absent, DspState::default());
        assert!(!off.policy.exclusive);
        assert_eq!((off.node.name(), &off.node), (None, &NodeLookup::Absent));
        profile.exclusive = true;
        let on = route(&profile, &NodeLookup::Found("n".into()), DspState::default());
        assert!(on.policy.exclusive);
        assert_eq!(on.node.name(), Some("n"));
    }

    #[test]
    fn pw_dump_runs_once_per_refresh() {
        let (mut r, calls) = registry("cache", dump(&[alpha()]));
        for _ in 0..5 {
            assert_eq!(r.devices().len(), 3);
            r.find(&DeviceKey::new("Alpha"), 0);
            assert!(!r.cards_changed());
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        fs::write(r.proc_root.join("cards"), "").unwrap();
        assert!(r.cards_changed());
        r.refresh();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(r.devices().is_empty());
    }
}
