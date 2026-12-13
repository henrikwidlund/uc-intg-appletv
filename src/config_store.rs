// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Configured Apple TV devices and per-device cache files.
//!
//! Files are written to a temporary file first and then renamed, so a crash never leaves a broken
//! file. The configuration holds credentials and is only readable by the owner.
//!
//! The data is serialized on the caller thread. One background thread writes the files in order,
//! so the actor thread does not wait for the disk.

use crate::logging::is_one_line;
use crate::util::cmp_names;
use log::{error, info};
use ratv::{Credentials, ExposeSecret};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::cmp::Ordering;
use std::fs;
use std::io::{self, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::oneshot;

const CONFIG_FILE: &str = "config.json";
const SETTINGS_FILE: &str = "settings.json";
/// Length of the device key used in entity ids.
pub const KEY_LEN: usize = 12;

/// One configured Apple TV.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceConfig {
    /// Identifier at pairing time. It never changes.
    pub id: String,
    /// Key for the entity ids, see [`device_key`].
    pub key: String,
    /// Device name.
    pub name: String,
    /// Latest AirPlay, MRP and Companion identifiers. They can change after tvOS updates.
    #[serde(default)]
    pub known_ids: Vec<String>,
    /// Last known IP address.
    #[serde(default)]
    pub address: Option<IpAddr>,
    /// The address was entered by the user. Multicast discovery is only used as a fallback.
    #[serde(default)]
    pub manual_address: bool,
    /// Pairing credentials.
    #[serde(
        serialize_with = "ser_credentials",
        deserialize_with = "de_credentials"
    )]
    pub credentials: Credentials,
    /// Change the volume of all AirPlay outputs together.
    #[serde(default = "default_true")]
    pub global_volume: bool,
}

impl DeviceConfig {
    /// Returns `true` if one of the identifiers belongs to this device.
    pub fn matches<'a>(&self, mut ids: impl Iterator<Item = &'a str>) -> bool {
        ids.any(|id| id == self.id || self.known_ids.iter().any(|k| k == id))
    }

    /// The order of the devices in lists and in the configuration file: by name, ignoring upper
    /// and lower case, then by the exact name, then by key.
    pub fn cmp_list_order(&self, other: &Self) -> Ordering {
        cmp_names(&self.name, &other.name).then_with(|| self.key.cmp(&other.key))
    }
}

/// Sort the devices in [`DeviceConfig::cmp_list_order`].
pub(crate) fn sort_list_order(devices: &mut [&DeviceConfig]) {
    devices.sort_unstable_by(|a, b| a.cmp_list_order(b));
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

/// Version of the backup format.
const BACKUP_VERSION: u8 = 1;

#[derive(Serialize)]
struct BackupRef<'a> {
    version: u8,
    devices: &'a [&'a DeviceConfig],
}

/// Longest name or identifier of a device in a backup, in characters.
const BACKUP_TEXT_CHARS: usize = 255;
/// Largest number of `known_ids` of a device in a backup.
const BACKUP_KNOWN_IDS: usize = 16;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Backup {
    version: u8,
    devices: Vec<BackupDevice>,
}

/// A device of a backup: the fields of [`DeviceConfig`]. A field that is not known is an error.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BackupDevice {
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
}

impl From<BackupDevice> for DeviceConfig {
    fn from(d: BackupDevice) -> Self {
        Self {
            id: d.id,
            key: d.key,
            name: d.name,
            known_ids: d.known_ids,
            address: d.address,
            manual_address: d.manual_address,
            credentials: d.credentials,
            global_volume: d.global_volume,
        }
    }
}

/// Sort the devices in [`DeviceConfig::cmp_list_order`] and serialize them for a backup. The text
/// contains the pairing credentials.
pub fn backup_json(devices: &mut [&DeviceConfig]) -> Option<String> {
    sort_list_order(devices);
    serde_json::to_string(&BackupRef {
        version: BACKUP_VERSION,
        devices,
    })
    .ok()
}

