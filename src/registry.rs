// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (C) 2026 Orozco Sergio Sebastián — https://github.com/SSOROZCO/AURUM
// Parte de AURUM. Hecho en Mendoza, Argentina. Mate, los Andes y buen oído.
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

use anyhow::Result;

use crate::devices::{OutputDevice, SYS_SOUND, enumerate};
use crate::hal::{DspState, Policy};
use crate::nodes::{DumpSource, NodeLookup, PwDump, parse_dump, resolve};
use crate::probe::PROC_ASOUND;
use crate::profile::{DeviceKey, Identity, ProfileStore};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub output: OutputDevice,
    pub node: NodeLookup,
}

/// La foto de los dispositivos.
pub struct Registry {
    proc_root: PathBuf,
    sys_root: PathBuf,
    source: Box<dyn DumpSource>,
    /// `/proc/asound/cards` de la foto.
    cards: String,
    devices: Vec<Entry>,
}

impl Registry {
    pub fn system() -> Self {
        Self::new(PathBuf::from(PROC_ASOUND), PathBuf::from(SYS_SOUND), PwDump)
    }

    pub fn new(proc_root: PathBuf, sys_root: PathBuf, source: impl DumpSource + 'static) -> Self {
        let mut registry = Self {
            proc_root,
            sys_root,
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
        self.devices = enumerate(&self.proc_root, &self.sys_root)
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

    /// Dos unidades sin serie que sirva comparten clave: devuelve la primera.
    pub fn find(&self, key: &DeviceKey, device: u32) -> Option<&Entry> {
        self.devices
            .iter()
            .find(|e| e.output.key() == *key && e.output.device == device)
    }
}

/// Con qué se arma la sesión. `node` va a `ServerSink::new`.
#[derive(Clone, Debug, PartialEq)]
pub struct Route {
    pub policy: Policy,
    pub node: NodeLookup,
    /// Lo que hay que decirle al usuario sobre el opt-in.
    pub identity: Identity,
}

/// El exclusivo sale del perfil guardado, ya comparado con el dispositivo
/// presente. El DSP no es parte del perfil: lo pone quien llama.
pub fn route(store: &ProfileStore, entry: &Entry, dsp: DspState) -> Result<Route> {
    let output = &entry.output;
    let (profile, identity) = store.load_for(&output.ident)?;
    if identity.is_notable() {
        eprintln!(
            "registry: {} ({}): {identity:?}",
            output.key().as_str(),
            output.ident.card_id
        );
    }
    if entry.node.name().is_none() {
        eprintln!("registry: el servidor va sin NODE=: {:?}", entry.node);
    }
    Ok(Route {
        policy: Policy {
            dsp,
            exclusive: profile.exclusive,
        },
        node: entry.node.clone(),
        identity,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::tests::{proc, sys};
    use crate::nodes::tests::{alpha, dump};
    use crate::profile::Strength;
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
        (
            Registry::new(proc(tag), sys(tag), Fixed(json, calls.clone())),
            calls,
        )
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
        let (r, _) = registry("route", dump(&[alpha()]));
        let path = std::env::temp_dir().join(format!("aurum-route-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        let store = ProfileStore::open(path.join("profiles.db")).unwrap();
        let key = r.devices()[1].output.key();
        assert_eq!(key.as_str(), "USB=2972:0035:FA101293");
        let mut entry = r.find(&key, 0).unwrap().clone();

        let off = route(&store, &entry, DspState::default()).unwrap();
        assert!(!off.policy.exclusive);
        assert_eq!(off.node, entry.node);
        store.set_exclusive(&entry.output.ident, true).unwrap();
        assert!(
            route(&store, &entry, DspState::default())
                .unwrap()
                .policy
                .exclusive
        );

        // Otra unidad con el mismo id ALSA: su propio perfil, sin opt-in.
        entry.output.ident.serial = crate::profile::Serial::Usable("OTRA1".into());
        let other = route(&store, &entry, DspState::default()).unwrap();
        assert!(!other.policy.exclusive);
        assert_eq!(other.identity.strength, Strength::Unit);
        drop(store);
        let _ = fs::remove_dir_all(&path);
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
