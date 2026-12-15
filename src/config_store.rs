// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Configured Apple TV devices, the driver settings and the cache files of the devices.
//!
//! The devices are in `config.json`, kept by a [`DeviceStore`] of the library. The settings and
//! the caches are written by one task, in the order they were queued, so the actors do not
//! wait for the disk. The library writes each file to a temporary file first and then
//! renames it, so a crash never leaves a broken file. On Unix, only the owner can read the files.

use crate::device::DeviceCache;
use crate::logging::is_one_line;
use log::{error, warn};
use ratv::{Credentials, ExposeSecret};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, oneshot};
use ucr_integration::config::{ConfigError, ConfigStore, DeviceStore};

const CONFIG_FILE: &str = "config.json";
const SETTINGS_FILE: &str = "settings.json";
/// Length of the device key used in entity ids.
pub const KEY_LEN: usize = 12;
/// Longest name or identifier of a stored device, in characters.
const TEXT_CHARS: usize = 255;

/// One configured Apple TV.
///
/// A device is read only if it passes [`DeviceConfig::check`]: in `config.json` and in a
/// restored backup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "StoredDevice")]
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
    /// Protocol for the Siri audio of this device.
    pub siri_mode: SiriMode,
}

impl DeviceConfig {
    /// Returns `true` if one of the identifiers belongs to this device.
    pub fn matches_any<'a>(&self, mut ids: impl Iterator<Item = &'a str>) -> bool {
        ids.any(|id| id == self.pairing_id || self.known_ids.iter().any(|k| k == id))
    }

    /// Checks a device before it is used: the key belongs to the pairing id, and the name and
    /// each identifier are on one line with at most 255 characters. The error text does not
    /// contain the values.
    pub fn check(&self) -> Result<(), &'static str> {
        if self.key != device_key(&self.pairing_id) {
            return Err("the key does not belong to the identifier");
        }
        let valid = |text: &str| is_one_line(text, TEXT_CHARS);
        if valid(&self.name) && valid(&self.pairing_id) && self.known_ids.iter().all(|id| valid(id))
        {
            Ok(())
        } else {
            Err("a name or an identifier is not one line of at most 255 characters")
        }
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

/// A device as it is read, before [`DeviceConfig::check`].
#[derive(Deserialize)]
struct StoredDevice {
    id: String,
    key: String,
    name: String,
    #[serde(default)]
    known_ids: Vec<String>,
    #[serde(default)]
    address: Option<IpAddr>,
    #[serde(default)]
    manual_address: bool,
    #[serde(deserialize_with = "de_credentials")]
    credentials: Credentials,
    #[serde(default = "default_true")]
    global_volume: bool,
    #[serde(default)]
    siri_mode: StoredSiriMode,
}

/// A [`SiriMode`] as it is read. An unknown name, for example of a newer version, is `Unknown`,
/// so that the device still loads.
#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StoredSiriMode {
    #[default]
    Auto,
    Mrp,
    #[serde(other)]
    Unknown,
}

impl TryFrom<StoredDevice> for DeviceConfig {
    type Error = &'static str;

    fn try_from(d: StoredDevice) -> Result<Self, Self::Error> {
        let cfg = Self {
            pairing_id: d.id,
            key: d.key,
            name: d.name,
            known_ids: d.known_ids,
            address: d.address,
            manual_address: d.manual_address,
            credentials: d.credentials,
            global_volume: d.global_volume,
            siri_mode: match d.siri_mode {
                StoredSiriMode::Auto | StoredSiriMode::Unknown => SiriMode::Auto,
                StoredSiriMode::Mrp => SiriMode::Mrp,
            },
        };
        cfg.check()?;
        // After the check: the name is one line.
        if matches!(d.siri_mode, StoredSiriMode::Unknown) {
            warn!("[{}] unknown Siri mode, Auto is used", cfg.name);
        }
        Ok(cfg)
    }
}

const fn default_true() -> bool {
    true
}