/// Read the devices of a backup. Returns `None` if the text is not a valid backup.
///
/// The text comes from the Remote, so the check is strict: no field that is not known, and
/// each device must pass [`has_valid_texts`] and [`has_valid_key`]. The configuration file has
/// no such limits, so [`backup_json`] can write a backup that is refused here: a device that
/// fails [`has_valid_texts`]. An empty name or identifier is valid.
///
/// The reason is not returned, because the text contains secrets and parse errors can quote it.
pub fn parse_backup(text: &str) -> Option<Vec<DeviceConfig>> {
    let backup: Backup = serde_json::from_str(text.trim()).ok()?;
    if backup.version != BACKUP_VERSION || backup.devices.is_empty() {
        return None;
    }
    let mut devices: Vec<DeviceConfig> = Vec::with_capacity(backup.devices.len());
    for device in backup.devices {
        let device = DeviceConfig::from(device);
        if !has_valid_texts(&device) || !has_valid_key(&device, &devices) {
            return None;
        }
        devices.push(device);
    }
    Some(devices)
}

/// Returns `true` if the name, the identifier and each of the `known_ids` of `device` are on
/// one line and have at most [`BACKUP_TEXT_CHARS`] characters, and there are at most
/// [`BACKUP_KNOWN_IDS`] `known_ids`.
fn has_valid_texts(device: &DeviceConfig) -> bool {
    let valid = |text: &str| is_one_line(text, BACKUP_TEXT_CHARS);
    valid(&device.name)
        && valid(&device.id)
        && device.known_ids.len() <= BACKUP_KNOWN_IDS
        && device.known_ids.iter().all(|id| valid(id))
}

/// Returns `true` if the key of `device` belongs to its identifier and no device in `earlier`
/// has the same key.
fn has_valid_key(device: &DeviceConfig, earlier: &[DeviceConfig]) -> bool {
    device.key == device_key(&device.id) && earlier.iter().all(|d| d.key != device.key)
}

/// Remove each device that fails [`has_valid_key`] and log an error for it. Of two devices with
/// the same key, the first stays.
fn skip_bad_keys(devices: &mut Vec<DeviceConfig>) {
    let mut i = 0;
    while i < devices.len() {
        if has_valid_key(&devices[i], &devices[..i]) {
            i += 1;
        } else {
            let device = devices.remove(i);
            error!(
                "{CONFIG_FILE}: device {:?} (id {:?}, key {:?}) skipped: the key does not belong \
                 to the identifier, or an earlier device has the same key",
                device.name, device.id, device.key
            );
        }
    }
}

/// 64-bit FNV-1a hash. The output never changes between Rust versions.
pub fn fnv1a(data: &[u8]) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0100_0000_01b3;

    data.iter()
        .fold(OFFSET, |h, b| (h ^ u64::from(*b)).wrapping_mul(PRIME))
}

/// Driver settings that are not part of a device.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriverSettings {
    /// Log debug messages of the driver and ratv.
    #[serde(default)]
    pub debug_log: bool,
    #[serde(default)]
    pub siri_mode: SiriMode,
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
    Deserialize,
    strum::IntoStaticStr,
    strum::EnumString,
    strum::VariantArray,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
#[repr(u8)]
pub enum SiriMode {
    /// Companion, as the iPhone remote sends it. MRP if Companion is not connected.
    /// The names `mrp_paced` and `mrp_paced_delay` in a settings file also load as this mode.
    #[default]
    #[serde(alias = "mrp_paced", alias = "mrp_paced_delay")]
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

    /// Value of `self as u8`. Unknown values give `Auto`.
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Mrp,
            _ => Self::Auto,
        }
    }
}

/// Load the driver settings. A missing file gives the defaults.
///
/// It is a free function, because the logger needs the settings before the store exists. So the
/// caller logs the error of a file that cannot be read or parsed, and uses the defaults.
pub fn load_settings(dir: &Path) -> io::Result<DriverSettings> {
    let path = dir.join(SETTINGS_FILE);
    let e = match read_json(&path) {
        Ok(settings) => return Ok(settings.unwrap_or_default()),
        Err(e) => e,
    };
    Err(io::Error::new(e.kind(), read_error_text(&path, &e)))
}

/// Reads and writes the configuration files.
#[derive(Debug, Clone)]
pub struct ConfigStore {
    dir: PathBuf,
    writer: Arc<Writer>,
}

