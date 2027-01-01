// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (C) 2026 Orozco Sergio Sebastián — https://github.com/SSOROZCO/AURUM
// Parte de AURUM. Hecho en Mendoza, Argentina. Mate, los Andes y buen oído.
// src/profile.rs
//! Perfil de capacidad por dispositivo, persistido. Un DAC no es otro: el
//! veredicto por tasa se aprende y se guarda, con override manual.
//!
//! La identidad de un dispositivo USB no usa el id ALSA, que depende de qué
//! haya enchufado (`Q1`, `Audio`, `Audio_1`): es `USB=<usbid>:<serie>`, o
//! `USB=<usbid>` si no hay una serie que sirva. Sin `usbid` (la PCH) la clave
//! es `CARD=<id exacto>`, sin normalizar. El id ALSA queda para armar
//! `hw:CARD=...` y para mostrar.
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

const BINCODE_CONFIG: bincode::config::Configuration<
    bincode::config::LittleEndian,
    bincode::config::Varint,
> = bincode::config::standard();

/// Clave canónica de un perfil: `USB=<usbid>:<serie>`, `USB=<usbid>` o
/// `CARD=<id>`. La de un dispositivo presente sale de `DeviceIdent::key`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct DeviceKey(String);

/// `vvvv:pppp`.
const USBID_LEN: usize = 9;

impl DeviceKey {
    /// La clave por tarjeta, para lo que no tiene `usbid`.
    pub fn new(card_id: &str) -> Self {
        Self(format!("CARD={}", card_id.trim()))
    }

    pub fn from_card(card: &Card) -> Self {
        Self::new(&card.id)
    }

    fn usb(usbid: &str, serial: Option<&str>) -> Self {
        match serial {
            Some(serial) => Self(format!("USB={usbid}:{serial}")),
            None => Self(format!("USB={usbid}")),
        }
    }

    /// La clave del 7e: `CARD=<id>+<usbid>`. Solo para migrar.
    fn legacy_bound(card_id: &str, usbid: &str) -> Self {
        Self(format!("{}+{usbid}", Self::new(card_id).0))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// `None` si la clave no es por tarjeta.
    pub fn card_id(&self) -> Option<&str> {
        self.0.strip_prefix("CARD=")
    }

    /// El de una clave `USB=`.
    pub fn usbid(&self) -> Option<&str> {
        self.0.strip_prefix("USB=")?.get(..USBID_LEN)
    }

    pub fn is_empty(&self) -> bool {
        self.card_id() == Some("")
    }
}

/// Qué se sabe del número de serie de un dispositivo USB.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Serial {
    /// Sirve para distinguir unidades.
    Usable(String),
    /// El dispositivo no publica ninguno.
    Absent,
    /// El archivo está pero no se pudo leer. Puede pasar: no se muda ni se
    /// crea ningún registro.
    Unreadable(String),
    /// De relleno, igual en muchas unidades: `0000`, `12345678`.
    Generic(String),
    /// Vacío, demasiado largo o con caracteres que no van en una clave. No se
    /// sanitiza: dos series distintas podrían quedar iguales.
    Invalid(String),
}

/// El largo máximo de un string descriptor USB.
const MAX_SERIAL: usize = 126;

impl Serial {
    /// Clasifica lo leído. La lista de genéricas es heurística.
    pub fn parse(raw: &str) -> Self {
        let text = raw.trim();
        if text.is_empty() || text.len() > MAX_SERIAL || !text.bytes().all(|b| b.is_ascii_graphic())
        {
            return Self::Invalid(text.escape_default().take(MAX_SERIAL).collect());
        }
        let upper = text.to_ascii_uppercase();
        // Un solo carácter repetido.
        let repeated = upper.bytes().all(|b| Some(b) == upper.bytes().next());
        // Ceros y a lo sumo un dígito: 00000001.
        let zeros = upper.trim_start_matches('0').len() <= 1 && upper.starts_with('0');
        // Una escalera: 12345678, 0123456789ABCDEF.
        let ladder = upper.len() >= 4
            && ["0123456789ABCDEF", "1234567890"]
                .iter()
                .any(|s| s.starts_with(&upper));
        if repeated || zeros || ladder {
            Self::Generic(text.to_string())
        } else {
            Self::Usable(text.to_string())
        }
    }
}

/// Lo que se sabe de un dispositivo presente. De acá sale su clave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceIdent {
    /// Id ALSA de este sondeo. En un USB no es identidad.
    pub card_id: String,
    /// `vendor:product`. `None` si no es USB o no se pudo leer.
    pub usbid: Option<String>,
    /// Solo vale con `usbid`.
    pub serial: Serial,
}

/// Cuánto identifica la clave.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Strength {
    /// Esta unidad: `usbid` y serie.
    Unit,
    /// Más débil: solo el modelo, y por qué. Dos unidades comparten perfil.
    Model(Serial),
    /// Sin `usbid`: la tarjeta.
    Card,
}