fn ser_credentials<S: Serializer>(credentials: &Credentials, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(credentials.to_secret_string().expose_secret())
}

fn de_credentials<'de, D: Deserializer<'de>>(d: D) -> Result<Credentials, D::Error> {
    let value = String::deserialize(d)?;
    value.parse().map_err(serde::de::Error::custom)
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
pub fn fnv1a(data: &[u8]) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;

    data.iter()
        .fold(OFFSET, |h, b| (h ^ u64::from(*b)).wrapping_mul(PRIME))
}

/// Open the configured devices in `config.json` of `dir`. A missing file gives an empty list.
///
/// A file that cannot be read, or that has a device that fails [`DeviceConfig::check`], is
/// moved to `config.json.bad-<unix time>`, so the next save does not overwrite it. Then the
/// list starts empty.
///
/// # Errors
///
/// The error of the second open, when the file could not be moved.
pub async fn open_devices(dir: &Path) -> Result<DeviceStore<DeviceConfig>, ConfigError> {
    let path = dir.join(CONFIG_FILE);
    // The text names the position of an error, not the values: they hold credentials.
    let msg = match DeviceStore::with(ConfigStore::at(&path)).await {
        Ok(store) => return Ok(store),
        Err(e) => e.to_string(),
    };
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let bad = dir.join(format!("{CONFIG_FILE}.bad-{secs}"));
    match fs::rename(&path, &bad) {
        Ok(()) => error!("{msg}. The file was moved to {}", bad.display()),
        Err(re) => error!("{msg}. Could not move the file to {}: {re}", bad.display()),
    }
    DeviceStore::with(ConfigStore::at(path)).await
}

/// Driver settings that are not part of a device.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriverSettings {
    /// Log debug messages of the driver and ratv.
    #[serde(default)]
    pub debug_log: bool,
}

/// Protocol for the Siri audio. The id in the setup page is the name in snake case.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    Serialize,
    strum::IntoStaticStr,
    strum::EnumString,
    strum::VariantArray,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum SiriMode {
    /// Companion, as the iPhone remote sends it. MRP if Companion is not connected.
    #[default]
    Auto,
    /// MRP only. Some devices with tvOS 27 record but do not hear this audio.
    Mrp,
}

impl SiriMode {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto (Companion, else MRP)",
            Self::Mrp => "MRP only",
        }
    }
}

/// Load the driver settings of `dir`. A missing file gives the defaults.
///
/// It is a free function, because the logger needs the settings before the store exists. So the
/// caller logs the error of a file that cannot be read or parsed, and uses the defaults.
pub async fn load_settings(dir: &Path) -> Result<DriverSettings, ConfigError> {
    let store = ConfigStore::<DriverSettings>::at(dir.join(SETTINGS_FILE));
    store.load().await.map(Option::unwrap_or_default)
}

/// A write for the task of a [`FileStore`].
#[derive(Debug)]
enum Job {
    Settings(DriverSettings),
    Cache {
        key: Arc<str>,
        cache: DeviceCache,
    },
    RemoveCache(Arc<str>),
    /// Answer when all earlier jobs are done.
    Flush(oneshot::Sender<()>),
}