impl ConfigStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            writer: Arc::new(Writer::new()),
        }
    }

    /// Load the configured devices. A missing file gives an empty list.
    ///
    /// A file that cannot be read or parsed is moved to `config.json.bad-<unix time>`, so the next
    /// save does not overwrite it. A device with a bad key is skipped, see [`skip_bad_keys`].
    pub fn load_devices(&self) -> Vec<DeviceConfig> {
        self.writer.flush();
        let path = self.dir.join(CONFIG_FILE);
        let e = match read_json::<Vec<DeviceConfig>>(&path) {
            Ok(devices) => {
                let mut devices = devices.unwrap_or_default();
                skip_bad_keys(&mut devices);
                return devices;
            }
            Err(e) => e,
        };
        let secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let bad = self.dir.join(format!("{CONFIG_FILE}.bad-{secs}"));
        let msg = read_error_text(&path, &e);
        match fs::rename(&path, &bad) {
            Ok(()) => error!("{msg}. The file was moved to {}", bad.display()),
            Err(re) => error!("{msg}. Could not move the file to {}: {re}", bad.display()),
        }
        Vec::new()
    }

    /// Sort the devices in [`DeviceConfig::cmp_list_order`] and queue their save. The write runs
    /// on the writer thread: the caller does not wait for the disk, and gets the result from the
    /// returned [`SaveWait`]. If the writer thread is missing, the write runs at once on this
    /// thread.
    pub fn save_devices(&self, devices: &mut [&DeviceConfig]) -> io::Result<SaveWait> {
        sort_list_order(devices);
        let data = serde_json::to_vec_pretty(&devices).map_err(io::Error::other)?;
        let (tx, rx) = oneshot::channel();
        self.writer.send(Job::Write {
            path: self.dir.join(CONFIG_FILE),
            data,
            private: true,
            done: Some(tx),
        });
        info!("Saving the configuration with {} device(s)", devices.len());
        Ok(SaveWait(rx))
    }

    /// Sort the devices in [`DeviceConfig::cmp_list_order`] and queue their save. A write error is
    /// only logged. Use it where no caller waits for the result.
    pub fn queue_devices(&self, devices: &mut [&DeviceConfig]) -> io::Result<()> {
        sort_list_order(devices);
        self.write_json(self.dir.join(CONFIG_FILE), devices, true)
    }

    /// Queue the save of the driver settings. A write error is only logged.
    pub fn save_settings(&self, settings: DriverSettings) -> io::Result<()> {
        self.write_json(self.dir.join(SETTINGS_FILE), &settings, false)
    }

    /// Load the cache of a device. A missing or broken file gives `None`.
    ///
    /// It waits for the queued writes and reads the file on the caller thread. Use it only at
    /// startup.
    pub fn load_cache<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        self.writer.flush();
        let path = self.cache_path(key);
        read_json(&path).unwrap_or_else(|e| {
            error!("Error reading {}: {e}", path.display());
            None
        })
    }

    /// Save the cache of a device. Write errors are only logged.
    pub fn save_cache<T: Serialize>(&self, key: &str, cache: &T) -> io::Result<()> {
        self.write_json(self.cache_path(key), cache, false)
    }

    /// Delete the cache of a device.
    pub fn remove_cache(&self, key: &str) {
        self.writer.send(Job::Remove(self.cache_path(key)));
    }

    /// Wait for the queued jobs.
    #[cfg(test)]
    pub fn flush(&self) {
        self.writer.flush();
    }

    /// Stop the writer thread until the returned sender sends or is dropped. Later jobs wait.
    /// A flush or the drop of the last store blocks until then. Needs the writer thread.
    #[cfg(test)]
    pub fn hold(&self) -> mpsc::Sender<()> {
        let (tx, rx) = mpsc::channel();
        self.writer.send(Job::Hold(rx));
        tx
    }

    fn cache_path(&self, key: &str) -> PathBuf {
        self.dir.join(format!("cache_{key}.json"))
    }

    /// Serialize the value and queue the write. Returns only serialization errors.
    fn write_json<T: Serialize + ?Sized>(
        &self,
        path: PathBuf,
        value: &T,
        private: bool,
    ) -> io::Result<()> {
        let data = serde_json::to_vec_pretty(value).map_err(io::Error::other)?;
        self.writer.send(Job::Write {
            path,
            data,
            private,
            done: None,
        });
        Ok(())
    }
}

/// The result of a write that the writer thread does. The caller logs a write error.
#[derive(Debug)]
#[must_use = "wait for the write result, or the caller does not know when the write ends"]
pub struct SaveWait(oneshot::Receiver<io::Result<()>>);

impl SaveWait {
    /// Wait for the end of the write, without blocking the thread.
    pub async fn wait(self) -> io::Result<()> {
        self.0.await.map_err(io::Error::other)?
    }

    /// Wait for the end of the write on this thread. For tests outside of an async runtime.
    #[cfg(test)]
    pub fn wait_blocking(self) -> io::Result<()> {
        self.0.blocking_recv().map_err(io::Error::other)?
    }
}

