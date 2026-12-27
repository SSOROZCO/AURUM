// src/profile.rs
//! Perfil de capacidad por dispositivo, persistido. Un DAC no es otro: el
//! veredicto por tasa se aprende y se guarda, con override manual.
//!
//! La clave guarda el id exacto de `/proc/asound/cards`, sin normalizar: si
//! ALSA lo conoce como `Q1`, la clave es `CARD=Q1`. Los ids con espacios
//! necesitan comillas al construir el nombre de PCM, no acá.
//!
//! Base de datos propia en `aurum/profiles.db` para no tocar `db.rs` ni el
//! formato de sus keyspaces. fjall bloquea el directorio, por eso no se
//! reusa `aurum.db`.
#![allow(dead_code)]

use crate::probe::Card;
use anyhow::Result;
use fjall::{Database, KeyspaceCreateOptions, PersistMode};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

const BINCODE_CONFIG: bincode::config::Configuration<bincode::config::LittleEndian, bincode::config::Varint> =
    bincode::config::standard();

/// Clave canónica de dispositivo: `CARD=<id exacto>`. Estable frente a
/// reordenamientos de índice, que cambian al enchufar y desenchufar.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct DeviceKey(String);

impl DeviceKey {
    pub fn new(card_id: &str) -> Self {
        Self(format!("CARD={}", card_id.trim()))
    }