impl DeviceIdent {
    /// USB con archivo de serie que no se pudo leer.
    fn serial_unreadable(&self) -> bool {
        self.usbid.is_some() && matches!(self.serial, Serial::Unreadable(_))
    }

    pub fn key(&self) -> DeviceKey {
        match (&self.usbid, &self.serial) {
            (Some(usbid), Serial::Usable(serial)) => DeviceKey::usb(usbid, Some(serial)),
            (Some(usbid), _) => DeviceKey::usb(usbid, None),
            (None, _) => DeviceKey::new(&self.card_id),
        }
    }

    pub fn strength(&self) -> Strength {
        match (&self.usbid, &self.serial) {
            (None, _) => Strength::Card,
            (Some(_), Serial::Usable(_)) => Strength::Unit,
            (Some(_), serial) => Strength::Model(serial.clone()),
        }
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
    /// `vendor:product` del dispositivo al que pertenece el perfil. Va al
    /// final, por lo mismo. En una clave `USB=` repite el de la clave.
    pub usbid: Option<String>,
    /// El exclusivo venía encendido en un registro viejo y quedó apagado al
    /// mudarse: hay que confirmarlo. Se limpia con `set_exclusive`. Va al final.
    pub confirm_exclusive: bool,
}

/// Lo que hay que saber de la identidad al cargar el perfil.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub strength: Strength,
    /// El registro se acaba de mudar desde esta clave.
    pub migrated_from: Option<DeviceKey>,
    /// El exclusivo se apagó al mudar un registro viejo. Se declara hasta que
    /// el usuario decida.
    pub reconfirm_exclusive: bool,
    /// Registro viejo que no se muda porque la serie no se pudo leer.
    pub unmigrated: Option<DeviceKey>,
    /// El registro tiene este `usbid` y ahora no se puede leer: sin exclusivo
    /// esta vez.
    pub unverified: Option<String>,
}

impl Identity {
    /// Hay algo que declarar.
    pub fn is_notable(&self) -> bool {
        matches!(self.strength, Strength::Model(_))
            || self.migrated_from.is_some()
            || self.reconfirm_exclusive
            || self.unmigrated.is_some()
            || self.unverified.is_some()
    }
}

/// Registro anterior a `confirm_exclusive`.
#[derive(Serialize, Deserialize)]
struct ProfileV3 {
    dsd_native: BTreeMap<u32, RateVerdict>,
    dop: BTreeMap<u32, RateVerdict>,
    notes: String,
    updated_at: i64,
    exclusive: bool,
    usbid: Option<String>,
}

/// Registro anterior al `usbid`.
#[derive(Serialize, Deserialize)]
struct ProfileV2 {
    dsd_native: BTreeMap<u32, RateVerdict>,
    dop: BTreeMap<u32, RateVerdict>,
    notes: String,
    updated_at: i64,
    exclusive: bool,
}

/// Registro anterior al opt-in.
#[derive(Serialize, Deserialize)]
struct ProfileV1 {
    dsd_native: BTreeMap<u32, RateVerdict>,
    dop: BTreeMap<u32, RateVerdict>,
    notes: String,
    updated_at: i64,
}