/// File changes for the background thread.
#[derive(Debug)]
enum Job {
    Write {
        path: PathBuf,
        data: Vec<u8>,
        private: bool,
        /// Gets the result, and the receiver logs errors. Without it, errors are logged here.
        done: Option<oneshot::Sender<io::Result<()>>>,
    },
    Remove(PathBuf),
    /// Answer when all earlier jobs are done.
    Flush(mpsc::SyncSender<()>),
    /// Wait until the sender sends or is dropped.
    #[cfg(test)]
    Hold(mpsc::Receiver<()>),
}

impl Job {
    fn run(self) {
        match self {
            Self::Write {
                path,
                data,
                private,
                done,
            } => {
                let result = write_file(&path, &data, private);
                // The receiver logs the error. Log it here if there is no receiver or it is gone.
                let unsent = match done {
                    Some(done) => done.send(result).err(),
                    None => Some(result),
                };
                if let Some(Err(e)) = unsent {
                    error!("Error writing {}: {e}", path.display());
                }
            }
            Self::Remove(path) => {
                if let Err(e) = fs::remove_file(&path)
                    && e.kind() != io::ErrorKind::NotFound
                {
                    error!("Error deleting {}: {e}", path.display());
                }
            }
            Self::Flush(done) => {
                let _ = done.send(());
            }
            #[cfg(test)]
            Self::Hold(rx) => {
                let _ = rx.recv();
            }
        }
    }
}

/// Runs the jobs in order on one thread. When the last [`ConfigStore`] is dropped, the queued
/// jobs are done before the thread ends.
#[derive(Debug)]
struct Writer {
    tx: Option<mpsc::Sender<Job>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Writer {
    fn new() -> Self {
        let (tx, rx) = mpsc::channel::<Job>();
        match thread::Builder::new()
            .name("config-writer".into())
            .spawn(move || rx.into_iter().for_each(Job::run))
        {
            Ok(thread) => Self {
                tx: Some(tx),
                thread: Some(thread),
            },
            Err(e) => {
                error!("Could not start the config writer thread, writing directly: {e}");
                Self {
                    tx: None,
                    thread: None,
                }
            }
        }
    }

    /// Queue the job. Without the thread, the job runs on the caller thread.
    fn send(&self, job: Job) {
        let job = match &self.tx {
            Some(tx) => match tx.send(job) {
                Ok(()) => return,
                Err(mpsc::SendError(job)) => job,
            },
            None => job,
        };
        job.run();
    }

    /// Wait until all queued jobs are done.
    fn flush(&self) {
        let (tx, rx) = mpsc::sync_channel(1);
        self.send(Job::Flush(tx));
        let _ = rx.recv();
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        // Closing the channel ends the thread after the queued jobs.
        self.tx = None;
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            error!("The config writer thread failed");
        }
    }
}

