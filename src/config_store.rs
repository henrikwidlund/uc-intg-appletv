// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Configured Apple TV devices and the cache files of the devices.
//!
//! The devices are in `config.json`, kept by a [`DeviceStore`] of the library. The caches are
//! written by one task, in the order they were queued, so the actors do not
//! wait for the disk. The library writes each file to a temporary file first and then
//! renames it, so a crash never leaves a broken file. On Unix, only the owner can read the files.

use crate::apple_music::token::MusicUserToken;
use crate::device::DeviceCache;
use crate::logging::{is_one_line, one_line};
use crate::panics::abort_on_panic;
use jiff::Timestamp;
use log::{error, info, warn};
use ratv::{Credentials, ExposeSecret, SecretString};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::fmt;
use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot};
use ucr_integration::config::{ConfigError, ConfigStore, DeviceStore};

const CONFIG_FILE: &str = "config.json";
/// Length of the device key used in entity ids.
pub const KEY_LEN: usize = 12;
/// Longest name or identifier of a stored device, in characters.
const TEXT_CHARS: usize = 255;

/// One configured Apple TV.
///
/// A device that is read, from `config.json` or a restored backup, passes
/// [`DeviceConfig::check`]. See the [`Deserialize`] implementation for the fields that must be
/// valid.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeviceConfig {
    /// Identifier at pairing time. It never changes.
    #[serde(rename = "id")]
    pub pairing_id: String,
    /// Key for the entity ids, see [`device_key`]. The id of the device in the library.
    pub key: String,
    /// Device name.
    pub name: String,
    /// Latest AirPlay, MRP and Companion identifiers. They can change after tvOS updates.
    pub known_ids: Vec<String>,
    /// Last known IP address.
    pub address: Option<IpAddr>,
    /// The address was entered by the user. Multicast discovery is only used as a fallback.
    pub manual_address: bool,
    /// Pairing credentials.
    #[serde(serialize_with = "ser_credentials")]
    pub credentials: Credentials,
    /// Change the volume of all AirPlay outputs together.
    pub global_volume: bool,
    /// Play/pause presses the Play/Pause key while nothing plays, so it goes to the app on the
    /// screen.
    pub play_pause_key: bool,
    /// AirPlay password, for an Apple TV with `Require Password` on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub airplay_password: Option<AirplayPassword>,
    /// The Music User Token of the sign-in to Apple Music, for the library of the user.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub apple_music_user_token: Option<MusicUserToken>,
    /// Stored fields that this version does not know.
    #[serde(flatten)]
    pub unknown: UnknownFields,
}

impl DeviceConfig {
    /// Returns `true` if one of the identifiers belongs to this device.
    pub fn matches_any<'a>(&self, mut ids: impl Iterator<Item = &'a str>) -> bool {
        ids.any(|id| id == self.pairing_id || self.known_ids.iter().any(|k| k == id))
    }

    /// Checks a device before it is used: the key belongs to the pairing id, the name and each
    /// identifier are on one line with at most 255 characters, and an AirPlay password has 1 to
    /// 255 characters. The error text does not contain the values.
    pub fn check(&self) -> Result<(), &'static str> {
        if self.key != device_key(&self.pairing_id) {
            return Err("the key does not belong to the identifier");
        }
        let valid = |text: &str| is_one_line(text, TEXT_CHARS);
        if !(valid(&self.name)
            && valid(&self.pairing_id)
            && self.known_ids.iter().all(|id| valid(id)))
        {
            return Err("a name or an identifier is not one line of at most 255 characters");
        }
        if self
            .airplay_password
            .as_ref()
            .is_some_and(|p| !p.is_valid())
        {
            return Err("the AirPlay password is empty or longer than 255 characters");
        }
        Ok(())
    }
}

/// `text` as a name that passes [`DeviceConfig::check`]: without the characters that break a
/// log line, and cut to 255 characters. A text that needs no change is returned without a copy.
pub fn clean_text(text: &str) -> Cow<'_, str> {
    one_line(text, TEXT_CHARS)
}

/// Returns `true` for an identifier from the network that a device can store: it is not empty
/// and passes [`DeviceConfig::check`].
pub fn usable_id(id: &str) -> bool {
    !id.is_empty() && is_one_line(id, TEXT_CHARS)
}

/// The AirPlay password of a device, as the user entered it. `Debug` prints `***`.
#[derive(Clone)]
pub struct AirplayPassword(SecretString);

impl AirplayPassword {
    /// Returns `true` if `text` has 1 to 255 characters. Every character is allowed.
    pub fn fits(text: &str) -> bool {
        // A text has at most as many characters as bytes.
        !text.is_empty() && (text.len() <= TEXT_CHARS || text.chars().count() <= TEXT_CHARS)
    }

    /// Returns `true` if the password passes [`AirplayPassword::fits`].
    pub fn is_valid(&self) -> bool {
        Self::fits(self.0.expose_secret())
    }

    /// The password for ratv.
    pub const fn secret(&self) -> &SecretString {
        &self.0
    }
}

impl From<String> for AirplayPassword {
    fn from(text: String) -> Self {
        Self(SecretString::from(text))
    }
}

impl PartialEq for AirplayPassword {
    fn eq(&self, other: &Self) -> bool {
        self.0.expose_secret() == other.0.expose_secret()
    }
}

impl Eq for AirplayPassword {}

impl fmt::Debug for AirplayPassword {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("***")
    }
}

impl Serialize for AirplayPassword {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.0.expose_secret())
    }
}

impl ucr_integration::config::DeviceConfig for DeviceConfig {
    /// The key: the entity ids use it.
    fn id(&self) -> &str {
        &self.key
    }

    fn name(&self) -> &str {
        &self.name
    }

    /// The key, the pairing id or a known identifier.
    fn matches(&self, id: &str) -> bool {
        self.key == id || self.matches_any(std::iter::once(id))
    }
}

/// The fields of a stored device that this version does not know. They are written back, so
/// that a backup of a newer version keeps them. `Debug` prints only the names.
#[derive(Clone, Default, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct UnknownFields(Map<String, Value>);

impl fmt::Debug for UnknownFields {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.0.keys()).finish()
    }
}

/// The fields of a stored device while it is read. Notes the fields that cannot be used.
struct Fields {
    object: Map<String, Value>,
    /// The names of the fields that were replaced or dropped.
    replaced: Vec<&'static str>,
}

impl Fields {
    /// Takes the text field `name` out. `None` if it is absent or not a text.
    fn text(&mut self, name: &str) -> Option<String> {
        self.object.remove(name).and_then(text)
    }

    /// Takes the field `name` out and reads it with `read`. `None` if it is absent, `null` or
    /// cannot be read. A field that cannot be read is noted.
    fn get<T>(&mut self, name: &'static str, read: impl FnOnce(Value) -> Option<T>) -> Option<T> {
        match self.object.remove(name) {
            None | Some(Value::Null) => None,
            Some(value) => {
                let read = read(value);
                if read.is_none() {
                    self.note(name);
                }
                read
            }
        }
    }