/// Writes the driver settings and the cache files of the devices. One task does the writes in
/// the order they were queued, so the caller does not wait for the disk. Write errors are
/// logged.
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
        tokio::spawn(write_files(dir.clone(), rx));
        Self { dir, jobs }
    }

    /// Queue the save of the driver settings.
    pub fn save_settings(&self, settings: DriverSettings) {
        self.send(Job::Settings(settings));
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

/// Runs the jobs of a [`FileStore`] in order, until the last store is dropped.
async fn write_files(dir: Arc<Path>, mut jobs: mpsc::UnboundedReceiver<Job>) {
    while let Some(job) = jobs.recv().await {
        let result = match job {
            Job::Settings(settings) => {
                let store = ConfigStore::<DriverSettings>::at(dir.join(SETTINGS_FILE));
                store.store(&settings).await
            }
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
            siri_mode: SiriMode::Auto,
        }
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

    #[test]
    fn siri_mode_ids() {
        use strum::VariantArray;
        let ids: Vec<&str> = SiriMode::VARIANTS.iter().map(|&t| t.into()).collect();
        assert_eq!(["auto", "mrp"], ids.as_slice());
        let read = |v: serde_json::Value| serde_json::from_value::<DeviceConfig>(v);
        // Each mode is saved with its id and loads again.
        for &t in SiriMode::VARIANTS {
            assert_eq!(Ok(t), <&str>::from(t).parse());
            let d = DeviceConfig {
                siri_mode: t,
                ..device()
            };
            let v = serde_json::to_value(&d).expect("json");
            assert_eq!(<&str>::from(t), v["siri_mode"]);
            assert_eq!(d, read(v).expect("device"), "{t:?}");
        }
        assert!("fast".parse::<SiriMode>().is_err());
        // An unknown name, for example of a newer version, loads as `Auto`.
        let mut v = serde_json::to_value(device()).expect("json");
        v["siri_mode"] = "fast".into();
        assert_eq!(device(), read(v).expect("unknown"));
    }

    /// A settings file of an older version, with `siri_mode` or `siri_timing`, loads. The value
    /// is not used.
    #[test]
    fn old_settings_load() {
        for text in [
            r#"{"debug_log":true,"siri_timing":"paced_delay"}"#,
            r#"{"debug_log":true,"siri_mode":"mrp"}"#,
            r#"{"debug_log":true,"siri_mode":"mrp_paced_delay"}"#,
        ] {
            let old: DriverSettings = serde_json::from_str(text).expect(text);
            assert!(old.debug_log, "{text}");
        }
    }

    #[tokio::test]
    async fn settings_round_trip() {
        let dir = test_dir("settings");
        assert_eq!(
            DriverSettings::default(),
            load_settings(&dir).await.expect("defaults")
        );

        let store = FileStore::new(&dir);
        let settings = DriverSettings { debug_log: true };
        store.save_settings(settings);
        store.flush().await;
        assert_eq!(settings, load_settings(&dir).await.expect("settings"));

        // A broken file gives an error that names the file.
        fs::write(dir.join(SETTINGS_FILE), b"{").expect("write");
        let e = load_settings(&dir).await.expect_err("broken");
        assert!(matches!(e, ConfigError::Format { .. }), "{e}");
        assert!(e.to_string().contains(SETTINGS_FILE));
        // The error does not quote the file.
        fs::write(dir.join(SETTINGS_FILE), br#"{"debug_log":"quoted-value"}"#).expect("write");
        let e = load_settings(&dir).await.expect_err("wrong type");
        assert!(!e.to_string().contains("quoted-value"), "{e}");
        let _ = fs::remove_dir_all(&dir);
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
            siri_mode: SiriMode::Mrp,
            ..device()
        };
        store.add_or_update(d.clone()).await.expect("add");
        let text = fs::read_to_string(dir.join(CONFIG_FILE)).expect("read");
        let file: serde_json::Value = serde_json::from_str(&text).expect("json");
        assert_eq!("AA:BB:CC:DD:EE:FF", file[0]["id"]);
        assert!(file[0].get("pairing_id").is_none());
        assert_eq!(CREDS, file[0]["credentials"]);
        assert_eq!("mrp", file[0]["siri_mode"]);
        let again = open_devices(&dir).await.expect("open");
        assert_eq!(vec![d], again.all());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dir.join(CONFIG_FILE))
                .expect("meta")
                .permissions()
                .mode();
            assert_eq!(0o600, mode & 0o777);
        }
        fs::remove_dir_all(&dir).expect("cleanup");
    }

    /// A `config.json` with an unknown Siri mode loads the device with `Auto`, and the file is not
    /// moved.
    #[tokio::test]
    async fn config_with_an_unknown_siri_mode_loads() {
        let dir = test_dir("unknown-siri-mode");
        let mut v = serde_json::to_value(device()).expect("json");
        v["siri_mode"] = "fast".into();
        fs::write(dir.join(CONFIG_FILE), serde_json::json!([v]).to_string()).expect("write");
        let store = open_devices(&dir).await.expect("open");
        assert_eq!(vec![device()], store.all());
        assert_eq!(Vec::<PathBuf>::new(), bad_files(&dir));
        fs::remove_dir_all(&dir).expect("cleanup");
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
            siri_mode: SiriMode::Auto,
            ..d
        };
        assert_eq!(expected, read);
    }

    /// A device with a key of another identifier, or a name on two lines, is refused. A field
    /// that is not known is read.
    #[test]
    fn devices_are_checked() {
        let read = |v: serde_json::Value| serde_json::from_value::<DeviceConfig>(v);
        let good = serde_json::to_value(device()).expect("json");
        let mut v = good.clone();
        v["other"] = true.into();
        assert_eq!(device(), read(v).expect("unknown field"));
        let mut v = good.clone();
        v["key"] = "000000000000".into();
        assert!(read(v).is_err());
        let mut v = good;
        v["name"] = "a\nb".into();
        let e = read(v).expect_err("two lines");
        assert!(!e.to_string().contains("a\nb"), "{e}");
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

    /// A file with one device that fails the check or has a value of the wrong type is moved as
    /// a whole, and the error does not quote the values of the file.
    #[tokio::test]
    async fn config_with_a_bad_device_is_moved() {
        for (name, text) in [
            (
                "bad-key",
                format!(
                    r#"[{{"id":"x","key":"secret-marker","name":"x","credentials":"{CREDS}"}}]"#
                ),
            ),
            (
                "bad-type",
                r#"[{"id":"x","key":"x","name":"x","global_volume":"secret-marker"}]"#.into(),
            ),
            // A Siri mode that is not a text.
            ("bad-siri-mode", {
                let mut v = serde_json::to_value(device()).expect("json");
                v["siri_mode"] = 1.into();
                serde_json::json!([v]).to_string()
            }),
        ] {
            let dir = test_dir(name);
            let path = dir.join(CONFIG_FILE);
            fs::write(&path, &text).expect("write");
            let e = DeviceStore::<DeviceConfig>::with(ConfigStore::at(&path))
                .await
                .expect_err("refused");
            let msg = e.to_string();
            assert!(!msg.contains("secret-marker"), "{msg}");
            assert!(msg.contains(CONFIG_FILE) && msg.contains("line 1"), "{msg}");

            let store = open_devices(&dir).await.expect("open");
            assert!(store.is_empty());
            assert!(!path.exists());
            let bad = bad_files(&dir);
            assert_eq!(1, bad.len());
            assert_eq!(text.as_bytes(), fs::read(&bad[0]).expect("read"));
            fs::remove_dir_all(&dir).expect("cleanup");
        }
    }

    // The `#[proptest]` macro writes paths that the lint finds too long.
    #[allow(unused_qualifications)]
    mod props {
        use super::super::{DeviceConfig, TEXT_CHARS, device_key};
        use super::device;
        use proptest::prelude::*;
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

        /// A device with one hostile text in one field is refused.
        #[proptest]
        fn hostile_device_is_refused(
            #[strategy(hostile())] text: String,
            #[strategy(0_u8..3)] field: u8,
        ) {
            prop_assert!(read(&with(field, text)).is_none());
        }

        /// Each text field at its limit is read. One character more, or a character that
        /// breaks a line, is refused.
        #[test]
        fn text_limits() {
            for field in 0..3 {
                for valid in [String::new(), "\u{e5}".repeat(TEXT_CHARS)] {
                    let d = with(field, valid);
                    assert_eq!(Some(d.clone()), read(&d), "field {field}");
                }
                for bad in ["\u{e5}".repeat(TEXT_CHARS + 1), "a\nb".into()] {
                    assert_eq!(None, read(&with(field, bad)), "field {field}");
                }
            }
        }
    }
}