    pub fn from_card(card: &Card) -> Self {
        Self::new(&card.id)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn card_id(&self) -> &str {
        self.0.strip_prefix("CARD=").unwrap_or(&self.0)
    }

    pub fn is_empty(&self) -> bool {
        self.card_id().is_empty()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RateVerdict {
    /// Todavía no se midió.
    Untested,
    /// Midió bien y sostuvo.
    Clean,
    /// Abre y mide, pero suena mal o no sostiene.
    Degraded,
    /// El dispositivo no expone la tasa.
    Unsupported,
}

impl RateVerdict {
    pub fn allows_native(self) -> bool {
        matches!(self, Self::Untested | Self::Clean)
    }

    pub fn as_u8(self) -> u8 {
        match self {
            Self::Untested => 0,
            Self::Clean => 1,
            Self::Degraded => 2,
            Self::Unsupported => 3,
        }
    }

    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Clean,
            2 => Self::Degraded,
            3 => Self::Unsupported,
            _ => Self::Untested,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceProfile {
    pub dsd_native: BTreeMap<u32, RateVerdict>,
    pub dop: BTreeMap<u32, RateVerdict>,
    pub notes: String,
    pub updated_at: i64,
    /// Opt-in del exclusivo. Va al final: bincode depende del orden.
    pub exclusive: bool,
}

/// Registro anterior al opt-in.
#[derive(Serialize, Deserialize)]
struct ProfileV1 {
    dsd_native: BTreeMap<u32, RateVerdict>,
    dop: BTreeMap<u32, RateVerdict>,
    notes: String,
    updated_at: i64,
}

fn decode(bytes: &[u8]) -> Result<DeviceProfile> {
    match bincode::serde::decode_from_slice::<DeviceProfile, _>(bytes, BINCODE_CONFIG) {
        Ok((profile, _)) => Ok(profile),
        // Le falta el último campo: registro viejo, exclusivo apagado.
        Err(bincode::error::DecodeError::UnexpectedEnd { .. }) => {
            let (old, _) = bincode::serde::decode_from_slice::<ProfileV1, _>(bytes, BINCODE_CONFIG)?;
            Ok(DeviceProfile {
                dsd_native: old.dsd_native,
                dop: old.dop,
                notes: old.notes,
                updated_at: old.updated_at,
                exclusive: false,
            })
        }
        Err(e) => Err(e.into()),
    }
}

impl DeviceProfile {
    /// Veredicto de una tasa DSD nativa. `Untested` si nunca se registró.
    pub fn native_verdict(&self, dsd_rate: u32) -> RateVerdict {
        self.dsd_native.get(&dsd_rate).copied().unwrap_or(RateVerdict::Untested)
    }

    pub fn allows_native(&self, dsd_rate: u32) -> bool {
        self.native_verdict(dsd_rate).allows_native()
    }

    pub fn allows_dop(&self, dsd_rate: u32) -> bool {
        self.dop.get(&dsd_rate).copied().unwrap_or(RateVerdict::Untested).allows_native()
    }
}

pub struct ProfileStore {
    db: Database,
    profiles: fjall::Keyspace,
}

impl ProfileStore {
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let db = Database::builder(path).open()?;
        let profiles = db.keyspace("profiles", KeyspaceCreateOptions::default)?;
        Ok(Self { db, profiles })
    }

    pub fn get(&self, key: &DeviceKey) -> Result<Option<DeviceProfile>> {
        let Some(value) = self.profiles.get(key.as_str().as_bytes())? else {
            return Ok(None);
        };
        Ok(Some(decode(&value)?))
    }

    /// Perfil vacío si no existe; nunca falla por ausencia.
    pub fn get_or_default(&self, key: &DeviceKey) -> Result<DeviceProfile> {
        Ok(self.get(key)?.unwrap_or_default())
    }

    pub fn put(&self, key: &DeviceKey, profile: &DeviceProfile) -> Result<()> {
        let bytes = bincode::serde::encode_to_vec(profile, BINCODE_CONFIG)?;
        self.profiles.insert(key.as_str().as_bytes(), bytes)?;
        Ok(())
    }

    pub fn set_native_verdict(&self, key: &DeviceKey, dsd_rate: u32, v: RateVerdict) -> Result<()> {
        let mut profile = self.get_or_default(key)?;
        profile.dsd_native.insert(dsd_rate, v);
        profile.updated_at = now_secs();
        self.put(key, &profile)
    }

    pub fn set_dop_verdict(&self, key: &DeviceKey, dsd_rate: u32, v: RateVerdict) -> Result<()> {
        let mut profile = self.get_or_default(key)?;
        profile.dop.insert(dsd_rate, v);
        profile.updated_at = now_secs();
        self.put(key, &profile)
    }

    /// Persiste en el momento: el opt-in no espera al cierre.
    pub fn set_exclusive(&self, key: &DeviceKey, on: bool) -> Result<()> {
        let mut profile = self.get_or_default(key)?;
        profile.exclusive = on;
        profile.updated_at = now_secs();
        self.put(key, &profile)?;
        self.persist()
    }

    pub fn forget(&self, key: &DeviceKey) -> Result<()> {
        self.profiles.remove(key.as_str().as_bytes())?;
        Ok(())
    }

    pub fn list_keys(&self) -> Result<Vec<DeviceKey>> {
        let mut out = Vec::new();
        for guard in self.profiles.iter() {
            let (k, _v) = guard.into_inner()?;
            out.push(DeviceKey(String::from_utf8_lossy(&k).to_string()));
        }
        Ok(out)
    }

    pub fn persist(&self) -> Result<()> {
        self.db.persist(PersistMode::SyncAll)?;
        Ok(())
    }
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let mut path = std::env::temp_dir();
            path.push(format!(
                "aurum-{tag}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn store(dir: &TempDir) -> ProfileStore {
        ProfileStore::open(dir.0.join("profiles.db")).unwrap()
    }

    #[test]
    fn key_keeps_exact_id() {
        assert_eq!(DeviceKey::new("Q1").as_str(), "CARD=Q1");
        assert_eq!(DeviceKey::new("usbdac2").as_str(), "CARD=usbdac2");
        assert_eq!(DeviceKey::new("USB DAC 2").as_str(), "CARD=USB DAC 2");
        assert_eq!(DeviceKey::new("a-b_c").as_str(), "CARD=a-b_c");
        assert_eq!(DeviceKey::new(" Q1 ").as_str(), "CARD=Q1");
        assert_eq!(DeviceKey::new("Q1").card_id(), "Q1");
        assert!(!DeviceKey::new("Q1").is_empty());
        assert!(DeviceKey::new("").is_empty());
    }

    #[test]
    fn key_from_card_uses_probed_id() {
        let card = crate::probe::Card {
            index: 1,
            id: "Q1".to_string(),
            name: "FiiO Q1".to_string(),
            description: String::new(),
            devices: Vec::new(),
        };
        assert_eq!(DeviceKey::from_card(&card).as_str(), "CARD=Q1");
    }

    #[test]
    fn unknown_device_is_none_and_default_is_empty() {
        let dir = TempDir::new("profile-miss");
        let s = store(&dir);
        let key = DeviceKey::new("Q1");
        assert!(s.get(&key).unwrap().is_none());
        let profile = s.get_or_default(&key).unwrap();
        assert!(profile.dsd_native.is_empty());
        assert_eq!(profile.native_verdict(11_289_600), RateVerdict::Untested);
        assert!(profile.allows_native(11_289_600));
    }

    #[test]
    fn roundtrip_survives_reopen() {
        let dir = TempDir::new("profile-roundtrip");
        let key = DeviceKey::new("Q1");
        {
            let s = store(&dir);
            s.set_native_verdict(&key, 11_289_600, RateVerdict::Degraded).unwrap();
            s.set_dop_verdict(&key, 5_644_800, RateVerdict::Clean).unwrap();
            s.persist().unwrap();
        }
        let s = store(&dir);
        let profile = s.get(&key).unwrap().unwrap();
        assert_eq!(profile.native_verdict(11_289_600), RateVerdict::Degraded);
        assert!(!profile.allows_native(11_289_600));
        assert!(profile.allows_dop(5_644_800));
        assert!(profile.updated_at > 0);
        assert_eq!(s.list_keys().unwrap(), vec![key.clone()]);
    }

    #[test]
    fn verdicts_are_per_device() {
        let dir = TempDir::new("profile-per-device");
        let s = store(&dir);
        let q1 = DeviceKey::new("Q1");
        let other = DeviceKey::new("DAC2");
        s.set_native_verdict(&q1, 11_289_600, RateVerdict::Degraded).unwrap();
        assert!(!s.get_or_default(&q1).unwrap().allows_native(11_289_600));
        assert!(s.get_or_default(&other).unwrap().allows_native(11_289_600));
    }

    #[test]
    fn unsupported_blocks_native() {
        let dir = TempDir::new("profile-unsupported");
        let s = store(&dir);
        let key = DeviceKey::new("Q1");
        s.set_native_verdict(&key, 22_579_200, RateVerdict::Unsupported).unwrap();
        assert!(!s.get_or_default(&key).unwrap().allows_native(22_579_200));
    }

    #[test]
    fn exclusive_is_off_until_enabled_and_survives_reopen() {
        let dir = TempDir::new("profile-exclusive");
        let q1 = DeviceKey::new("Q1");
        {
            let s = store(&dir);
            assert!(!s.get_or_default(&q1).unwrap().exclusive);
            s.set_exclusive(&q1, true).unwrap();
            s.persist().unwrap();
        }
        let s = store(&dir);
        assert!(s.get_or_default(&q1).unwrap().exclusive);
        assert!(!s.get_or_default(&DeviceKey::new("DAC2")).unwrap().exclusive);
    }

    #[test]
    fn old_records_decode_with_exclusive_off() {
        let old = ProfileV1 {
            dsd_native: BTreeMap::from([(2_822_400, RateVerdict::Degraded)]),
            dop: BTreeMap::new(),
            notes: "viejo".into(),
            updated_at: 7,
        };
        let bytes = bincode::serde::encode_to_vec(&old, BINCODE_CONFIG).unwrap();
        let profile = decode(&bytes).unwrap();
        assert!(!profile.exclusive);
        assert_eq!(profile.native_verdict(2_822_400), RateVerdict::Degraded);
        assert_eq!((profile.notes.as_str(), profile.updated_at), ("viejo", 7));
    }

    #[test]
    fn set_exclusive_upgrades_an_old_record_and_reads_back() {
        let dir = TempDir::new("profile-upgrade");
        let s = store(&dir);
        let key = DeviceKey::new("Q1");
        let old = ProfileV1 {
            dsd_native: BTreeMap::from([(2_822_400, RateVerdict::Degraded)]),
            dop: BTreeMap::new(),
            notes: "viejo".into(),
            updated_at: 7,
        };
        let bytes = bincode::serde::encode_to_vec(&old, BINCODE_CONFIG).unwrap();
        s.profiles.insert(key.as_str().as_bytes(), bytes).unwrap();
        assert!(!s.get_or_default(&key).unwrap().exclusive);
        for on in [true, false, true] {
            s.set_exclusive(&key, on).unwrap();
            assert_eq!(s.get_or_default(&key).unwrap().exclusive, on);
        }
        drop(s);
        let profile = store(&dir).get_or_default(&key).unwrap();
        assert!(profile.exclusive);
        assert_eq!(profile.native_verdict(2_822_400), RateVerdict::Degraded);
    }

    #[test]
    fn forget_removes() {
        let dir = TempDir::new("profile-forget");
        let s = store(&dir);
        let key = DeviceKey::new("Q1");
        s.set_native_verdict(&key, 2_822_400, RateVerdict::Clean).unwrap();
        s.forget(&key).unwrap();
        assert!(s.get(&key).unwrap().is_none());
        assert!(s.list_keys().unwrap().is_empty());
    }

    #[test]
    fn verdict_u8_roundtrip() {
        for v in [
            RateVerdict::Untested,
            RateVerdict::Clean,
            RateVerdict::Degraded,
            RateVerdict::Unsupported,
        ] {
            assert_eq!(RateVerdict::from_u8(v.as_u8()), v);
        }
        assert_eq!(RateVerdict::from_u8(99), RateVerdict::Untested);
        assert!(RateVerdict::Clean.allows_native());
        assert!(!RateVerdict::Degraded.allows_native());
    }
}