    /// Notes that the field `name` was replaced or dropped.
    fn note(&mut self, name: &'static str) {
        self.replaced.push(name);
    }
}

/// The text in `value`, if it is one.
fn text(value: Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text),
        _ => None,
    }
}

/// Reads a device leniently. The error texts do not contain the values. The warning names
/// the device and the fields, not their values.
///
/// - `id`, `key` and `credentials` must be valid, or the device is refused. The key must belong to
///   the identifier, and the identifier must be one line of at most 255 characters.
/// - A name that is missing, not a text or fails [`DeviceConfig::check`] is replaced by the
///   identifier. A known identifier that is not a text or fails it is dropped.
/// - Another field that cannot be used takes its default. A manual address needs an address. An
///   AirPlay password that is not a text of 1 to 255 characters is dropped. A Music User Token that
///   is not a text or fails the check of [`MusicUserToken::parse`] is dropped.
/// - Each replaced or dropped field is logged by name. A `null` field other than the name takes its
///   default without a log.
/// - `siri_mode`, a field of earlier versions, is dropped without a log.
/// - Fields that are not known are kept.
impl<'de> Deserialize<'de> for DeviceConfig {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let (cfg, replaced) = Self::read(Value::deserialize(deserializer)?)?;
        if !replaced.is_empty() {
            warn!(
                "[{}] stored values that cannot be used were replaced or dropped: {}",
                cfg.name,
                replaced.join(", ")
            );
        }
        Ok(cfg)
    }
}

impl DeviceConfig {
    /// Reads a device from `value`, with the rules of the [`Deserialize`] implementation. Also
    /// returns the names of the fields that were replaced or dropped.
    fn read<E: serde::de::Error>(value: Value) -> Result<(Self, Vec<&'static str>), E> {
        let Value::Object(object) = value else {
            return Err(E::custom("a device that is not an object"));
        };
        let mut fields = Fields {
            object,
            replaced: Vec::new(),
        };
        let mut required = |name: &'static str| {
            fields
                .text(name)
                .ok_or_else(|| E::custom(format_args!("a device without the text `{name}`")))
        };
        let pairing_id = required("id")?;
        let key = required("key")?;
        let credentials = required("credentials")?
            .parse::<Credentials>()
            .map_err(E::custom)?;
        if !is_one_line(&pairing_id, TEXT_CHARS) {
            return Err(E::custom(
                "an identifier is not one line of at most 255 characters",
            ));
        }
        if key != device_key(&pairing_id) {
            return Err(E::custom("the key does not belong to the identifier"));
        }
        let valid = |text: &String| is_one_line(text, TEXT_CHARS);
        let name = fields.text("name").filter(valid).unwrap_or_else(|| {
            fields.note("name");
            pairing_id.clone()
        });
        let mut dropped = false;
        let known_ids = fields
            .get("known_ids", |v| match v {
                Value::Array(ids) => {
                    let count = ids.len();
                    let ids: Vec<_> = ids
                        .into_iter()
                        .filter_map(|id| text(id).filter(valid))
                        .collect();
                    dropped = ids.len() != count;
                    Some(ids)
                }
                _ => None,
            })
            .unwrap_or_default();
        if dropped {
            fields.note("known_ids");
        }
        let address = fields.get("address", |v| text(v)?.parse().ok());
        let mut manual_address = fields
            .get("manual_address", |v| v.as_bool())
            .unwrap_or(false);
        if manual_address && address.is_none() {
            fields.note("manual_address");
            manual_address = false;
        }
        let global_volume = fields.get("global_volume", |v| v.as_bool()).unwrap_or(true);
        // A value of an earlier version. It is not used and not kept.
        fields.object.remove("siri_mode");
        let play_pause_key = fields
            .get("play_pause_key", |v| v.as_bool())
            .unwrap_or(true);
        let airplay_password = fields.get("airplay_password", |v| {
            text(v)
                .filter(|text| AirplayPassword::fits(text))
                .map(AirplayPassword::from)
        });
        let apple_music_user_token = fields.get("apple_music_user_token", |v| {
            text(v).and_then(|text| MusicUserToken::parse(&text).ok())
        });
        let cfg = Self {
            pairing_id,
            key,
            name,
            known_ids,
            address,
            manual_address,
            credentials,
            global_volume,
            play_pause_key,
            airplay_password,
            apple_music_user_token,
            unknown: UnknownFields(fields.object),
        };
        debug_assert_eq!(Ok(()), cfg.check());
        Ok((cfg, fields.replaced))
    }
}

fn ser_credentials<S: Serializer>(credentials: &Credentials, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(credentials.to_secret_string().expose_secret())
}

/// Derive the entity id key from the device identifier.
///
/// - An AirPlay `deviceid` (`AA:BB:CC:DD:EE:FF`) gives its 12 hex digits.
/// - Other identifiers (MRP `UniqueIdentifier`, Companion `rpMRtID`) give the first 12 hex digits
///   of a 64-bit FNV-1a hash. FNV-1a is used because the output must never change. The std
///   `DefaultHasher` can change between Rust versions.
pub fn device_key(id: &str) -> String {
    let hex: String = id.chars().filter(|c| *c != ':').collect();
    if hex.len() == KEY_LEN && id.len() == 17 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return hex.to_ascii_uppercase();
    }
    let hash = fnv1a(id.as_bytes());
    let mut key = format!("{hash:016X}");
    key.truncate(KEY_LEN);
    key
}

/// 64-bit FNV-1a hash. The output never changes between Rust versions.
fn fnv1a(data: &[u8]) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;

    data.iter()
        .fold(OFFSET, |h, b| (h ^ u64::from(*b)).wrapping_mul(PRIME))
}

/// Open the configured devices in `config.json` of `dir`. A missing file gives an empty list.
///
/// A file that cannot be read, or that has a device that the [`Deserialize`] implementation
/// of [`DeviceConfig`] refuses, is moved to a new file from [`bad_path`], so the next save does
/// not overwrite it. Then the list starts empty. Only the newest [`BAD_KEEP`] moved files are
/// kept.
///
/// # Errors
///
/// The error of the second open.
pub async fn open_devices(dir: &Path) -> Result<DeviceStore<DeviceConfig>, ConfigError> {
    let path = dir.join(CONFIG_FILE);
    // The text names the position of an error, not the values: they hold credentials.
    let msg = match DeviceStore::with(ConfigStore::at(&path)).await {
        Ok(store) => return Ok(store),
        Err(e) => e.to_string(),
    };
    let (dir, from) = (dir.to_path_buf(), path.clone());
    // The file calls block, so they run off the driver thread.
    if let Err(e) = tokio::task::spawn_blocking(move || move_bad_file(&dir, &from, &msg)).await {
        error!("Cannot move the unreadable {CONFIG_FILE}: {e}");
    }
    DeviceStore::with(ConfigStore::at(path)).await
}