fn read_json<T: DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    match fs::read(path) {
        Ok(data) => serde_json::from_slice(&data)
            .map(Some)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Text of a failed read. A parse error gives only its class and position, because serde
/// messages can quote values of the file, for example credentials.
fn read_error_text(path: &Path, e: &io::Error) -> String {
    e.get_ref()
        .and_then(<dyn std::error::Error + Send + Sync>::downcast_ref::<serde_json::Error>)
        .map_or_else(
            || format!("Error reading {}: {e}", path.display()),
            |j| {
                format!(
                    "Invalid {}: {:?} error at line {} column {}",
                    path.display(),
                    j.classify(),
                    j.line(),
                    j.column()
                )
            },
        )
}

fn write_file(
    path: &Path,
    data: &[u8],
    // Only Unix has file modes.
    #[cfg_attr(not(unix), expect(unused_variables))] private: bool,
) -> io::Result<()> {
    let tmp = path.with_extension("json.tmp");
    // A file left from a failed write keeps its old mode, so always create a new file.
    if let Err(e) = fs::remove_file(&tmp)
        && e.kind() != io::ErrorKind::NotFound
    {
        return Err(e);
    }
    {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        file.write_all(data)?;
        file.sync_all()?;
    }
    fs::rename(&tmp, path)?;
    // Make the rename durable. The file has the new data, so an error here is not a failed write.
    #[cfg(unix)]
    {
        let dir = path
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        if let Err(e) = fs::File::open(dir).and_then(|d| d.sync_all()) {
            log::warn!(
                "{} is written, but the sync of its folder failed: {e}",
                path.display()
            );
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const CREDS: &str = "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1:\
        b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2:\
        4141:4242";

    pub(crate) fn device() -> DeviceConfig {
        DeviceConfig {
            id: "AA:BB:CC:DD:EE:FF".into(),
            key: device_key("AA:BB:CC:DD:EE:FF"),
            name: "Living Room".into(),
            known_ids: vec!["AA:BB:CC:DD:EE:00".into(), "UUID-1".into()],
            address: Some("192.0.2.6".parse().expect("ip")),
            manual_address: false,
            credentials: CREDS.parse().expect("credentials"),
            global_volume: true,
        }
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

    #[test]
    fn matches_any_known_id() {
        let d = device();
        assert!(d.matches(["X", "AA:BB:CC:DD:EE:FF"].into_iter()));
        assert!(d.matches(std::iter::once("UUID-1")));
        assert!(!d.matches(["UUID-2", "AA:BB:CC:DD:EE:11"].into_iter()));
    }

    #[test]
    fn siri_mode_ids() {
        use strum::VariantArray;
        let ids: Vec<&str> = SiriMode::VARIANTS.iter().map(|&t| t.into()).collect();
        assert_eq!(["auto", "mrp"], ids.as_slice());
        for &t in SiriMode::VARIANTS {
            assert_eq!(Ok(t), <&str>::from(t).parse());
            assert_eq!(t, SiriMode::from_u8(t as u8));
        }
        assert!("fast".parse::<SiriMode>().is_err());
        // A settings file without `siri_mode`, or with `siri_timing`, loads as `Auto`.
        let old: DriverSettings =
            serde_json::from_str(r#"{"debug_log":true,"siri_timing":"paced_delay"}"#)
                .expect("json");
        assert_eq!(SiriMode::Auto, old.siri_mode);
        let test: DriverSettings =
            serde_json::from_str(r#"{"debug_log":true,"siri_mode":"mrp_paced_delay"}"#)
                .expect("json");
        assert!(test.debug_log);
        assert_eq!(SiriMode::Auto, test.siri_mode);
    }

    #[test]
    fn settings_round_trip() {
        let dir = std::env::temp_dir().join(format!(
            "uc-intg-appletv-test-settings-{}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("dir");
        assert_eq!(
            DriverSettings::default(),
            load_settings(&dir).expect("defaults")
        );

        let store = ConfigStore::new(&dir);
        let settings = DriverSettings {
            debug_log: true,
            siri_mode: SiriMode::Mrp,
        };
        store.save_settings(settings).expect("save");
        store.writer.flush();
        assert_eq!(settings, load_settings(&dir).expect("settings"));

        // A broken file gives an error that names the file.
        fs::write(dir.join(SETTINGS_FILE), b"{").expect("write");
        let e = load_settings(&dir).expect_err("broken");
        assert_eq!(io::ErrorKind::InvalidData, e.kind());
        assert!(e.to_string().contains(SETTINGS_FILE));
        // The error does not quote the file.
        fs::write(dir.join(SETTINGS_FILE), br#"{"siri_mode":"quoted-value"}"#).expect("write");
        let e = load_settings(&dir).expect_err("unknown mode");
        assert!(!e.to_string().contains("quoted-value"), "{e}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn config_round_trip() {
        let dir = std::env::temp_dir().join(format!("uc-intg-appletv-test-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("dir");
        let store = ConfigStore::new(&dir);
        assert_eq!(Vec::<DeviceConfig>::new(), store.load_devices());

        // A file left from a failed write must not keep its mode.
        fs::write(dir.join("config.json.tmp"), b"x").expect("tmp");
        let devices = vec![device()];
        store
            .save_devices(&mut [&devices[0]])
            .expect("save")
            .wait_blocking()
            .expect("write");
        assert_eq!(devices, store.load_devices());

        store.queue_devices(&mut []).expect("queue");
        store.writer.flush();
        assert_eq!(Vec::<DeviceConfig>::new(), store.load_devices());
        store.queue_devices(&mut [&devices[0]]).expect("queue");
        store.writer.flush();
        assert_eq!(devices, store.load_devices());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dir.join(CONFIG_FILE))
                .expect("meta")
                .permissions()
                .mode();
            assert_eq!(0o600, mode & 0o777);
        }

        store
            .save_cache("KEY", &vec!["a".to_string()])
            .expect("cache");
        assert_eq!(
            Some(vec!["a".to_string()]),
            store.load_cache::<Vec<String>>("KEY")
        );
        store.remove_cache("KEY");
        assert_eq!(None, store.load_cache::<Vec<String>>("KEY"));

        fs::remove_dir_all(&dir).expect("cleanup");
    }

    /// The configuration file is not read as strictly as a backup.
    #[test]
    fn device_config_is_lenient() {
        let mut v = serde_json::to_value(device()).expect("json");
        v["other"] = true.into();
        v["name"] = "a\nb".into();
        let d: DeviceConfig = serde_json::from_value(v).expect("device");
        assert_eq!("a\nb", d.name);
    }

    /// A backup device and a configuration device have the same default values.
    #[test]
    fn backup_device_has_the_defaults_of_device_config() {
        let d = device();
        let v = serde_json::json!({
            "id": d.id,
            "key": d.key,
            "name": d.name,
            "credentials": CREDS,
        });
        let from_config: DeviceConfig = serde_json::from_value(v.clone()).expect("device");
        let backup = serde_json::json!({ "version": BACKUP_VERSION, "devices": [v] });
        assert_eq!(Some(vec![from_config]), parse_backup(&backup.to_string()));
    }

    #[test]
    fn backup_round_trip() {
        let devices = vec![device()];
        let text = backup_json(&mut [&devices[0]]).expect("backup");
        assert_eq!(Some(devices), parse_backup(&format!("  {text}\n")));
    }

    #[test]
    fn the_list_order_ignores_the_case_of_the_name() {
        let named = |name: &str, key: &str| DeviceConfig {
            name: name.into(),
            key: key.into(),
            ..device()
        };
        let mut devices = [
            named("living room", "B"),
            named("ärm", "A"),
            named("Kitchen", "A"),
            named("Living Room", "C"),
            named("living room", "A"),
            named("Äpple", "A"),
        ];
        devices.sort_unstable_by(DeviceConfig::cmp_list_order);
        let order: Vec<(&str, &str)> = devices
            .iter()
            .map(|d| (d.name.as_str(), d.key.as_str()))
            .collect();
        assert_eq!(
            vec![
                ("Kitchen", "A"),
                // Names that are equal when case is ignored: by exact name, then by key.
                ("Living Room", "C"),
                ("living room", "A"),
                ("living room", "B"),
                ("Äpple", "A"),
                ("ärm", "A"),
            ],
            order
        );
    }

    #[test]
    fn invalid_backups_are_rejected() {
        let valid = backup_json(&mut [&device()]).expect("backup");
        assert_eq!(None, parse_backup(""));
        assert_eq!(None, parse_backup("{broken"));
        assert_eq!(None, parse_backup(&valid[..valid.len() - 2]));
        assert_eq!(
            None,
            parse_backup(&valid.replace("\"version\":1", "\"version\":2"))
        );
        assert_eq!(None, parse_backup(r#"{"version":1,"devices":[]}"#));

        // The key must belong to the identifier.
        let other = valid.replace(&device_key("AA:BB:CC:DD:EE:FF"), "000000000000");
        assert_eq!(None, parse_backup(&other));

        // Two devices with the same key.
        let one = serde_json::to_string(&device()).expect("device");
        let twice = format!(r#"{{"version":1,"devices":[{one},{one}]}}"#);
        assert_eq!(None, parse_backup(&twice));
    }

    /// At load, a device with a key of another identifier, or with the key of an earlier device,
    /// is skipped. The other devices load.
    #[test]
    fn devices_with_bad_keys_are_skipped_at_load() {
        let dir = std::env::temp_dir().join(format!(
            "uc-intg-appletv-test-bad-keys-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("dir");
        let first = device();
        let wrong_key = DeviceConfig {
            id: "02:00:00:00:00:01".into(),
            key: "000000000000".into(),
            name: "Wrong key".into(),
            ..device()
        };
        let twice = DeviceConfig {
            name: "Twice".into(),
            ..device()
        };
        let last = DeviceConfig {
            id: "02:00:00:00:00:02".into(),
            key: device_key("02:00:00:00:00:02"),
            name: "Bedroom".into(),
            ..device()
        };
        // A skipped device does not take the key from a later device.
        let key_of_last = DeviceConfig {
            id: "02:00:00:00:00:03".into(),
            key: last.key.clone(),
            name: "Key of last".into(),
            ..device()
        };
        let all = [&key_of_last, &first, &wrong_key, &twice, &last];
        let text = serde_json::to_vec(&all).expect("json");
        fs::write(dir.join(CONFIG_FILE), &text).expect("write");

        let store = ConfigStore::new(&dir);
        assert_eq!(vec![first, last], store.load_devices());
        // The file stays as it is.
        assert_eq!(text, fs::read(dir.join(CONFIG_FILE)).expect("read"));

        fs::remove_dir_all(&dir).expect("cleanup");
    }

    #[test]
    fn broken_config_is_moved() {
        let dir =
            std::env::temp_dir().join(format!("uc-intg-appletv-test-bad-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("dir");
        fs::write(dir.join(CONFIG_FILE), b"{broken").expect("write");
        let store = ConfigStore::new(&dir);
        assert_eq!(Vec::<DeviceConfig>::new(), store.load_devices());
        assert!(!dir.join(CONFIG_FILE).exists());

        let bad: Vec<_> = fs::read_dir(&dir)
            .expect("read dir")
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("config.json.bad-")
            })
            .collect();
        assert_eq!(1, bad.len());
        assert_eq!(
            b"{broken".as_slice(),
            fs::read(bad[0].path()).expect("read")
        );

        fs::remove_dir_all(&dir).expect("cleanup");
    }

    /// A read error other than a missing file also moves the file, here a directory.
    #[test]
    fn unreadable_config_is_moved() {
        let dir = std::env::temp_dir().join(format!(
            "uc-intg-appletv-test-unreadable-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join(CONFIG_FILE)).expect("dir");
        let store = ConfigStore::new(&dir);
        assert_eq!(Vec::<DeviceConfig>::new(), store.load_devices());
        assert!(!dir.join(CONFIG_FILE).exists());

        let bad: Vec<_> = fs::read_dir(&dir)
            .expect("read dir")
            .filter_map(Result::ok)
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("config.json.bad-")
            })
            .collect();
        assert_eq!(1, bad.len());
        assert!(bad[0].path().is_dir());

        fs::remove_dir_all(&dir).expect("cleanup");
    }

    /// A parse error of the configuration does not quote the values of the file.
    #[test]
    fn config_error_text_has_no_values() {
        let dir = std::env::temp_dir().join(format!(
            "uc-intg-appletv-test-quoted-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("dir");
        let path = dir.join(CONFIG_FILE);
        let text = br#"[{"id":"x","key":"x","name":"x","global_volume":"secret-marker"}]"#;
        fs::write(&path, text).expect("write");

        let e = read_json::<Vec<DeviceConfig>>(&path).expect_err("wrong type");
        assert!(e.to_string().contains("secret-marker"), "serde quotes it");
        let msg = read_error_text(&path, &e);
        assert!(!msg.contains("secret-marker"), "{msg}");
        assert!(msg.contains(CONFIG_FILE) && msg.contains("line 1"), "{msg}");

        let store = ConfigStore::new(&dir);
        assert_eq!(Vec::<DeviceConfig>::new(), store.load_devices());
        assert!(!path.exists());
        let bad = fs::read_dir(&dir)
            .expect("read dir")
            .filter_map(Result::ok)
            .find(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("config.json.bad-")
            })
            .expect("moved");
        assert_eq!(text.as_slice(), fs::read(bad.path()).expect("read"));

        fs::remove_dir_all(&dir).expect("cleanup");
    }

    // The `#[proptest]` macro writes paths that the lint finds too long.
    #[allow(unused_qualifications)]
    mod props {
        use super::super::{
            BACKUP_KNOWN_IDS, BACKUP_TEXT_CHARS, DeviceConfig, backup_json, device_key,
            parse_backup,
        };
        use super::device;
        use proptest::prelude::*;
        use std::collections::BTreeSet;
        use test_strategy::proptest;

        /// A text that a backup can hold: no character that breaks a line.
        const CLEAN: &str = "[^\\p{Cc}\u{2028}\u{2029}]{0,40}";

        /// An AirPlay id like `AA:BB:CC:DD:EE:FF`, or any other id.
        fn id() -> impl Strategy<Value = String> {
            prop_oneof![
                any::<[u8; 6]>().prop_map(|m| m.map(|b| format!("{b:02X}")).join(":")),
                CLEAN,
            ]
        }

        /// A text that a backup must not hold: one character that breaks a line in a clean
        /// text, or a text that is too long.
        fn hostile() -> impl Strategy<Value = String> {
            let breaks = prop::sample::select(vec![
                '\n', '\r', '\0', '\u{1b}', '\u{7f}', '\u{85}', '\u{2028}', '\u{2029}',
            ]);
            prop_oneof![
                (CLEAN, breaks, CLEAN).prop_map(|(a, c, b)| format!("{a}{c}{b}")),
                (1_usize..50).prop_map(|more| "x".repeat(BACKUP_TEXT_CHARS + more)),
            ]
        }

        fn keys(list: &[DeviceConfig]) -> BTreeSet<&str> {
            list.iter().map(|d| d.key.as_str()).collect()
        }

        /// A backup gives back its devices.
        #[proptest]
        fn backup_round_trip(
            #[strategy(prop::collection::btree_set(id(), 1..4))] ids: BTreeSet<String>,
            #[strategy(CLEAN)] name: String,
        ) {
            let devices: Vec<_> = ids
                .into_iter()
                .map(|id| {
                    let mut d = device();
                    d.key = device_key(&id);
                    d.id = id;
                    d.name.clone_from(&name);
                    d
                })
                .collect();
            let mut refs: Vec<_> = devices.iter().collect();
            let text = backup_json(&mut refs).expect("backup");
            let parsed = parse_backup(&text).expect("parse");
            prop_assert_eq!(keys(&devices), keys(&parsed));
            for d in &parsed {
                prop_assert!(devices.contains(d));
            }
        }

        #[proptest]
        fn parse_backup_never_panics(text: String) {
            let _ = parse_backup(&text);
        }

        /// A backup that is cut or changed at one place: no panic.
        #[proptest]
        fn changed_backup_never_panics(at: prop::sample::Index, byte: u8) {
            let d = device();
            let text = backup_json(&mut [&d]).expect("backup");
            let at = at.index(text.len());
            let _ = parse_backup(&text[..text.floor_char_boundary(at)]);
            let mut changed = text.into_bytes();
            changed[at] = byte;
            if let Ok(changed) = String::from_utf8(changed) {
                let _ = parse_backup(&changed);
            }
        }

        /// A backup with one hostile text in one field is refused.
        #[proptest]
        fn hostile_backup_is_refused(
            #[strategy(hostile())] text: String,
            #[strategy(0_u8..3)] field: u8,
        ) {
            let mut d = device();
            match field {
                0 => d.name = text,
                1 => {
                    d.key = device_key(&text);
                    d.id = text;
                }
                _ => d.known_ids[0] = text,
            }
            let backup = backup_json(&mut [&d]).expect("backup");
            prop_assert!(parse_backup(&backup).is_none());
        }

        /// Each text field at its limit is read. One character more, or a character that
        /// breaks a line, is refused. The same holds for the number of `known_ids`.
        #[test]
        fn backup_text_limits() {
            /// `device()` with `text` in the field with the number `field`.
            fn with(field: u8, text: String) -> DeviceConfig {
                let mut d = device();
                match field {
                    0 => d.name = text,
                    1 => {
                        d.key = device_key(&text);
                        d.id = text;
                    }
                    _ => d.known_ids = vec![text],
                }
                d
            }
            let read = |d: &DeviceConfig| parse_backup(&backup_json(&mut [d]).expect("backup"));
            for field in 0..3 {
                for valid in [String::new(), "\u{e5}".repeat(BACKUP_TEXT_CHARS)] {
                    let d = with(field, valid);
                    assert_eq!(Some(vec![d.clone()]), read(&d), "field {field}");
                }
                for bad in ["\u{e5}".repeat(BACKUP_TEXT_CHARS + 1), "a\nb".into()] {
                    assert_eq!(None, read(&with(field, bad)), "field {field}");
                }
            }
            let mut d = device();
            d.known_ids = vec![String::new(); BACKUP_KNOWN_IDS];
            assert_eq!(Some(vec![d.clone()]), read(&d));
            d.known_ids.push(String::new());
            assert_eq!(None, read(&d));
        }

        /// A backup with another version, no devices, a wrong key, a field that is not known or
        /// a key twice is refused.
        #[test]
        fn bad_backup_is_refused() {
            let d = device();
            let text = backup_json(&mut [&d]).expect("backup");
            let good: serde_json::Value = serde_json::from_str(&text).expect("json");
            for fault in 0..6 {
                let mut v = good.clone();
                match fault {
                    0 => v["version"] = u8::MAX.into(),
                    1 => v["devices"] = serde_json::json!([]),
                    2 => v["devices"][0]["key"] = "000000000000".into(),
                    3 => v["devices"][0]["other"] = true.into(),
                    4 => v["other"] = true.into(),
                    _ => {
                        let first = v["devices"][0].clone();
                        v["devices"].as_array_mut().expect("list").push(first);
                    }
                }
                assert!(parse_backup(&v.to_string()).is_none(), "fault {fault}");
            }
        }
    }
}