/// `None`: el registro es más corto que `T`, o sea de una versión anterior.
fn read_as<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<Option<T>> {
    match bincode::serde::decode_from_slice::<T, _>(bytes, BINCODE_CONFIG) {
        Ok((value, _)) => Ok(Some(value)),
        Err(bincode::error::DecodeError::UnexpectedEnd { .. }) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn decode(bytes: &[u8]) -> Result<DeviceProfile> {
    if let Some(profile) = read_as::<DeviceProfile>(bytes)? {
        return Ok(profile);
    }
    if let Some(old) = read_as::<ProfileV3>(bytes)? {
        return Ok(DeviceProfile {
            dsd_native: old.dsd_native,
            dop: old.dop,
            notes: old.notes,
            updated_at: old.updated_at,
            exclusive: old.exclusive,
            usbid: old.usbid,
            confirm_exclusive: false,
        });
    }
    if let Some(old) = read_as::<ProfileV2>(bytes)? {
        return Ok(DeviceProfile {
            dsd_native: old.dsd_native,
            dop: old.dop,
            notes: old.notes,
            updated_at: old.updated_at,
            exclusive: old.exclusive,
            usbid: None,
            confirm_exclusive: false,
        });
    }
    let (old, _) = bincode::serde::decode_from_slice::<ProfileV1, _>(bytes, BINCODE_CONFIG)?;
    Ok(DeviceProfile {
        dsd_native: old.dsd_native,
        dop: old.dop,
        notes: old.notes,
        updated_at: old.updated_at,
        exclusive: false,
        usbid: None,
        confirm_exclusive: false,
    })
}

impl DeviceProfile {
    /// Veredicto de una tasa DSD nativa. `Untested` si nunca se registró.
    pub fn native_verdict(&self, dsd_rate: u32) -> RateVerdict {
        self.dsd_native
            .get(&dsd_rate)
            .copied()
            .unwrap_or(RateVerdict::Untested)
    }

    pub fn allows_native(&self, dsd_rate: u32) -> bool {
        self.native_verdict(dsd_rate).allows_native()
    }

    /// Al revés que en nativo: DoP sin probar puede ser ruido a todo volumen,
    /// así que solo vale la música confirmada.
    pub fn allows_dop(&self, dsd_rate: u32) -> bool {
        self.dop.get(&dsd_rate) == Some(&RateVerdict::Clean)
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

    pub fn get(&self, ident: &DeviceIdent) -> Result<Option<DeviceProfile>> {
        self.migrate(ident)?;
        self.read(&ident.key())
    }

    fn read(&self, key: &DeviceKey) -> Result<Option<DeviceProfile>> {
        let Some(value) = self.profiles.get(key.as_str().as_bytes())? else {
            return Ok(None);
        };
        Ok(Some(decode(&value)?))
    }

    /// El registro viejo que le toca a este dispositivo, del más nuevo al más
    /// viejo: `USB=<usbid>` (si hay serie), `CARD=<id>+<usbid>`, `CARD=<id>`.
    /// No toma uno que sea de otro `usbid`.
    fn old_record(&self, ident: &DeviceIdent) -> Result<Option<(DeviceKey, DeviceProfile)>> {
        let Some(usbid) = ident.usbid.as_deref() else {
            return Ok(None);
        };
        let weak = DeviceKey::usb(usbid, None);
        let olds = [
            (weak != ident.key()).then_some(weak),
            Some(DeviceKey::legacy_bound(&ident.card_id, usbid)),
            Some(DeviceKey::new(&ident.card_id)),
        ];
        for old in olds.into_iter().flatten() {
            let Some(profile) = self.read(&old)? else {
                continue;
            };
            if profile.usbid.as_deref().is_none_or(|owner| owner == usbid) {
                return Ok(Some((old, profile)));
            }
        }
        Ok(None)
    }

    /// Muda el registro viejo a la clave del dispositivo, sin pisar uno que ya
    /// esté. Con la serie ilegible no muda nada. Devuelve de dónde salió.
    fn migrate(&self, ident: &DeviceIdent) -> Result<Option<DeviceKey>> {
        let key = ident.key();
        if ident.serial_unreadable() || self.read(&key)?.is_some() {
            return Ok(None);
        }
        let Some((old, mut profile)) = self.old_record(ident)? else {
            return Ok(None);
        };
        profile.usbid = ident.usbid.clone();
        // Una confirmación de DoP tampoco viaja. El ruido confirmado sí.
        profile.dop.retain(|_, v| *v != RateVerdict::Clean);
        // Ningún registro viejo es de esta unidad con certeza (eran de un id
        // o de un modelo): el opt-in no viaja, se confirma de nuevo.
        if profile.exclusive {
            profile.exclusive = false;
            profile.confirm_exclusive = true;
        }
        // En un solo lote: o se muda entero o queda como estaba.
        let mut batch = self.db.batch().durability(Some(PersistMode::SyncAll));
        batch.insert(&self.profiles, key.as_str().as_bytes(), encode(&profile)?);
        batch.remove(&self.profiles, old.as_str().as_bytes());
        batch.commit()?;
        eprintln!("perfil: {} pasa a {}", old.as_str(), key.as_str());
        Ok(Some(old))
    }

    /// El perfil sobre el que se va a escribir. Con la serie ilegible solo se
    /// actualiza un registro que ya esté: uno nuevo en la clave débil taparía
    /// después a los viejos que todavía no se mudaron.
    fn for_write(&self, ident: &DeviceIdent) -> Result<DeviceProfile> {
        match self.get(ident)? {
            Some(profile) => Ok(profile),
            None if ident.serial_unreadable() => anyhow::bail!(
                "no se guarda: la serie de {} no se pudo leer ({:?})",
                ident.key().as_str(),
                ident.serial
            ),
            None => Ok(DeviceProfile::default()),
        }
    }

    /// Perfil vacío si no existe; nunca falla por ausencia.
    pub fn get_or_default(&self, ident: &DeviceIdent) -> Result<DeviceProfile> {
        Ok(self.get(ident)?.unwrap_or_default())
    }

    /// Escritura directa, sin migrar. En una clave `USB=`, el `usbid` del
    /// registro es siempre el de la clave.
    pub fn put(&self, key: &DeviceKey, profile: &DeviceProfile) -> Result<()> {
        let mut profile = profile.clone();
        if let Some(usbid) = key.usbid() {
            profile.usbid = Some(usbid.to_string());
        }
        self.profiles
            .insert(key.as_str().as_bytes(), encode(&profile)?)?;
        Ok(())
    }

    pub fn set_native_verdict(
        &self,
        ident: &DeviceIdent,
        dsd_rate: u32,
        v: RateVerdict,
    ) -> Result<()> {
        let mut profile = self.for_write(ident)?;
        profile.dsd_native.insert(dsd_rate, v);
        profile.updated_at = now_secs();
        self.put(&ident.key(), &profile)
    }

    // DoP está implementado pero no se ofrece, a propósito: esto solo lo usan
    // las pruebas. Queda para quien quiera terminarlo en un fork.
    pub fn set_dop_verdict(
        &self,
        ident: &DeviceIdent,
        dsd_rate: u32,
        v: RateVerdict,
    ) -> Result<()> {
        let mut profile = self.for_write(ident)?;
        profile.dop.insert(dsd_rate, v);
        profile.updated_at = now_secs();
        self.put(&ident.key(), &profile)
    }

    /// Persiste en el momento: el opt-in no espera al cierre.
    pub fn set_exclusive(&self, ident: &DeviceIdent, on: bool) -> Result<()> {
        // Apagar lo que no existe no es un error: ya está apagado.
        if !on && ident.serial_unreadable() && self.get(ident)?.is_none() {
            return Ok(());
        }
        let mut profile = self.for_write(ident)?;
        profile.exclusive = on;
        // Encender o apagar es decidir: ya no hay nada que confirmar.
        profile.confirm_exclusive = false;
        // Sin `usbid` legible, encenderlo desata el registro del que tuviera.
        if on && ident.usbid.is_none() {
            profile.usbid = None;
        }
        self.save_now(&ident.key(), &mut profile)
    }

    fn save_now(&self, key: &DeviceKey, profile: &mut DeviceProfile) -> Result<()> {
        profile.updated_at = now_secs();
        self.put(key, profile)?;
        self.persist()
    }

    /// El perfil como vale para el dispositivo presente. No crea registros: a
    /// lo sumo muda el viejo.
    pub fn load_for(&self, ident: &DeviceIdent) -> Result<(DeviceProfile, Identity)> {
        let mut identity = Identity {
            strength: ident.strength(),
            migrated_from: self.migrate(ident)?,
            reconfirm_exclusive: false,
            unmigrated: None,
            unverified: None,
        };
        if ident.serial_unreadable() {
            identity.unmigrated = self.old_record(ident)?.map(|(key, _)| key);
        }
        let Some(mut profile) = self.read(&ident.key())? else {
            return Ok((DeviceProfile::default(), identity));
        };
        identity.reconfirm_exclusive = profile.confirm_exclusive;
        if ident.usbid.is_none() && profile.usbid.is_some() {
            // Solo en memoria: no poder leerlo no prueba que sea otro.
            profile.exclusive = false;
            identity.unverified = profile.usbid.clone();
        }
        Ok((profile, identity))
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

fn encode(profile: &DeviceProfile) -> Result<Vec<u8>> {
    Ok(bincode::serde::encode_to_vec(profile, BINCODE_CONFIG)?)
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
        assert_eq!(DeviceKey::new("Q1").card_id(), Some("Q1"));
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
        assert!(s.get(&card(key.card_id().unwrap())).unwrap().is_none());
        let profile = s.get_or_default(&card(key.card_id().unwrap())).unwrap();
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
            s.set_native_verdict(
                &card(key.card_id().unwrap()),
                11_289_600,
                RateVerdict::Degraded,
            )
            .unwrap();
            s.set_dop_verdict(&card(key.card_id().unwrap()), 5_644_800, RateVerdict::Clean)
                .unwrap();
            s.persist().unwrap();
        }
        let s = store(&dir);
        let profile = s.get(&card(key.card_id().unwrap())).unwrap().unwrap();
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
        let other = card("DAC2");
        s.set_native_verdict(
            &card(q1.card_id().unwrap()),
            11_289_600,
            RateVerdict::Degraded,
        )
        .unwrap();
        assert!(
            !s.get_or_default(&card(q1.card_id().unwrap()))
                .unwrap()
                .allows_native(11_289_600)
        );
        assert!(s.get_or_default(&other).unwrap().allows_native(11_289_600));
    }

    #[test]
    fn unsupported_blocks_native() {
        let dir = TempDir::new("profile-unsupported");
        let s = store(&dir);
        let key = DeviceKey::new("Q1");
        s.set_native_verdict(
            &card(key.card_id().unwrap()),
            22_579_200,
            RateVerdict::Unsupported,
        )
        .unwrap();
        assert!(
            !s.get_or_default(&card(key.card_id().unwrap()))
                .unwrap()
                .allows_native(22_579_200)
        );
    }

    #[test]
    fn exclusive_is_off_until_enabled_and_survives_reopen() {
        let dir = TempDir::new("profile-exclusive");
        let q1 = DeviceKey::new("Q1");
        {
            let s = store(&dir);
            assert!(
                !s.get_or_default(&card(q1.card_id().unwrap()))
                    .unwrap()
                    .exclusive
            );
            s.set_exclusive(&card(q1.card_id().unwrap()), true).unwrap();
            s.persist().unwrap();
        }
        let s = store(&dir);
        assert!(
            s.get_or_default(&card(q1.card_id().unwrap()))
                .unwrap()
                .exclusive
        );
        assert!(!s.get_or_default(&card("DAC2")).unwrap().exclusive);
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
        assert!(
            !s.get_or_default(&card(key.card_id().unwrap()))
                .unwrap()
                .exclusive
        );
        for on in [true, false, true] {
            s.set_exclusive(&card(key.card_id().unwrap()), on).unwrap();
            assert_eq!(
                s.get_or_default(&card(key.card_id().unwrap()))
                    .unwrap()
                    .exclusive,
                on
            );
        }
        drop(s);
        let profile = store(&dir)
            .get_or_default(&card(key.card_id().unwrap()))
            .unwrap();
        assert!(profile.exclusive);
        assert_eq!(profile.native_verdict(2_822_400), RateVerdict::Degraded);
    }

    const Q1: &str = "2972:0035";

    fn usb(card_id: &str, usbid: &str, serial: &str) -> DeviceIdent {
        DeviceIdent {
            card_id: card_id.into(),
            usbid: Some(usbid.into()),
            serial: Serial::parse(serial),
        }
    }

    fn card(card_id: &str) -> DeviceIdent {
        DeviceIdent {
            card_id: card_id.into(),
            usbid: None,
            serial: Serial::Absent,
        }
    }

    /// Escribe un registro anterior al `usbid`, tal como quedó en disco.
    fn old_record(s: &ProfileStore, key: &DeviceKey) {
        let old = ProfileV2 {
            dsd_native: BTreeMap::from([(2_822_400, RateVerdict::Degraded)]),
            dop: BTreeMap::new(),
            notes: "viejo".into(),
            updated_at: 7,
            exclusive: true,
        };
        let bytes = bincode::serde::encode_to_vec(&old, BINCODE_CONFIG).unwrap();
        s.profiles.insert(key.as_str().as_bytes(), bytes).unwrap();
    }

    /// Un registro viejo que ya tiene `usbid`.
    fn old_record_with_usbid(s: &ProfileStore, key: &DeviceKey, usbid: &str) {
        let mut profile = DeviceProfile {
            notes: "con dueño".into(),
            updated_at: 9,
            exclusive: true,
            usbid: Some(usbid.into()),
            ..Default::default()
        };
        profile.dop.insert(5_644_800, RateVerdict::Clean);
        s.put(key, &profile).unwrap();
    }

    #[test]
    fn the_key_does_not_depend_on_the_alsa_id() {
        let q1 = usb("Q1", Q1, "FA101293");
        assert_eq!(q1.key().as_str(), "USB=2972:0035:FA101293");
        assert_eq!(usb("Audio_1", Q1, "FA101293").key(), q1.key());
        assert_eq!((q1.key().usbid(), q1.key().card_id()), (Some(Q1), None));
        assert_eq!(q1.strength(), Strength::Unit);
        // Sin `usbid`, la tarjeta, como siempre.
        assert_eq!(card("PCH").key(), DeviceKey::new("PCH"));
        assert_eq!(card("PCH").strength(), Strength::Card);
    }

    #[test]
    fn two_units_of_one_model_have_their_own_profiles() {
        let dir = TempDir::new("profile-units");
        let s = store(&dir);
        let one = usb("Audio", Q1, "FA101293");
        let two = usb("Audio", Q1, "FA101294");
        s.set_native_verdict(&one, 2_822_400, RateVerdict::Degraded)
            .unwrap();
        s.set_exclusive(&one, true).unwrap();
        assert_eq!(s.load_for(&two).unwrap().0, DeviceProfile::default());
        s.set_exclusive(&two, true).unwrap();
        s.set_exclusive(&two, false).unwrap();
        assert!(s.load_for(&one).unwrap().0.exclusive);
        let second = s.load_for(&two).unwrap().0;
        assert!(!second.exclusive);
        assert_eq!(second.native_verdict(2_822_400), RateVerdict::Untested);
    }

    #[test]
    fn without_a_usable_serial_the_identity_is_weaker() {
        let dir = TempDir::new("profile-weak");
        let s = store(&dir);
        let one = usb("Q1", Q1, "12345678");
        assert_eq!(one.key().as_str(), "USB=2972:0035");
        s.set_exclusive(&one, true).unwrap();
        // Otra unidad sin serie que sirva comparte el perfil.
        let (profile, identity) = s.load_for(&usb("Q1_1", Q1, "0000")).unwrap();
        assert!(profile.exclusive);
        assert_eq!(
            identity.strength,
            Strength::Model(Serial::Generic("0000".into()))
        );
        assert!(identity.is_notable());
    }

    #[test]
    fn an_old_record_also_moves_to_the_weak_key() {
        let dir = TempDir::new("profile-adopt-weak");
        let s = store(&dir);
        let base = DeviceKey::new("Q1");
        old_record(&s, &base);
        let ident = usb("Q1", Q1, "0000");
        let (profile, identity) = s.load_for(&ident).unwrap();
        assert_eq!(profile.notes, "viejo");
        assert_eq!(identity.migrated_from, Some(base));
        assert!(matches!(identity.strength, Strength::Model(_)));
        assert!(!profile.exclusive && identity.reconfirm_exclusive);
        assert_eq!(s.list_keys().unwrap(), [ident.key()]);
        // Si después aparece la serie, el aviso pendiente viaja.
        let strong = usb("Q1", Q1, "FA101293");
        let (profile, identity) = s.load_for(&strong).unwrap();
        assert!(!profile.exclusive && identity.reconfirm_exclusive);
    }

    #[test]
    fn an_old_record_adopts_the_present_serial() {
        let dir = TempDir::new("profile-adopt");
        let base = DeviceKey::new("Q1");
        let ident = usb("Q1", Q1, "FA101293");
        {
            let s = store(&dir);
            old_record(&s, &base);
            let (profile, identity) = s.load_for(&ident).unwrap();
            assert!(!profile.exclusive);
            assert_eq!(identity.migrated_from, Some(base));
            assert!(identity.reconfirm_exclusive && identity.is_notable());
            // La mudanza se avisa una vez; la confirmación, hasta decidir.
            let again = s.load_for(&ident).unwrap().1;
            assert_eq!(again.migrated_from, None);
            assert!(again.reconfirm_exclusive);
        }
        let s = store(&dir);
        assert_eq!(s.list_keys().unwrap(), [ident.key()]);
        let profile = s.get_or_default(&ident).unwrap();
        assert_eq!(profile.usbid.as_deref(), Some(Q1));
        assert_eq!((profile.notes.as_str(), profile.updated_at), ("viejo", 7));
        assert_eq!(profile.native_verdict(2_822_400), RateVerdict::Degraded);
    }

    #[test]
    fn an_old_record_with_usbid_moves_whole_to_the_new_key() {
        let dir = TempDir::new("profile-move");
        let base = DeviceKey::new("Q1");
        let ident = usb("Q1", Q1, "FA101293");
        let before;
        {
            let s = store(&dir);
            old_record_with_usbid(&s, &base, Q1);
            // Todo viaja menos el opt-in y el DoP confirmado.
            before = DeviceProfile {
                dop: BTreeMap::new(),
                exclusive: false,
                confirm_exclusive: true,
                ..s.read(&base).unwrap().unwrap()
            };
            assert_eq!(s.load_for(&ident).unwrap().0, before);
        }
        let s = store(&dir);
        assert_eq!(s.list_keys().unwrap(), [ident.key()]);
        assert_eq!(s.read(&ident.key()).unwrap(), Some(before));
    }

    #[test]
    fn a_7e_record_moves_to_the_serial_key() {
        let dir = TempDir::new("profile-7e");
        let s = store(&dir);
        let old = DeviceKey::legacy_bound("Q1", Q1);
        assert_eq!(old.as_str(), "CARD=Q1+2972:0035");
        old_record_with_usbid(&s, &old, Q1);
        let ident = usb("Q1", Q1, "FA101293");
        let (profile, identity) = s.load_for(&ident).unwrap();
        assert_eq!(profile.notes, "con dueño");
        assert_eq!(identity.migrated_from, Some(old));
        assert!(!profile.exclusive && identity.reconfirm_exclusive);
        assert_eq!(s.list_keys().unwrap(), [ident.key()]);
    }

    #[test]
    fn the_7e_record_goes_before_the_older_one() {
        let dir = TempDir::new("profile-two-olds");
        let s = store(&dir);
        let base = DeviceKey::new("Q1");
        old_record(&s, &base);
        old_record_with_usbid(&s, &DeviceKey::legacy_bound("Q1", Q1), Q1);
        let ident = usb("Q1", Q1, "FA101293");
        assert_eq!(s.load_for(&ident).unwrap().0.notes, "con dueño");
        // El otro queda donde estaba, intacto.
        assert_eq!(s.read(&base).unwrap().unwrap().notes, "viejo");
        assert_eq!(s.list_keys().unwrap(), [base, ident.key()]);
    }

    #[test]
    fn an_old_record_of_another_dac_stays_where_it_is() {
        let dir = TempDir::new("profile-other-owner");
        let s = store(&dir);
        let base = DeviceKey::new("Audio");
        old_record_with_usbid(&s, &base, "1111:0001");
        let (profile, identity) = s.load_for(&usb("Audio", "2222:0002", "XY77")).unwrap();
        assert_eq!(profile, DeviceProfile::default());
        assert_eq!(identity.migrated_from, None);
        assert_eq!(s.list_keys().unwrap(), [base.clone()]);
        // Cuando aparece su dueño, se lo lleva.
        let owner = usb("Audio", "1111:0001", "AB12");
        assert_eq!(s.load_for(&owner).unwrap().1.migrated_from, Some(base));
    }

    #[test]
    fn migration_does_not_overwrite_the_new_key() {
        let dir = TempDir::new("profile-no-overwrite");
        let s = store(&dir);
        let base = DeviceKey::new("Q1");
        let ident = usb("Q1", Q1, "FA101293");
        s.set_native_verdict(&ident, 2_822_400, RateVerdict::Clean)
            .unwrap();
        old_record(&s, &base);
        let (profile, identity) = s.load_for(&ident).unwrap();
        assert_eq!(identity.migrated_from, None);
        assert!(!profile.exclusive);
        assert_eq!(profile.native_verdict(2_822_400), RateVerdict::Clean);
        assert_eq!(s.read(&base).unwrap().unwrap().notes, "viejo");
    }

    #[test]
    fn writing_before_loading_migrates_first() {
        let dir = TempDir::new("profile-write-first");
        let s = store(&dir);
        old_record(&s, &DeviceKey::new("Q1"));
        let ident = usb("Q1", Q1, "FA101293");
        s.set_dop_verdict(&ident, 5_644_800, RateVerdict::Clean)
            .unwrap();
        let profile = s.get_or_default(&ident).unwrap();
        assert_eq!(profile.notes, "viejo");
        assert!(!profile.exclusive && profile.confirm_exclusive);
        assert_eq!(profile.native_verdict(2_822_400), RateVerdict::Degraded);
        assert_eq!(s.list_keys().unwrap(), [ident.key()]);
    }

    fn unreadable(card_id: &str) -> DeviceIdent {
        DeviceIdent {
            serial: Serial::Unreadable("permiso denegado".into()),
            ..usb(card_id, Q1, "")
        }
    }

    #[test]
    fn an_unreadable_serial_does_not_move_the_old_record() {
        let dir = TempDir::new("profile-unreadable");
        let s = store(&dir);
        let base = DeviceKey::new("Q1");
        old_record(&s, &base);
        let (profile, identity) = s.load_for(&unreadable("Q1")).unwrap();
        assert_eq!(profile, DeviceProfile::default());
        assert_eq!(identity.migrated_from, None);
        assert_eq!(identity.unmigrated, Some(base.clone()));
        assert!(matches!(
            identity.strength,
            Strength::Model(Serial::Unreadable(_))
        ));
        assert_eq!(s.list_keys().unwrap(), [base]);
    }

    #[test]
    fn an_unreadable_serial_never_creates_a_record() {
        let dir = TempDir::new("profile-unreadable-write");
        let s = store(&dir);
        let base = DeviceKey::new("Q1");
        old_record(&s, &base);
        let blind = unreadable("Q1");
        assert!(s.set_exclusive(&blind, true).is_err());
        s.set_exclusive(&blind, false).unwrap();
        assert!(
            s.set_native_verdict(&blind, 2_822_400, RateVerdict::Clean)
                .is_err()
        );
        assert!(
            s.set_dop_verdict(&blind, 5_644_800, RateVerdict::Clean)
                .is_err()
        );
        assert_eq!(s.list_keys().unwrap(), [base]);
        // Cuando la serie vuelve a leerse, lo viejo sigue entero.
        let ident = usb("Q1", Q1, "FA101293");
        let profile = s.load_for(&ident).unwrap().0;
        assert_eq!(profile.notes, "viejo");
        assert!(!profile.exclusive && profile.confirm_exclusive);
        assert_eq!(profile.native_verdict(2_822_400), RateVerdict::Degraded);
    }

    #[test]
    fn an_unreadable_serial_updates_an_existing_weak_record() {
        let dir = TempDir::new("profile-unreadable-weak");
        let s = store(&dir);
        let weak = usb("Q1", Q1, "0000");
        s.set_exclusive(&weak, true).unwrap();
        let blind = unreadable("Q1");
        assert!(s.load_for(&blind).unwrap().0.exclusive);
        s.set_exclusive(&blind, false).unwrap();
        assert!(!s.load_for(&weak).unwrap().0.exclusive);
        assert_eq!(s.list_keys().unwrap(), [weak.key()]);
    }

    #[test]
    fn a_weak_record_moves_to_the_serial_key() {
        let dir = TempDir::new("profile-weak-strong");
        let s = store(&dir);
        let weak = usb("Q1", Q1, "0000");
        s.set_native_verdict(&weak, 2_822_400, RateVerdict::Degraded)
            .unwrap();
        s.set_exclusive(&weak, true).unwrap();
        // Un resto más viejo no le gana al débil.
        let leftover = DeviceKey::new("Q1");
        old_record(&s, &leftover);
        let before = s.read(&weak.key()).unwrap().unwrap();
        let ident = usb("Q1", Q1, "FA101293");
        let (profile, identity) = s.load_for(&ident).unwrap();
        // Todo viaja menos el opt-in.
        let expected = DeviceProfile {
            exclusive: false,
            confirm_exclusive: true,
            ..before
        };
        assert_eq!(profile, expected);
        assert_eq!(profile.native_verdict(2_822_400), RateVerdict::Degraded);
        assert!(identity.reconfirm_exclusive && identity.is_notable());
        assert_eq!(identity.migrated_from, Some(weak.key()));
        assert_eq!(s.list_keys().unwrap(), [leftover, ident.key()]);
    }

    #[test]
    fn the_confirmation_stays_pending_until_the_user_decides() {
        let dir = TempDir::new("profile-confirm");
        let ident = usb("Q1", Q1, "FA101293");
        {
            let s = store(&dir);
            s.set_exclusive(&usb("Q1", Q1, "0000"), true).unwrap();
            // La migración la dispara una escritura, no una carga.
            s.set_dop_verdict(&ident, 5_644_800, RateVerdict::Clean)
                .unwrap();
            s.persist().unwrap();
        }
        let s = store(&dir);
        for _ in 0..2 {
            let (profile, identity) = s.load_for(&ident).unwrap();
            assert!(!profile.exclusive && identity.reconfirm_exclusive);
        }
        s.set_exclusive(&ident, true).unwrap();
        let (profile, identity) = s.load_for(&ident).unwrap();
        assert!(profile.exclusive && !identity.reconfirm_exclusive);
    }

    #[test]
    fn records_without_the_confirmation_field_still_decode() {
        let old = ProfileV3 {
            dsd_native: BTreeMap::new(),
            dop: BTreeMap::new(),
            notes: "7g".into(),
            updated_at: 11,
            exclusive: true,
            usbid: Some(Q1.into()),
        };
        let bytes = bincode::serde::encode_to_vec(&old, BINCODE_CONFIG).unwrap();
        let profile = decode(&bytes).unwrap();
        assert!(profile.exclusive && !profile.confirm_exclusive);
        assert_eq!(
            (profile.notes.as_str(), profile.usbid.as_deref()),
            ("7g", Some(Q1))
        );
    }

    #[test]
    fn a_weak_record_stays_when_the_serial_key_exists() {
        let dir = TempDir::new("profile-weak-stays");
        let s = store(&dir);
        let ident = usb("Q1", Q1, "FA101293");
        s.set_exclusive(&ident, false).unwrap();
        let weak = usb("Q1", Q1, "0000");
        s.set_exclusive(&weak, true).unwrap();
        let (profile, identity) = s.load_for(&ident).unwrap();
        assert!(!profile.exclusive);
        assert_eq!(identity.migrated_from, None);
        assert!(s.read(&weak.key()).unwrap().unwrap().exclusive);
    }

    #[test]
    fn without_a_present_usbid() {
        let dir = TempDir::new("profile-no-usbid");
        let s = store(&dir);
        // Como la PCH: nunca hubo y no cambia nada.
        let pch = card("PCH");
        s.set_exclusive(&pch, true).unwrap();
        let (profile, identity) = s.load_for(&pch).unwrap();
        assert!(profile.exclusive);
        assert!(!identity.is_notable());
        // Un registro que tiene dueño y ahora no se lee: no se concede, y lo
        // guardado queda.
        old_record_with_usbid(&s, &DeviceKey::new("Q1"), Q1);
        let (profile, identity) = s.load_for(&card("Q1")).unwrap();
        assert!(!profile.exclusive);
        assert_eq!(identity.unverified.as_deref(), Some(Q1));
        assert!(s.get_or_default(&card("Q1")).unwrap().exclusive);
    }

    #[test]
    fn forget_removes() {
        let dir = TempDir::new("profile-forget");
        let s = store(&dir);
        let key = DeviceKey::new("Q1");
        s.set_native_verdict(&card(key.card_id().unwrap()), 2_822_400, RateVerdict::Clean)
            .unwrap();
        s.forget(&key).unwrap();
        assert!(s.get(&card(key.card_id().unwrap())).unwrap().is_none());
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

    #[test]
    fn moving_a_profile_drops_confirmed_dop_and_keeps_degraded() {
        let dir = TempDir::new("profile-dop-move");
        let s = store(&dir);
        let base = DeviceKey::new("Q1");
        let old = DeviceProfile {
            dop: BTreeMap::from([
                (2_822_400, RateVerdict::Clean),
                (5_644_800, RateVerdict::Degraded),
            ]),
            usbid: Some(Q1.into()),
            ..DeviceProfile::default()
        };
        s.put(&base, &old).unwrap();
        let (moved, identity) = s.load_for(&usb("Q1", Q1, "FA101293")).unwrap();
        assert_eq!(identity.migrated_from, Some(base));
        assert_eq!(
            moved.dop,
            BTreeMap::from([(5_644_800, RateVerdict::Degraded)])
        );
        assert!(!moved.allows_dop(2_822_400));
    }
}