/// Moves `path`, a `config.json` that cannot be read, to a new file from [`bad_path`] in `dir`,
/// then deletes old moved files. `msg` is the read error.
fn move_bad_file(dir: &Path, path: &Path, msg: &str) {
    let bad = bad_path(dir, Timestamp::now());
    match fs::rename(path, &bad) {
        Ok(()) => {
            error!("{msg}. The file was moved to {}", bad.display());
            remove_old_bad_files(dir, &bad);
        }
        Err(re) => error!("{msg}. Could not move the file to {}: {re}", bad.display()),
    }
}

/// Number of moved `config.json` files to keep. [`open_devices`] deletes the oldest.
const BAD_KEEP: usize = 3;

/// A free path in `dir` for a moved `config.json`: `config.json.bad-` and the UTC time `at`, for
/// example `config.json.bad-20261219T101500Z`. When this name is taken, `-1`, `-2` and so on are
/// added.
fn bad_path(dir: &Path, at: Timestamp) -> PathBuf {
    let time = at.strftime("%Y%m%dT%H%M%SZ");
    let mut path = dir.join(format!("{CONFIG_FILE}.bad-{time}"));
    let mut n = 0_u32;
    while fs::symlink_metadata(&path).is_ok() {
        n += 1;
        path = dir.join(format!("{CONFIG_FILE}.bad-{time}-{n}"));
    }
    path
}

/// Whether `name` is the name of a moved `config.json`.
fn is_bad_file(name: &str) -> bool {
    name.strip_prefix(CONFIG_FILE)
        .is_some_and(|rest| rest.starts_with(".bad-"))
}

/// Deletes the oldest moved `config.json` files in `dir`, so that [`BAD_KEEP`] are left. `kept`,
/// the file of this move, is never deleted, also when a wrong clock gave it an old time.
///
/// The names sort by time. Earlier versions put the Unix time in seconds in the name. These names
/// start with `1` until 2033, so they sort before the UTC times, which start with `2`.
fn remove_old_bad_files(dir: &Path, kept: &Path) {
    let kept = kept.file_name();
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => {
            warn!(
                "Cannot list {} to delete old moved files: {e}",
                dir.display()
            );
            return;
        }
    };
    let mut bad: Vec<_> = entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = entry.file_name().into_string().ok()?;
            if !is_bad_file(&name) || kept == Some(name.as_ref()) {
                return None;
            }
            let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
            Some((name, is_dir))
        })
        .collect();
    let Some(old) = (bad.len() + 1).checked_sub(BAD_KEEP).filter(|&n| n > 0) else {
        return;
    };
    bad.sort_unstable();
    for (name, is_dir) in &bad[..old] {
        let path = dir.join(name);
        // A read error of a directory named `config.json` moves the directory.
        let removed = if *is_dir {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        match removed {
            Ok(()) => info!("Deleted the old moved file {}", path.display()),
            Err(e) => warn!("Cannot delete the old moved file {}: {e}", path.display()),
        }
    }
}

/// A write for the task of a [`FileStore`].
#[derive(Debug)]
enum Job {
    Cache {
        key: Arc<str>,
        cache: DeviceCache,
    },
    RemoveCache(Arc<str>),
    /// Answer when all earlier jobs are done.
    Flush(oneshot::Sender<()>),
}

/// Writes the cache files of the devices. One task does the writes in
/// the order they were queued, so the caller does not wait for the disk. Write errors are
/// logged. A panic of the task ends the driver, see [`abort_on_panic`].
///
/// The task ends when the last clone is dropped, after the queued jobs. Wait for them with
/// [`Self::flush`] before the driver ends.
#[derive(Debug, Clone)]
pub struct FileStore {
    dir: Arc<Path>,
    jobs: mpsc::UnboundedSender<Job>,
}

impl FileStore {
    /// A store for the files in `dir`. Starts its task: call it in a Tokio runtime.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        let dir: Arc<Path> = dir.into().into();
        let (jobs, rx) = mpsc::unbounded_channel();
        tokio::spawn(abort_on_panic(
            "cache file writer",
            write_files(dir.clone(), rx),
        ));
        Self { dir, jobs }
    }

    /// Load the cache of a device. A missing or broken file gives `None`. It waits for the
    /// queued jobs first.
    pub async fn load_cache(&self, key: &str) -> Option<DeviceCache> {
        self.flush().await;
        cache_store(&self.dir, key)
            .load()
            .await
            .unwrap_or_else(|e| {
                error!("{e}");
                None
            })
    }

    /// Queue the save of the cache of a device.
    pub fn save_cache(&self, key: Arc<str>, cache: DeviceCache) {
        self.send(Job::Cache { key, cache });
    }

    /// Queue the delete of the cache of a device.
    pub fn remove_cache(&self, key: Arc<str>) {
        self.send(Job::RemoveCache(key));
    }

    /// Wait for the queued jobs.
    pub async fn flush(&self) {
        let (done, wait) = oneshot::channel();
        self.send(Job::Flush(done));
        let _ = wait.await;
    }

    /// Queue a job. The task runs until the last store is dropped, so the send does not fail
    /// while the runtime runs.
    fn send(&self, job: Job) {
        let _ = self.jobs.send(job);
    }
}

/// The store of the cache file of the device with `key`.
fn cache_store(dir: &Path, key: &str) -> ConfigStore<DeviceCache> {
    ConfigStore::at(dir.join(format!("cache_{key}.json")))
}

/// Whether `name` is the name of a cache file, see [`cache_store`].
fn is_cache_file(name: &str) -> bool {
    name.strip_prefix("cache_")
        .and_then(|rest| rest.strip_suffix(".json"))
        .is_some_and(|key| !key.is_empty())
}

/// Moves the cache files in `from` to `to`, the directory of the caches. Earlier versions kept
/// them with `config.json`. A file that `to` has already stays in `from`. Errors are logged; the
/// device then fills its cache again.
pub fn move_caches(from: &Path, to: &Path) {
    if from == to {
        return;
    }
    let Ok(entries) = fs::read_dir(from) else {
        return;
    };
    // The same directory under two names.
    if let (Ok(a), Ok(b)) = (fs::canonicalize(from), fs::canonicalize(to))
        && a == b
    {
        return;
    }
    let mut dir_made = false;
    for entry in entries.filter_map(Result::ok) {
        let name = entry.file_name();
        if !name.to_str().is_some_and(is_cache_file) {
            continue;
        }
        let target = to.join(&name);
        if fs::symlink_metadata(&target).is_ok() {
            continue;
        }
        if !dir_made {
            if let Err(e) = fs::create_dir_all(to) {
                warn!("Cannot make the cache folder {}: {e}", to.display());
                return;
            }
            dir_made = true;
        }
        let source = entry.path();
        match fs::rename(&source, &target) {
            Ok(()) => info!("Moved {} to {}", source.display(), target.display()),
            Err(e) => warn!(
                "Cannot move {} to {}: {e}",
                source.display(),
                target.display()
            ),
        }
    }
}

/// Runs the jobs of a [`FileStore`] in order, until the last store is dropped.
async fn write_files(dir: Arc<Path>, mut jobs: mpsc::UnboundedReceiver<Job>) {
    while let Some(job) = jobs.recv().await {
        let result = match job {
            Job::Cache { key, cache } => cache_store(&dir, &key).store(&cache).await,
            Job::RemoveCache(key) => cache_store(&dir, &key).remove().await,
            Job::Flush(done) => {
                let _ = done.send(());
                Ok(())
            }
        };
        if let Err(e) = result {
            error!("{e}");
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::test_support::{keep_logs, take_logs};
    use ucr_integration::config::DeviceConfig as _;

    const CREDS: &str = "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1:\
        b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2:\
        4141:4242";

    pub(crate) fn device() -> DeviceConfig {
        DeviceConfig {
            pairing_id: "AA:BB:CC:DD:EE:FF".into(),
            key: device_key("AA:BB:CC:DD:EE:FF"),
            name: "Living Room".into(),
            known_ids: vec!["AA:BB:CC:DD:EE:00".into(), "UUID-1".into()],
            address: Some("192.0.2.6".parse().expect("ip")),
            manual_address: false,
            credentials: CREDS.parse().expect("credentials"),
            global_volume: true,
            play_pause_key: true,
            airplay_password: None,
            apple_music_user_token: None,
            unknown: UnknownFields::default(),
        }
    }

    /// `text` as an AirPlay password.
    #[expect(
        clippy::unnecessary_wraps,
        reason = "the value of the config field, which is an Option"
    )]
    pub(crate) fn password(text: &str) -> Option<AirplayPassword> {
        Some(AirplayPassword::from(text.to_owned()))
    }

    /// `cfg` with the field `later`, which this version does not know.
    pub(crate) fn with_unknown(cfg: DeviceConfig) -> DeviceConfig {
        let mut v = serde_json::to_value(cfg).expect("json");
        v["later"] = serde_json::json!({ "level": 2 });
        serde_json::from_value(v).expect("device")
    }

    /// A new empty directory for the test `name`.
    pub(crate) fn test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "uc-intg-appletv-test-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("dir");
        dir
    }

    #[test]
    fn key_from_airplay_id() {
        assert_eq!("AABBCCDDEEFF", device_key("aa:bb:cc:dd:ee:ff"));
    }

    #[test]
    fn key_from_uuid_is_stable_and_short() {
        let id = "2F4C3D10-7A2B-4D8E-9F01-23456789ABCD";
        let key = device_key(id);
        assert_eq!(KEY_LEN, key.len());
        assert_eq!(key, device_key(id));
        assert!(key.chars().all(|c| c.is_ascii_hexdigit()));
        // Known FNV-1a value, so the key never changes between builds.
        assert_eq!("CBF29CE48422", device_key(""));
    }

    /// The library knows a device by its key, its pairing id and its known ids.
    #[test]
    fn matches_any_known_id() {
        let d = device();
        assert!(d.matches_any(["X", "AA:BB:CC:DD:EE:FF"].into_iter()));
        assert!(d.matches_any(std::iter::once("UUID-1")));
        assert!(!d.matches_any(["UUID-2", "AA:BB:CC:DD:EE:11"].into_iter()));
        assert!(!d.matches_any(std::iter::once(d.key.as_str())));
        assert_eq!(d.key, d.id());
        for id in [d.key.as_str(), "AA:BB:CC:DD:EE:FF", "UUID-1"] {
            assert!(d.matches(id), "{id}");
        }
        assert!(!d.matches("UUID-2"));
    }

    /// The caches are written and deleted in the order they were queued.
    #[tokio::test]
    async fn cache_round_trip() {
        let dir = test_dir("cache");
        let store = FileStore::new(&dir);
        let key: Arc<str> = "KEY".into();
        assert!(store.load_cache(&key).await.is_none());
        let cache: DeviceCache =
            serde_json::from_str(r#"{"apps":[{"bundle_id":"a","name":"A"}]}"#).expect("cache");
        store.save_cache(key.clone(), cache);
        store.remove_cache(key.clone());
        store.flush().await;
        assert!(!dir.join("cache_KEY.json").exists());
        let cache: DeviceCache =
            serde_json::from_str(r#"{"airplay_devices":[["u","Den"]]}"#).expect("cache");
        store.save_cache(key.clone(), cache);
        let loaded = store.load_cache(&key).await.expect("loaded");
        let loaded = serde_json::to_value(&loaded).expect("json");
        assert_eq!(serde_json::json!([["u", "Den"]]), loaded["airplay_devices"]);
        // A broken file gives no cache.
        fs::write(dir.join("cache_KEY.json"), b"[").expect("write");
        assert!(store.load_cache(&key).await.is_none());
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    /// The file format is the one of earlier versions: a list of devices with `id`.
    #[tokio::test]
    async fn config_round_trip() {
        let dir = test_dir("config");
        let store = open_devices(&dir).await.expect("open");
        assert!(store.is_empty());
        let d = DeviceConfig {
            play_pause_key: false,
            ..device()
        };
        store.add_or_update(d.clone()).await.expect("add");
        let text = fs::read_to_string(dir.join(CONFIG_FILE)).expect("read");
        let file: Value = serde_json::from_str(&text).expect("json");
        assert_eq!("AA:BB:CC:DD:EE:FF", file[0]["id"]);
        assert!(file[0].get("pairing_id").is_none());
        assert_eq!(CREDS, file[0]["credentials"]);
        let again = open_devices(&dir).await.expect("open");
        assert_eq!(vec![d], again.all());
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    /// A stored `siri_mode` is dropped: it is no replaced field and no unknown field.
    #[test]
    fn a_stored_siri_mode_is_dropped() {
        for value in [Value::from("mrp"), Value::from(1), Value::Null] {
            let mut v = serde_json::to_value(device()).expect("json");
            v["siri_mode"] = value.clone();
            let (read, replaced) = DeviceConfig::read::<serde_json::Error>(v).expect("device");
            assert_eq!(device(), read, "{value}");
            assert_eq!(Vec::<&str>::new(), replaced, "{value}");
            let written = serde_json::to_value(&read).expect("json");
            assert!(written.get("siri_mode").is_none(), "{value}");
        }
    }

    /// A `config.json` with `siri_mode` loads, the file is not moved, and the next write has no
    /// `siri_mode`.
    #[tokio::test]
    async fn config_with_siri_mode_is_written_without_it() {
        let dir = test_dir("siri-mode");
        let mut v = serde_json::to_value(device()).expect("json");
        v["siri_mode"] = "mrp".into();
        fs::write(dir.join(CONFIG_FILE), serde_json::json!([v]).to_string()).expect("write");
        let store = open_devices(&dir).await.expect("open");
        assert_eq!(vec![device()], store.all());
        assert_eq!(Vec::<PathBuf>::new(), bad_files(&dir));
        let d = DeviceConfig {
            play_pause_key: false,
            ..device()
        };
        store.add_or_update(d).await.expect("update");
        let text = fs::read_to_string(dir.join(CONFIG_FILE)).expect("read");
        let file: Value = serde_json::from_str(&text).expect("json");
        assert_eq!(false, file[0]["play_pause_key"]);
        assert!(file[0].get("siri_mode").is_none(), "{text}");
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    /// A volume option that is not a boolean is on, and the replaced fields name it.
    #[test]
    fn a_volume_option_as_text_is_on_and_named() {
        let mut v = serde_json::to_value(device()).expect("json");
        v["global_volume"] = "no".into();
        let (read, replaced) = DeviceConfig::read::<serde_json::Error>(v).expect("device");
        assert!(read.global_volume);
        assert_eq!(["global_volume"], replaced.as_slice());
    }

    /// The defaults of a device without the optional fields.
    #[test]
    fn missing_fields_have_defaults() {
        let d = device();
        let v = serde_json::json!({
            "id": d.pairing_id,
            "key": d.key,
            "name": d.name,
            "credentials": CREDS,
        });
        let read: DeviceConfig = serde_json::from_value(v).expect("device");
        let expected = DeviceConfig {
            known_ids: Vec::new(),
            address: None,
            global_volume: true,
            ..d
        };
        assert_eq!(expected, read);
    }

    /// A device with a key of another identifier, or without a valid `id`, `key` or
    /// `credentials`, is refused. The error does not contain the values.
    #[test]
    fn devices_are_checked() {
        let read = |v: Value| serde_json::from_value::<DeviceConfig>(v);
        let good = serde_json::to_value(device()).expect("json");
        for (field, value) in [
            ("key", Value::from("000000000000")),
            ("key", Value::Null),
            ("id", Value::from(5)),
            ("id", Value::from("a\nb")),
            ("credentials", Value::from("secret-marker")),
            ("credentials", Value::Bool(true)),
        ] {
            let mut v = good.clone();
            v[field] = value;
            let e = read(v).expect_err(field);
            assert!(!e.to_string().contains("secret-marker"), "{e}");
            assert!(!e.to_string().contains("a\nb"), "{e}");
        }
    }

    /// A device that is not an object is refused. The error does not contain the value.
    #[test]
    fn a_device_that_is_not_an_object_is_refused() {
        for value in [
            Value::from("secret-marker"),
            Value::from(5),
            Value::Null,
            Value::Bool(true),
            serde_json::json!(["secret-marker"]),
        ] {
            let e = serde_json::from_value::<DeviceConfig>(value).expect_err("no object");
            assert_eq!("a device that is not an object", e.to_string());
        }
        // In a file, the text also names the position.
        let e = serde_json::from_str::<Vec<DeviceConfig>>(r#"["secret-marker", 5]"#)
            .expect_err("no object");
        assert!(e.to_string().contains("not an object"), "{e}");
        assert!(!e.to_string().contains("secret-marker"), "{e}");
    }

    /// Other fields that cannot be used take their default. The rest of the device is read.
    #[test]
    fn bad_fields_take_defaults() {
        let read = |v: Value| serde_json::from_value::<DeviceConfig>(v).expect("device");
        let good = serde_json::to_value(device()).expect("json");
        let with = |field: &str, value: Value| {
            let mut v = good.clone();
            v[field] = value;
            read(v)
        };
        let d = device();
        assert_eq!(d.pairing_id, with("name", "a\nb".into()).name);
        assert_eq!(d.pairing_id, with("name", 1.into()).name);
        assert_eq!(d.pairing_id, with("name", Value::Null).name);
        let mut v = good.clone();
        v.as_object_mut().expect("object").remove("name");
        assert_eq!(d.pairing_id, read(v).name);
        assert_eq!(
            d.pairing_id,
            with("name", "x".repeat(TEXT_CHARS + 1).into()).name
        );
        // Only the bad identifiers are dropped.
        let ids = with(
            "known_ids",
            serde_json::json!(["UUID-1", 2, "a\nb", "UUID-3"]),
        );
        assert_eq!(["UUID-1", "UUID-3"], ids.known_ids.as_slice());
        assert_eq!(
            Vec::<String>::new(),
            with("known_ids", "UUID-1".into()).known_ids
        );
        // The other fields stay.
        let no_address = DeviceConfig {
            address: None,
            ..device()
        };
        assert_eq!(no_address, with("address", "not an address".into()));
        let no_ids = DeviceConfig {
            known_ids: Vec::new(),
            ..device()
        };
        assert_eq!(no_ids, with("known_ids", 1.into()));
        let named_by_id = DeviceConfig {
            name: d.pairing_id,
            ..device()
        };
        assert_eq!(named_by_id, with("name", true.into()));
        assert!(!with("manual_address", "yes".into()).manual_address);
        assert!(with("global_volume", "no".into()).global_volume);
        assert!(with("play_pause_key", "no".into()).play_pause_key);
        let mut v = good.clone();
        v["global_volume"] = false.into();
        v["play_pause_key"] = false.into();
        v["address"] = Value::Null;
        let read_back = read(v);
        assert!(!read_back.global_volume);
        assert!(!read_back.play_pause_key);
        assert_eq!(None, read_back.address);
        // A manual address needs an address.
        assert!(with("manual_address", true.into()).manual_address);
        let mut v = good;
        v["manual_address"] = true.into();
        v["address"] = 5.into();
        assert!(!read(v).manual_address);
    }

    /// Fields that are not known are written back. `Debug` shows only their names.
    #[test]
    fn unknown_fields_are_kept() {
        let mut v = serde_json::to_value(device()).expect("json");
        v["later"] = serde_json::json!({ "secret": "secret-marker" });
        v["flag"] = true.into();
        let d: DeviceConfig = serde_json::from_value(v.clone()).expect("device");
        assert_eq!(v, serde_json::to_value(&d).expect("json"));
        let debug = format!("{d:?}");
        assert!(debug.contains("later") && debug.contains("flag"), "{debug}");
        assert!(!debug.contains("secret-marker"), "{debug}");
    }

    /// A device without an AirPlay password has no such field in the file.
    #[test]
    fn a_device_without_a_password_writes_no_field() {
        let v = serde_json::to_value(device()).expect("json");
        assert!(v.get("airplay_password").is_none(), "{v}");
    }

    /// Every character of the password is written and read back.
    #[test]
    fn a_password_is_stored_unchanged() {
        for text in ["Blåbär & grädde 100%", "ends with a space ", "a\tb\nc\"\\"] {
            let d = DeviceConfig {
                airplay_password: password(text),
                ..device()
            };
            let v = serde_json::to_value(&d).expect("json");
            assert_eq!(text, v["airplay_password"]);
            let (read, replaced) = DeviceConfig::read::<serde_json::Error>(v).expect("device");
            assert_eq!(d, read);
            assert_eq!(Vec::<&str>::new(), replaced);
        }
    }

    /// A password that is not a text, is empty or is too long is dropped, and the list of
    /// replaced fields names the field.
    #[test]
    fn a_bad_password_is_dropped_and_named() {
        let good = serde_json::to_value(device()).expect("json");
        for value in [
            Value::from(12),
            Value::from(""),
            Value::from("x".repeat(TEXT_CHARS + 1)),
        ] {
            let mut v = good.clone();
            v["airplay_password"] = value;
            let (read, replaced) = DeviceConfig::read::<serde_json::Error>(v).expect("device");
            assert_eq!(device(), read);
            assert_eq!(["airplay_password"], replaced.as_slice());
        }
    }

    #[test]
    fn a_null_password_gives_none_without_a_warning() {
        let mut v = serde_json::to_value(device()).expect("json");
        v["airplay_password"] = Value::Null;
        let (read, replaced) = DeviceConfig::read::<serde_json::Error>(v).expect("device");
        assert_eq!(device(), read);
        assert_eq!(Vec::<&str>::new(), replaced);
    }

    #[test]
    fn debug_of_a_device_hides_the_password() {
        let d = DeviceConfig {
            airplay_password: password("secret-marker"),
            ..device()
        };
        let debug = format!("{d:?}");
        assert!(debug.contains("airplay_password: Some(***)"), "{debug}");
        assert!(!debug.contains("secret-marker"), "{debug}");
    }

    /// The length is counted in characters, not in bytes.
    #[test]
    fn a_password_of_255_characters_outside_ascii_is_kept() {
        let text = "å".repeat(TEXT_CHARS);
        assert!(text.len() > TEXT_CHARS);
        let d = DeviceConfig {
            airplay_password: password(&text),
            ..device()
        };
        assert_eq!(Ok(()), d.check());
        let v = serde_json::to_value(&d).expect("json");
        let (read, replaced) = DeviceConfig::read::<serde_json::Error>(v).expect("device");
        assert_eq!(d, read);
        assert_eq!(Vec::<&str>::new(), replaced);
        assert!(!AirplayPassword::fits(&"å".repeat(TEXT_CHARS + 1)));
    }

    #[test]
    fn check_refuses_a_password_that_is_too_long() {
        let reason = Err("the AirPlay password is empty or longer than 255 characters");
        for text in [String::new(), "x".repeat(TEXT_CHARS + 1)] {
            let d = DeviceConfig {
                airplay_password: password(&text),
                ..device()
            };
            assert_eq!(reason, d.check());
        }
    }

    /// `text` as a Music User Token.
    #[expect(
        clippy::unnecessary_wraps,
        reason = "the value of the config field, which is an Option"
    )]
    pub(crate) fn user_token(text: &str) -> Option<MusicUserToken> {
        Some(MusicUserToken::parse(text).expect("a token"))
    }

    /// A device of an earlier version has no Music User Token, and a write adds no field.
    #[test]
    fn a_device_without_a_user_token_writes_no_field() {
        let v = serde_json::to_value(device()).expect("json");
        assert!(v.get("apple_music_user_token").is_none(), "{v}");
        let (read, replaced) = DeviceConfig::read::<serde_json::Error>(v).expect("device");
        assert_eq!(None, read.apple_music_user_token);
        assert_eq!(Vec::<&str>::new(), replaced);
    }

    #[test]
    fn a_user_token_is_stored() {
        let d = DeviceConfig {
            apple_music_user_token: user_token("AkJ0+user/token=="),
            ..device()
        };
        let v = serde_json::to_value(&d).expect("json");
        assert_eq!("AkJ0+user/token==", v["apple_music_user_token"]);
        let (read, replaced) = DeviceConfig::read::<serde_json::Error>(v).expect("device");
        assert_eq!(d, read);
        assert_eq!(Vec::<&str>::new(), replaced);
    }

    /// A stored token with white space at the end is read without it.
    #[test]
    fn a_stored_user_token_is_trimmed() {
        let mut v = serde_json::to_value(device()).expect("json");
        v["apple_music_user_token"] = Value::from(" Bearer tok\n");
        let (read, replaced) = DeviceConfig::read::<serde_json::Error>(v).expect("device");
        assert_eq!(user_token("tok"), read.apple_music_user_token);
        assert_eq!(Vec::<&str>::new(), replaced);
    }

    /// A token that is not a text or fails the check is dropped, and the warning names the
    /// field and not its value.
    #[test]
    fn a_bad_user_token_is_dropped_and_named() {
        let good = serde_json::to_value(device()).expect("json");
        keep_logs();
        for value in [
            Value::from(12),
            Value::from(""),
            Value::from("secret<"),
            Value::from("sec ret"),
            Value::from("s".repeat(crate::apple_music::token::MAX_CHARS + 1)),
            serde_json::json!({ "token": "secret" }),
        ] {
            let mut v = good.clone();
            v["apple_music_user_token"] = value.clone();
            let read: DeviceConfig = serde_json::from_value(v).expect("device");
            assert_eq!(device(), read, "{value}");
            let logs = take_logs();
            assert_eq!(
                vec![(
                    log::Level::Warn,
                    "[Living Room] stored values that cannot be used were replaced or dropped: \
                     apple_music_user_token"
                        .to_owned()
                )],
                logs,
                "{value}"
            );
        }
    }

    #[test]
    fn a_null_user_token_gives_none_without_a_warning() {
        let mut v = serde_json::to_value(device()).expect("json");
        v["apple_music_user_token"] = Value::Null;
        let (read, replaced) = DeviceConfig::read::<serde_json::Error>(v).expect("device");
        assert_eq!(device(), read);
        assert_eq!(Vec::<&str>::new(), replaced);
    }

    #[test]
    fn debug_of_a_device_hides_the_user_token() {
        let d = DeviceConfig {
            apple_music_user_token: user_token("secret-marker"),
            ..device()
        };
        let debug = format!("{d:?}");
        assert!(
            debug.contains("apple_music_user_token: Some(***)"),
            "{debug}"
        );
        assert!(!debug.contains("secret-marker"), "{debug}");
    }

    /// The files in `dir` that a read error moved there.
    fn bad_files(dir: &Path) -> Vec<PathBuf> {
        fs::read_dir(dir)
            .expect("read dir")
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("config.json.bad-")
            })
            .map(|e| e.path())
            .collect()
    }

    /// A read error other than a missing file also moves the file, here a directory.
    #[tokio::test]
    async fn unreadable_config_is_moved() {
        let dir = test_dir("unreadable");
        fs::create_dir_all(dir.join(CONFIG_FILE)).expect("dir");
        let store = open_devices(&dir).await.expect("open");
        assert!(store.is_empty());
        assert!(!dir.join(CONFIG_FILE).exists());

        let bad = bad_files(&dir);
        assert_eq!(1, bad.len());
        assert!(bad[0].is_dir());

        fs::remove_dir_all(&dir).expect("cleanup");
    }

    /// A file with one device that has a bad `id`, `key` or `credentials`, or that is not an
    /// object, is moved as a whole, and the error does not quote the values of the file.
    #[tokio::test]
    async fn config_with_a_bad_device_is_moved() {
        for (name, text) in [
            (
                "bad-key",
                format!(
                    r#"[{{"id":"x","key":"secret-marker","name":"x","credentials":"{CREDS}"}}]"#
                ),
            ),
            // Credentials that cannot be read, in the second device.
            ("bad-credentials", {
                let id = "11:22:33:44:55:66";
                let other = DeviceConfig {
                    pairing_id: id.into(),
                    key: device_key(id),
                    ..device()
                };
                let mut v = serde_json::to_value(other).expect("json");
                v["credentials"] = "secret-marker".into();
                serde_json::json!([device(), v]).to_string()
            }),
            // A device that is not an object.
            ("not-an-object", r#"["secret-marker"]"#.to_owned()),
        ] {
            let dir = test_dir(name);
            let path = dir.join(CONFIG_FILE);
            fs::write(&path, &text).expect("write");
            let e = DeviceStore::<DeviceConfig>::with(ConfigStore::at(&path))
                .await
                .expect_err("refused");
            let msg = e.to_string();
            assert!(!msg.contains("secret-marker"), "{msg}");

            let store = open_devices(&dir).await.expect("open");
            assert!(store.is_empty());
            assert!(!path.exists());
            let bad = bad_files(&dir);
            assert_eq!(1, bad.len());
            assert_eq!(text.as_bytes(), fs::read(&bad[0]).expect("read"));
            fs::remove_dir_all(&dir).expect("cleanup");
        }
    }

    /// The name has the UTC time. A taken name gets a number.
    #[test]
    fn bad_path_has_the_utc_time() {
        let dir = test_dir("bad-path");
        let at: Timestamp = "2026-12-19T10:15:00.7+02:00".parse().expect("time");
        let first = bad_path(&dir, at);
        assert_eq!(dir.join("config.json.bad-20261219T081500Z"), first);
        fs::write(&first, b"").expect("write");
        let second = bad_path(&dir, at);
        assert_eq!(dir.join("config.json.bad-20261219T081500Z-1"), second);
        fs::create_dir(&second).expect("dir");
        assert_eq!(
            dir.join("config.json.bad-20261219T081500Z-2"),
            bad_path(&dir, at)
        );
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    /// A move keeps the newest 3 moved files, also those with the Unix time of earlier versions,
    /// and deletes the others. Other files stay.
    #[tokio::test]
    async fn only_the_newest_bad_files_are_kept() {
        let dir = test_dir("bad-keep");
        let old_dir = dir.join("config.json.bad-1600000000");
        fs::create_dir_all(old_dir.join("inner")).expect("dir");
        for name in [
            "config.json.bad-1766000000",
            "config.json.bad-20200101T000000Z",
            "config.json.bad-20200101T000000Z-1",
            "config.json.bak",
            "cache_KEY.json",
        ] {
            fs::write(dir.join(name), b"x").expect("write");
        }
        fs::write(dir.join(CONFIG_FILE), b"[").expect("write");
        let store = open_devices(&dir).await.expect("open");
        assert!(store.is_empty());

        let names = sorted_names(&dir);
        assert_eq!(5, names.len(), "{names:?}");
        assert_eq!(
            [
                "cache_KEY.json",
                "config.json.bad-20200101T000000Z",
                "config.json.bad-20200101T000000Z-1",
            ],
            names[..3]
        );
        // The file of this move.
        assert!(names[3].starts_with("config.json.bad-2"), "{names:?}");
        assert_eq!(
            b"[",
            fs::read(dir.join(&names[3])).expect("read").as_slice()
        );
        assert_eq!("config.json.bak", names[4]);
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    /// The file of this move stays, also when a wrong clock gave it the oldest name.
    #[test]
    fn the_moved_file_is_kept() {
        let dir = test_dir("bad-kept");
        let names = [
            "config.json.bad-19700101T000000Z",
            "config.json.bad-20260101T000000Z",
            "config.json.bad-20260102T000000Z",
            "config.json.bad-20260103T000000Z",
        ];
        for name in names {
            fs::write(dir.join(name), b"x").expect("write");
        }
        remove_old_bad_files(&dir, &dir.join(names[0]));
        assert_eq!([names[0], names[2], names[3]], sorted_names(&dir)[..]);
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    /// The names of the files in `dir`, sorted.
    fn sorted_names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .expect("read dir")
            .map(|e| e.expect("entry").file_name().into_string().expect("name"))
            .collect();
        names.sort_unstable();
        names
    }

    /// The names that [`cache_store`] gives are cache file names for [`move_caches`].
    #[test]
    fn cache_file_names() {
        for id in ["AA:BB:CC:DD:EE:FF", "UUID-1", ""] {
            let store = cache_store(Path::new("dir"), &device_key(id));
            let name = store.path().file_name().and_then(|n| n.to_str());
            assert!(name.is_some_and(is_cache_file), "{name:?}");
        }
        for name in [
            "cache_.json",
            "cache_A.json.tmp",
            "config.json",
            "Cache_A.json",
        ] {
            assert!(!is_cache_file(name), "{name}");
        }
    }

    /// The caches of earlier versions move to the cache folder, which is made when it is missing.
    /// A cache that the folder has already, and other files, stay.
    #[test]
    fn caches_move_to_the_cache_folder() {
        let dir = test_dir("move-caches");
        let to = dir.join("data");
        for name in [
            "cache_A.json",
            "cache_B.json",
            "cache_C.json.tmp",
            CONFIG_FILE,
        ] {
            fs::write(dir.join(name), b"old").expect("write");
        }
        // The same folder under another name: nothing moves.
        fs::create_dir(dir.join("sub")).expect("dir");
        move_caches(&dir, &dir.join("sub/.."));
        assert!(dir.join("cache_A.json").exists());

        move_caches(&dir, &to);
        let read = |path: PathBuf| fs::read(path).expect("read");
        assert_eq!(b"old", read(to.join("cache_A.json")).as_slice());
        assert!(!dir.join("cache_A.json").exists());
        fs::write(dir.join("cache_A.json"), b"older").expect("write");
        move_caches(&dir, &to);
        assert_eq!(b"older", read(dir.join("cache_A.json")).as_slice());
        assert_eq!(b"old", read(to.join("cache_A.json")).as_slice());
        assert!(dir.join("cache_C.json.tmp").exists());
        assert!(dir.join(CONFIG_FILE).exists());
        assert!(!to.join(CONFIG_FILE).exists());
        // A missing folder to move from does nothing.
        move_caches(&dir.join("missing"), &to);
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[allow(
        unused_qualifications,
        reason = "the `#[proptest]` macro writes full paths that the lint finds not needed"
    )]
    mod props {
        use super::super::{DeviceConfig, TEXT_CHARS, device_key};
        use super::device;
        use proptest::prelude::*;
        use serde_json::{Map, Value};
        use std::collections::BTreeMap;
        use test_strategy::proptest;

        /// A text that a device can hold: no character that breaks a line.
        const CLEAN: &str = "[^\\p{Cc}\u{2028}\u{2029}]{0,40}";

        /// An AirPlay id like `AA:BB:CC:DD:EE:FF`, or any other id.
        fn id() -> impl Strategy<Value = String> {
            prop_oneof![
                any::<[u8; 6]>().prop_map(|m| m.map(|b| format!("{b:02X}")).join(":")),
                CLEAN,
            ]
        }

        /// A text that a device must not hold: one character that breaks a line in a clean
        /// text, or a text that is too long.
        fn hostile() -> impl Strategy<Value = String> {
            let breaks = prop::sample::select(vec![
                '\n', '\r', '\0', '\u{1b}', '\u{7f}', '\u{85}', '\u{2028}', '\u{2029}',
            ]);
            prop_oneof![
                (CLEAN, breaks, CLEAN).prop_map(|(a, c, b)| format!("{a}{c}{b}")),
                (1_usize..50).prop_map(|more| "x".repeat(TEXT_CHARS + more)),
            ]
        }

        /// `device()` with `text` in the field with the number `field`.
        fn with(field: u8, text: String) -> DeviceConfig {
            let mut d = device();
            match field {
                0 => d.name = text,
                1 => {
                    d.key = device_key(&text);
                    d.pairing_id = text;
                }
                _ => d.known_ids = vec![text],
            }
            d
        }

        fn read(d: &DeviceConfig) -> Option<DeviceConfig> {
            let text = serde_json::to_string(d).expect("json");
            serde_json::from_str(&text).ok()
        }

        /// A device that passes the check is read back as it was written.
        #[proptest]
        fn device_round_trip(#[strategy(id())] id: String, #[strategy(CLEAN)] name: String) {
            let mut d = with(1, id);
            d.name = name;
            prop_assert_eq!(Some(d.clone()), read(&d));
        }

        /// An AirPlay password of 1 to 255 characters, with any characters, is read back as it
        /// was written.
        #[proptest]
        fn password_round_trip(#[strategy("(.|\\n){1,255}")] text: String) {
            let mut d = device();
            d.airplay_password = super::password(&text);
            prop_assert_eq!(Ok(()), d.check());
            prop_assert_eq!(Some(d.clone()), read(&d));
        }

        #[proptest]
        fn reading_any_text_never_panics(text: String) {
            let _ = serde_json::from_str::<Vec<DeviceConfig>>(&text);
        }

        /// A list of devices with one changed byte, as a pasted backup can have, is read or
        /// refused. No panic.
        #[proptest]
        fn changed_list_never_panics(at: prop::sample::Index, byte: u8) {
            let mut text = serde_json::to_vec(&[device(), device()]).expect("json");
            let i = at.index(text.len());
            text[i] = byte;
            let _ = serde_json::from_slice::<Vec<DeviceConfig>>(&text);
        }

        /// The fields that take a default when they cannot be used.
        const LENIENT: [&str; 7] = [
            "airplay_password",
            "name",
            "known_ids",
            "address",
            "manual_address",
            "global_volume",
            "play_pause_key",
        ];

        /// Any JSON value, with some values that the fields can use. No decimal numbers: they
        /// are not always read back exactly.
        fn any_value() -> impl Strategy<Value = Value> {
            let leaf = prop_oneof![
                Just(Value::Null),
                any::<bool>().prop_map(Value::from),
                any::<i64>().prop_map(Value::from),
                any::<u64>().prop_map(Value::from),
                ".{0,20}".prop_map(Value::from),
                Just(Value::from("192.0.2.1")),
            ];
            leaf.prop_recursive(2, 8, 4, |inner| {
                prop_oneof![
                    prop::collection::vec(inner.clone(), 0..4).prop_map(Value::from),
                    prop::collection::btree_map("[a-z]{1,4}", inner, 0..4)
                        .prop_map(|m| Value::Object(m.into_iter().collect::<Map<_, _>>())),
                ]
            })
        }

        /// Any values in the fields that take a default, and any unknown fields, still give
        /// the device. It passes the check and is read back as it is written.
        #[proptest]
        fn lenient_fields_never_refuse(
            #[strategy(prop::collection::vec(any_value(), LENIENT.len()))] values: Vec<Value>,
            #[strategy(prop::collection::btree_map("[a-z_]{1,12}", any_value(), 0..4))]
            extra: BTreeMap<String, Value>,
        ) {
            let mut v = serde_json::to_value(device()).expect("json");
            for (name, value) in LENIENT.into_iter().zip(values) {
                v[name] = value;
            }
            for (name, value) in extra {
                if v.get(&name).is_none() {
                    v[name] = value;
                }
            }
            let d: DeviceConfig = serde_json::from_value(v).expect("device");
            prop_assert_eq!(Ok(()), d.check());
            prop_assert_eq!(Some(d.clone()), read(&d));
        }

        /// What is read from a device with one hostile text in the field `field`: a hostile
        /// pairing id is refused, a hostile name becomes the pairing id, and a hostile known id
        /// is dropped.
        fn read_hostile(field: u8) -> Option<DeviceConfig> {
            let mut expected = device();
            match field {
                0 => expected.name.clone_from(&expected.pairing_id),
                1 => return None,
                _ => expected.known_ids.clear(),
            }
            Some(expected)
        }

        /// A hostile text in one field gives what [`read_hostile`] says.
        #[proptest]
        fn hostile_text_is_not_read(
            #[strategy(hostile())] text: String,
            #[strategy(0_u8..3)] field: u8,
        ) {
            prop_assert_eq!(read_hostile(field), read(&with(field, text)));
        }

        /// Each text field at its limit is read. One character more, or a character that
        /// breaks a line, is not read.
        #[test]
        fn text_limits() {
            for field in 0..3 {
                for valid in [String::new(), "\u{e5}".repeat(TEXT_CHARS)] {
                    let d = with(field, valid);
                    assert_eq!(Some(d.clone()), read(&d), "field {field}");
                }
                for bad in ["\u{e5}".repeat(TEXT_CHARS + 1), "a\nb".into()] {
                    let expected = read_hostile(field);
                    assert_eq!(expected, read(&with(field, bad)), "field {field}");
                }
            }
        }
    }
}
