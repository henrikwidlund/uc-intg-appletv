// Copyright (c) 2026 Henrik Widlund
// Copyright (c) 2023 Unfolded Circle ApS, Markus Zehnder <markus.z@unfoldedcircle.com>
// SPDX-License-Identifier: MPL-2.0

//! The setup flow of the driver on `ucr-integration`: discovery, pairing, backup, restore and the
//! settings.
//!
//! [`AppleTvSetup`] runs the pages one after the other on a [`SetupContext`]. It reads and
//! changes the devices and settings of the driver through a [`SetupHost`], and finds and pairs
//! Apple TVs through a [`Network`]. The library runs one flow at a time and ends a flow that
//! takes longer than the setup timeout.

mod pages;

use crate::config_store::{
    DeviceConfig, DriverSettings, SiriMode, backup_json, device_key, parse_backup,
};
use crate::device::{discovery, pairing_not_valid};
use crate::errors::NOT_SENT;
use log::{error, info, warn};
use ratv::discovery::{Address, Device};
use ratv::{Credentials, Endpoints, PairOptions, PinPrompt};
use std::io;
use std::net::IpAddr;
use std::sync::Arc;
use tracing::Instrument;
use ucr_integration::setup::{
    Form, InputValues, SetupContext, SetupError, SetupErrorKind, SetupFlow,
};

/// The configured devices and the settings of the driver, as the setup flow reads them.
#[derive(Debug, Clone)]
pub struct HostState {
    /// The configured devices in [`DeviceConfig::cmp_list_order`].
    pub devices: Vec<DeviceConfig>,
    pub settings: DriverSettings,
}

/// The part of the driver that keeps the devices and the settings. The setup flow reads and
/// changes them only through this trait.
pub trait SetupHost: Send + Sync + 'static {
    /// The configured devices and the settings.
    fn state(&self) -> impl Future<Output = HostState> + Send;

    /// Use the new settings and save them. Only a changed value has an effect: a new debug log
    /// setting changes the log filter, a new Siri mode goes to the devices. A failed save is only
    /// logged.
    fn change_settings(&self, settings: DriverSettings) -> impl Future<Output = ()> + Send;

    /// Write the list that [`DeviceChange::saved_list`] gives for the devices in memory, then
    /// change the devices in memory to match it, and queue one more save of them: a device can
    /// have queued an older list during the write. On an error nothing changes. A library
    /// error after the write is only logged, and the devices in memory are then saved as they
    /// are. When the driver stops, the written list stays for the next start, unless a device
    /// queued an older list during the write.
    ///
    /// The setup flow calls it on a task of its own: it runs to its end also when the setup is
    /// aborted during the write, so that memory and disk stay the same. So two calls can run at
    /// the same time: the task of an aborted setup can still run when the next setup saves.
    /// Connect the changed devices here: the flow can end with the abort before the write ends.
    fn save_then_apply(
        &self,
        change: DeviceChange,
    ) -> impl Future<Output = Result<(), SaveError>> + Send;
}

/// Why [`SetupHost::save_then_apply`] changed nothing.
#[derive(Debug)]
pub enum SaveError {
    /// The device of a [`DeviceChange::Remove`] or [`DeviceChange::Configure`] is not
    /// configured.
    UnknownDevice,
    /// The write of the configuration failed, or the driver stops.
    Write(io::Error),
}

/// A change of the configured devices.
#[derive(Debug)]
pub enum DeviceChange {
    /// Remove the device with this key.
    Remove { key: String },
    /// Replace all devices with the devices of a backup. They start with empty caches.
    Restore(Vec<DeviceConfig>),
    /// A new pairing: update the device with the key of `cfg`, or add it. A new device starts
    /// with an empty cache. With `replace_all`, remove all other devices.
    Paired {
        cfg: DeviceConfig,
        replace_all: bool,
    },
    /// The options page of a configured device. `cfg` has the options of the page. After the
    /// write, apply them again with [`DeviceChange::configure_again`]: the device can have
    /// changed its address or ids meanwhile.
    Configure {
        cfg: DeviceConfig,
        found: Vec<Found>,
        options: DeviceOptions,
    },
}

impl DeviceChange {
    /// The device list to write, from the configured `devices`. `None` for a
    /// [`DeviceChange::Remove`] or [`DeviceChange::Configure`] of a device that is not in
    /// `devices`.
    pub fn saved_list<'a>(
        &'a self,
        devices: impl IntoIterator<Item = &'a DeviceConfig>,
    ) -> Option<Vec<&'a DeviceConfig>> {
        let devices = devices.into_iter();
        match self {
            Self::Remove { key } => {
                let mut known = false;
                let list = devices
                    .filter(|c| {
                        let hit = c.key == *key;
                        known |= hit;
                        !hit
                    })
                    .collect();
                known.then_some(list)
            }
            Self::Restore(list) => Some(list.iter().collect()),
            Self::Paired { cfg, replace_all } => {
                let mut list: Vec<&DeviceConfig> = if *replace_all {
                    Vec::with_capacity(1)
                } else {
                    devices.filter(|c| c.key != cfg.key).collect()
                };
                list.push(cfg);
                Some(list)
            }
            Self::Configure { cfg, .. } => {
                let mut known = false;
                let list = devices
                    .map(|c| {
                        if c.key == cfg.key {
                            known = true;
                            cfg
                        } else {
                            c
                        }
                    })
                    .collect();
                known.then_some(list)
            }
        }
    }

    /// Apply the options page of a [`DeviceChange::Configure`] to `cfg`, the device in memory
    /// after the write, and log a new link. Other changes do nothing.
    pub fn configure_again(&self, cfg: &mut DeviceConfig) {
        if let Self::Configure { found, options, .. } = self {
            configure(cfg, found, options, true);
        }
    }
}

/// Finds and pairs Apple TVs. [`Ratv`] does it on the network. Only this module and its tests
/// can build a [`Found`].
pub trait Network: Send + Sync + 'static {
    /// A started pairing: the Apple TV shows a PIN.
    type Prompt: Send;

    /// Scan for Apple TVs. With an address, that host is asked first. A found device stores the
    /// typed IPv4 address when it has it, see [`stored_address`].
    fn scan(
        &self,
        address: Option<IpAddr>,
    ) -> impl Future<Output = Result<Vec<Found>, ratv::Error>> + Send;

    /// Find a configured Apple TV to pair it again. The result has the address of `cfg` if the
    /// user entered it and the device still has it.
    fn find(
        &self,
        cfg: &DeviceConfig,
    ) -> impl Future<Output = Result<Option<Found>, ratv::Error>> + Send;

    /// Start the pairing.
    fn pair(&self, found: &Found)
    -> impl Future<Output = Result<Self::Prompt, ratv::Error>> + Send;

    /// Send the PIN and end the pairing.
    fn finish(
        &self,
        prompt: Self::Prompt,
        pin: &str,
    ) -> impl Future<Output = Result<Credentials, ratv::Error>> + Send;
}

/// The [`Network`] of ratv.
#[derive(Debug, Clone)]
pub struct Ratv {
    /// The name that the Apple TV shows for the pairing.
    pub client_name: String,
}

impl Network for Ratv {
    type Prompt = PinPrompt;

    async fn scan(&self, address: Option<IpAddr>) -> Result<Vec<Found>, ratv::Error> {
        let devices = discovery::scan_apple_tvs(address).await?;
        Ok(devices
            .iter()
            .filter_map(|d| Found::new(d, address))
            .collect())
    }

    async fn find(&self, cfg: &DeviceConfig) -> Result<Option<Found>, ratv::Error> {
        Ok(discovery::find(cfg)
            .await?
            .and_then(|device| Found::again(cfg, &device)))
    }

    async fn pair(&self, found: &Found) -> Result<PinPrompt, ratv::Error> {
        let mut options = PairOptions::default();
        options.name.clone_from(&self.client_name);
        ratv::pair(&found.endpoints, &options).await
    }

    async fn finish(&self, prompt: PinPrompt, pin: &str) -> Result<Credentials, ratv::Error> {
        prompt.finish(pin).await
    }
}

/// Apple TV found in the setup flow.
#[derive(Debug, Clone)]
pub struct Found {
    id: String,
    name: String,
    model: String,
    address: Option<IpAddr>,
    endpoints: Endpoints,
    known_ids: Vec<String>,
}

impl Found {
    /// `typed`: the IP address that the user entered for the discovery.
    fn new(device: &Device, typed: Option<IpAddr>) -> Option<Self> {
        Some(Self {
            id: device.identifier()?.to_string(),
            name: device.name().to_string(),
            model: device.model().unwrap_or_default().to_string(),
            address: stored_address(&device.addresses, typed),
            endpoints: Endpoints::from(device),
            known_ids: device.identifiers().map(str::to_string).collect(),
        })
    }

    /// A configured device found again, see [`Network::find`].
    fn again(cfg: &DeviceConfig, device: &Device) -> Option<Self> {
        let mut found = Self::new(device, None)?;
        found.address = again_address(cfg, &device.addresses, found.address);
        Some(found)
    }

    fn ids(&self) -> impl Iterator<Item = &str> {
        self.known_ids.iter().map(String::as_str)
    }
}

/// The address to store for a found device: `typed` if it is IPv4 and the device has it, else
/// the address from [`discovery::pick_address`]. A stored IPv6 address makes each connect
/// slower, because the scan cannot send to IPv6. So a typed IPv6 address is stored only when it
/// is the picked address. `None` for a device with only link-local IPv6 addresses.
fn stored_address(addresses: &[Address], typed: Option<IpAddr>) -> Option<IpAddr> {
    typed
        .filter(|t| t.is_ipv4() && addresses.iter().any(|a| a.ip == *t))
        .or_else(|| discovery::pick_address(addresses))
}

/// The address to store for a configured device that is paired again: the address that the
/// user entered if the device still has it, else `picked`, see [`stored_address`].
fn again_address(
    cfg: &DeviceConfig,
    addresses: &[Address],
    picked: Option<IpAddr>,
) -> Option<IpAddr> {
    match cfg.address {
        Some(a) if cfg.manual_address && addresses.iter().any(|f| f.ip == a) => Some(a),
        _ => picked,
    }
}

/// Action of the configuration page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConfigAction {
    Settings,
    Add,
    Remove,
    Configure,
    Pair,
    Backup,
    Restore,
    Reset,
}

impl ConfigAction {
    const ALL: [Self; 8] = [
        Self::Settings,
        Self::Add,
        Self::Remove,
        Self::Configure,
        Self::Pair,
        Self::Backup,
        Self::Restore,
        Self::Reset,
    ];

    /// Id in the setup page.
    const fn id(self) -> &'static str {
        match self {
            Self::Settings => "settings",
            Self::Add => "add",
            Self::Remove => "remove",
            Self::Configure => "configure",
            Self::Pair => "pair",
            Self::Backup => "backup",
            Self::Restore => "restore",
            Self::Reset => "reset",
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Settings => "Save settings",
            Self::Add => "Add a new device",
            Self::Remove => "Delete selected device",
            Self::Configure => "Configure selected device",
            Self::Pair => "Pair selected device again",
            Self::Backup => "Backup configuration",
            Self::Restore => "Restore configuration from backup",
            Self::Reset => "Reset configuration and reconfigure",
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.id() == id)
    }
}

/// Read the action of the configuration page, and check that it has a device if it needs one.
/// `has_device`: the chosen device is configured. `any_device`: a device is configured.
/// The error text does not contain the input.
fn check_config_action(
    action: &str,
    has_device: bool,
    any_device: bool,
) -> Result<ConfigAction, &'static str> {
    let action = ConfigAction::from_id(action).ok_or("Unknown action")?;
    match action {
        ConfigAction::Remove | ConfigAction::Configure | ConfigAction::Pair if !has_device => {
            Err("Unknown device")
        }
        ConfigAction::Backup if !any_device => Err("Nothing to back up"),
        _ => Ok(action),
    }
}

/// Shown for invalid restore data. It must not contain the data.
const RESTORE_FAILED: &str = "Restore failed or invalid backup data. Please try again.";

/// Read access to the values of a setup page.
trait Values {
    fn value(&self, id: &str) -> Option<&str>;
}

impl Values for InputValues {
    fn value(&self, id: &str) -> Option<&str> {
        self.get(id)
    }
}

/// The values of the options page of a configured device.
#[derive(Debug)]
pub struct DeviceOptions {
    /// Id of the chosen Apple TV on the network. Empty or unknown: keep the identifiers.
    device: String,
    /// The typed IP address. `None` ends a manual address.
    address: Option<IpAddr>,
    /// `None`: keep the volume option.
    global_volume: Option<bool>,
}

impl DeviceOptions {
    /// The options of a page with these values.
    #[cfg(test)]
    pub(crate) const fn of(
        device: String,
        address: Option<IpAddr>,
        global_volume: Option<bool>,
    ) -> Self {
        Self {
            device,
            address,
            global_volume,
        }
    }

    /// `address`: the parsed address field.
    fn read(values: &impl Values, address: Option<IpAddr>) -> Self {
        Self {
            device: values.value("device").unwrap_or_default().to_owned(),
            address,
            global_volume: values.value("global_volume").map(|v| v == "true"),
        }
    }
}

/// Apply the options page to the configuration of a device. `log` logs a new link.
fn configure(cfg: &mut DeviceConfig, found: &[Found], options: &DeviceOptions, log: bool) {
    if let Some(on) = options.global_volume {
        cfg.global_volume = on;
    }
    cfg.manual_address = options.address.is_some();
    if options.address.is_some() {
        cfg.address = options.address;
    }
    // The identifiers can all change, for example after a tvOS update. Link to the chosen device.
    if let Some(f) = found.iter().find(|f| f.id == options.device) {
        if !cfg.matches(f.ids()) {
            if log {
                info!("[{}] linked to {} ({:?})", cfg.name, f.name, f.known_ids);
            }
            cfg.known_ids.clone_from(&f.known_ids);
        }
        // Without a manual address, use the address of the found device.
        if !cfg.manual_address && f.address.is_some() {
            cfg.address = f.address;
        }
    }
}

/// The configuration that belongs to `found`. A match of the pairing id comes first, then the
/// match with the smallest key.
fn matching_config<'a>(
    configs: impl Iterator<Item = &'a DeviceConfig>,
    found: &Found,
) -> Option<&'a DeviceConfig> {
    let mut first = None;
    for cfg in configs {
        if cfg.id == found.id {
            return Some(cfg);
        }
        if first.is_none_or(|f: &DeviceConfig| cfg.key < f.key) && cfg.matches(found.ids()) {
            first = Some(cfg);
        }
    }
    first
}

/// The configuration of a new pairing. `existing`: the configuration of the same device, which
/// keeps its key, id and name.
fn paired_config(
    existing: Option<DeviceConfig>,
    credentials: Credentials,
    found: Found,
    global_volume: bool,
    manual_address: bool,
) -> DeviceConfig {
    match existing {
        Some(mut cfg) => {
            cfg.credentials = credentials;
            cfg.known_ids = found.known_ids;
            cfg.address = found.address;
            cfg.manual_address = manual_address;
            cfg.global_volume = global_volume;
            cfg
        }
        None => DeviceConfig {
            key: device_key(&found.id),
            id: found.id,
            name: found.name,
            known_ids: found.known_ids,
            address: found.address,
            manual_address,
            credentials,
            global_volume,
        },
    }
}

/// The settings of a page with the debug log and Siri mode fields. A missing value, or an
/// unknown Siri mode, keeps the setting.
fn page_settings(values: &impl Values, current: DriverSettings) -> DriverSettings {
    DriverSettings {
        debug_log: parse_bool(values.value("debug_log"), current.debug_log),
        siri_mode: values
            .value("siri_mode")
            .and_then(SiriMode::from_id)
            .unwrap_or(current.siri_mode),
    }
}

/// Read the optional IP address of a setup page. The error text does not contain the input.
fn parse_address(value: Option<&str>) -> Result<Option<IpAddr>, &'static str> {
    match value.map(str::trim) {
        None | Some("") => Ok(None),
        Some(v) => v.parse().map(Some).map_err(|_| "Invalid IP address"),
    }
}

/// Error text for a PIN that ratv refuses without a send. The error text does not contain the
/// input.
fn pin_error(pin: &str) -> Option<&'static str> {
    if pin.is_empty() {
        Some("Missing PIN")
    } else if !pin.bytes().all(|b| b.is_ascii_digit()) {
        Some("The PIN must have only digits")
    } else {
        None
    }
}

/// Only `true` is true. A missing value gives `default`.
fn parse_bool(value: Option<&str>, default: bool) -> bool {
    value.map_or(default, |v| v == "true")
}

/// Log span of the network work of the setup. Debug level: it costs very little while debug
/// logs are off.
fn setup_span() -> tracing::Span {
    tracing::debug_span!("setup")
}

fn log_pairing_failure(e: &ratv::Error) {
    if e.is_not_reading() {
        warn!("pairing failed: {NOT_SENT} ({e})");
    } else {
        warn!("pairing failed: {e}");
    }
}

fn setup_error(e: &ratv::Error) -> SetupErrorKind {
    match e {
        e if pairing_not_valid(e) => SetupErrorKind::AuthorizationError,
        ratv::Error::PairingStep { source, .. } => setup_error(source),
        ratv::Error::Hap(_) => SetupErrorKind::AuthorizationError,
        ratv::Error::Timeout | ratv::Error::NoAnswer(_) => SetupErrorKind::Timeout,
        // Not sent: like the `ServiceUnavailable` of a command, which has no setup error code.
        e if e.is_not_reading() => SetupErrorKind::Other,
        ratv::Error::Io(_) | ratv::Error::NoEndpoints => SetupErrorKind::ConnectionRefused,
        _ => SetupErrorKind::Other,
    }
}

fn pairing_failed(e: &ratv::Error) -> SetupError {
    log_pairing_failure(e);
    setup_error(e).into()
}

/// Runs `work` until it ends or the setup is aborted. The abort drops `work`.
async fn or_abort<F: Future>(ctx: &SetupContext, work: F) -> Result<F::Output, SetupError> {
    tokio::select! {
        biased;
        () = ctx.aborted() => Err(SetupError::aborted()),
        out = work => Ok(out),
    }
}

/// What a pairing changes in the configured devices.
enum PairTarget {
    /// A new device. With `replace_all` (a first setup or a reset), the other devices are
    /// removed.
    New { replace_all: bool },
    /// The configured device with `key`, paired again.
    Again { key: String },
}

/// The setup flow of the driver. See the module documentation.
pub struct AppleTvSetup<H, N = Ratv> {
    host: Arc<H>,
    network: N,
}

impl<H: SetupHost, N: Network> AppleTvSetup<H, N> {
    pub const fn new(host: Arc<H>, network: N) -> Self {
        Self { host, network }
    }
}

impl<H: SetupHost, N: Network> SetupFlow for AppleTvSetup<H, N> {
    fn run(&self, ctx: SetupContext) -> impl Future<Output = Result<(), SetupError>> + Send {
        Flow {
            ctx,
            host: &self.host,
            network: &self.network,
        }
        .run()
    }
}

/// One run of the setup flow.
struct Flow<'a, H, N> {
    ctx: SetupContext,
    host: &'a Arc<H>,
    network: &'a N,
}

impl<H: SetupHost, N: Network> Flow<'_, H, N> {
    async fn run(mut self) -> Result<(), SetupError> {
        if self.ctx.reconfigure() {
            self.config_mode().await
        } else {
            self.first_setup().await
        }
    }

    /// Show `form` until `read` accepts the values. `read` gives the message for the user.
    async fn ask_valid<T>(
        &mut self,
        form: Form,
        mut read: impl FnMut(InputValues) -> Result<T, &'static str>,
    ) -> Result<T, SetupError> {
        let mut values = self.ctx.ask(form.clone()).await?;
        loop {
            match read(values) {
                Ok(value) => return Ok(value),
                Err(message) => {
                    info!("invalid setup input: {message}");
                    values = self.ctx.ask_again(form.clone(), message).await?;
                }
            }
        }
    }

    /// The configured device with `key`, as it is now.
    async fn device(&self, key: &str) -> Option<DeviceConfig> {
        let devices = self.host.state().await.devices;
        devices.into_iter().find(|c| c.key == key)
    }

    /// Use and save the settings of a page with the debug log and Siri mode fields.
    async fn change_settings(&self, values: &InputValues, current: DriverSettings) {
        let settings = page_settings(values, current);
        if settings != current {
            self.host.change_settings(settings).await;
        }
    }

    /// First setup: restore a backup or continue with the discovery. Both replace the
    /// configured devices, but only when they end with a write.
    async fn first_setup(&mut self) -> Result<(), SetupError> {
        let state = self.host.state().await;
        let form = pages::restore_choice(state.settings, state.devices.len());
        let values = self.ctx.ask(form).await?;
        self.change_settings(&values, state.settings).await;
        if values.checked("restore_from_backup") {
            self.restore().await
        } else {
            self.discover(true).await
        }
    }

    /// Reconfigure: a configured device and the action for it.
    async fn config_mode(&mut self) -> Result<(), SetupError> {
        let state = self.host.state().await;
        let devices = &state.devices;
        let form = pages::config_mode(devices, state.settings);
        // The input is checked first: a page that is shown again changes no settings.
        let (action, backup, values) = self
            .ask_valid(form, |values| {
                let key = values.get("choice").unwrap_or_default();
                let action = check_config_action(
                    values.get("action").unwrap_or_default(),
                    devices.iter().any(|c| c.key == key),
                    !devices.is_empty(),
                )?;
                let backup = if action == ConfigAction::Backup {
                    let mut refs: Vec<&DeviceConfig> = devices.iter().collect();
                    Some(backup_json(&mut refs).ok_or("Backup failed")?)
                } else {
                    None
                };
                Ok((action, backup, values))
            })
            .await?;
        self.change_settings(&values, state.settings).await;
        let key = values.get("choice").unwrap_or_default();
        // `check_config_action` has checked that the device of these actions was configured when
        // the page was shown. Configure and Pair read it again, Remove fails at save time.
        match action {
            ConfigAction::Settings => Ok(()),
            ConfigAction::Add => self.discover(false).await,
            ConfigAction::Remove => {
                let name = devices
                    .iter()
                    .find(|c| c.key == key)
                    .map(|c| c.name.clone());
                let key = key.to_owned();
                self.save(DeviceChange::Remove { key }).await?;
                info!("removed {}", name.unwrap_or_default());
                Ok(())
            }
            ConfigAction::Configure => match self.device(key).await {
                Some(cfg) => self.configure(cfg).await,
                None => Err(SetupErrorKind::NotFound.into()),
            },
            ConfigAction::Pair => match self.device(key).await {
                Some(cfg) => self.pair_again(cfg).await,
                None => Err(SetupErrorKind::NotFound.into()),
            },
            ConfigAction::Backup => {
                let text = backup.unwrap_or_default();
                self.ctx.ask(pages::backup(&text)).await.map(drop)
            }
            ConfigAction::Restore => self.restore().await,
            ConfigAction::Reset => {
                info!("devices are replaced when an Apple TV is paired");
                self.discover(true).await
            }
        }
    }

    /// Replace the devices with the devices of the pasted backup. Nothing of the pasted data is
    /// logged.
    async fn restore(&mut self) -> Result<(), SetupError> {
        let devices = self
            .ask_valid(pages::restore(), |values| {
                values
                    .get("restore_data")
                    .and_then(parse_backup)
                    .ok_or_else(|| {
                        warn!("invalid restore data");
                        RESTORE_FAILED
                    })
            })
            .await?;
        info!("restoring {} device(s)", devices.len());
        self.save(DeviceChange::Restore(devices)).await
    }

    /// Ask for an optional IP address, scan, and pair the chosen Apple TV. Only Apple TVs that
    /// are not configured are shown, except with `replace_all` (a first setup or a reset).
    async fn discover(&mut self, replace_all: bool) -> Result<(), SetupError> {
        let address = self
            .ask_valid(pages::discover(), |values| {
                parse_address(values.get("address"))
            })
            .await?;
        info!("discovering Apple TV devices, address: {address:?}");
        let scan = self.network.scan(address).instrument(setup_span());
        let mut found = or_abort(&self.ctx, scan).await?.map_err(|e| {
            warn!("discovery failed: {e}");
            SetupError::from(SetupErrorKind::Other)
        })?;
        if !replace_all {
            let devices = self.host.state().await.devices;
            found.retain(|f| !devices.iter().any(|c| c.matches(f.ids())));
        }
        if found.is_empty() {
            info!("no Apple TV found to add");
            return Err(SetupErrorKind::NotFound.into());
        }
        let (i, global_volume) = self
            .ask_valid(pages::choose_device(&found), |values| {
                let choice = values.get("choice").unwrap_or_default();
                let i = found
                    .iter()
                    .position(|f| f.id == choice)
                    .ok_or("Unknown device")?;
                Ok((i, parse_bool(values.get("global_volume"), true)))
            })
            .await?;
        let found = found.swap_remove(i);
        let target = PairTarget::New { replace_all };
        self.pair(found, global_volume, address.is_some(), target)
            .await
    }

    /// Find a configured device and pair it again.
    async fn pair_again(&mut self, cfg: DeviceConfig) -> Result<(), SetupError> {
        let find = self.network.find(&cfg).instrument(setup_span());
        let mut found = match or_abort(&self.ctx, find).await? {
            Ok(Some(found)) => found,
            Ok(None) => return Err(SetupErrorKind::NotFound.into()),
            Err(e) => {
                warn!("discovery failed: {e}");
                return Err(SetupErrorKind::Other.into());
            }
        };
        // Keep the id from the first pairing.
        found.id.clone_from(&cfg.id);
        found.name.clone_from(&cfg.name);
        let (global_volume, manual_address) = (cfg.global_volume, cfg.manual_address);
        let target = PairTarget::Again { key: cfg.key };
        self.pair(found, global_volume, manual_address, target)
            .await
    }

    /// Pair, ask for the PIN, then save the pairing for `target`. An aborted pairing is never
    /// saved.
    async fn pair(
        &mut self,
        found: Found,
        global_volume: bool,
        manual_address: bool,
        target: PairTarget,
    ) -> Result<(), SetupError> {
        let endpoints = found.endpoints;
        let at = endpoints.companion.or(endpoints.airplay);
        info!("pairing with {} ({}) at {at:?}", found.name, found.model);
        let pair = self.network.pair(&found).instrument(setup_span());
        let prompt = or_abort(&self.ctx, pair)
            .await?
            .map_err(|e| pairing_failed(&e))?;
        let pin = self
            .ask_valid(pages::pin(&found.name), |values| {
                let pin = values.get("pin").map_or("", str::trim);
                pin_error(pin).map_or_else(|| Ok(pin.to_owned()), Err)
            })
            .await?;
        let finish = self.network.finish(prompt, &pin).instrument(setup_span());
        let credentials = or_abort(&self.ctx, finish)
            .await?
            .map_err(|e| pairing_failed(&e))?;
        info!("paired with {}", found.name);
        let devices = self.host.state().await.devices;
        let (existing, replace_all) = match target {
            // A device that is gone is added again, with its old key and name.
            PairTarget::Again { key } => (devices.iter().find(|c| c.key == key), false),
            // A first setup or a reset keeps the key, id and name of a matching configured
            // device.
            PairTarget::New { replace_all: true } => {
                (matching_config(devices.iter(), &found), true)
            }
            PairTarget::New { replace_all: false } => (None, false),
        };
        let cfg = paired_config(
            existing.cloned(),
            credentials,
            found,
            global_volume,
            manual_address,
        );
        self.save(DeviceChange::Paired { cfg, replace_all }).await
    }

    /// Scan the network, then show the options of a configured device and save them.
    async fn configure(&mut self, cfg: DeviceConfig) -> Result<(), SetupError> {
        let scan = self.network.scan(None).instrument(setup_span());
        let mut found = or_abort(&self.ctx, scan).await?.unwrap_or_else(|e| {
            warn!("discovery failed: {e}");
            Vec::new()
        });
        let devices = self.host.state().await.devices;
        // The device itself, and devices that are not configured.
        found.retain(|f| cfg.matches(f.ids()) || !devices.iter().any(|c| c.matches(f.ids())));
        let (address, values) = self
            .ask_valid(pages::configure(&cfg, &found), |values| {
                Ok((parse_address(values.get("address"))?, values))
            })
            .await?;
        let options = DeviceOptions::read(&values, address);
        // The device can have changed while the page was shown.
        let Some(mut cfg) = self.device(&cfg.key).await else {
            return Err(SetupErrorKind::NotFound.into());
        };
        configure(&mut cfg, &found, &options, false);
        self.save(DeviceChange::Configure {
            cfg,
            found,
            options,
        })
        .await
    }

    /// Write the change and use it, on a task of its own: an abort or a drop of the flow
    /// does not stop it between the write and the change in memory.
    async fn save(&self, change: DeviceChange) -> Result<(), SetupError> {
        // An abort that came at an earlier await saves nothing. No await comes between this
        // check and the spawn.
        or_abort(&self.ctx, async {}).await?;
        let host = Arc::clone(self.host);
        // The task logs the result: it also ends after an abort.
        let write = tokio::spawn(async move {
            let result = host.save_then_apply(change).await;
            match &result {
                Ok(()) => info!("configuration saved"),
                Err(SaveError::Write(e)) => {
                    error!("error writing config.json, nothing changed: {e}");
                }
                Err(SaveError::UnknownDevice) => info!("device to save is not configured"),
            }
            result
        });
        match or_abort(&self.ctx, write).await? {
            Ok(Ok(())) => Ok(()),
            Ok(Err(SaveError::UnknownDevice)) => Err(SetupErrorKind::NotFound.into()),
            Ok(Err(SaveError::Write(_))) => Err(SetupErrorKind::Other.into()),
            Err(e) => {
                error!("saving the configuration failed: {e}");
                Err(SetupErrorKind::Other.into())
            }
        }
    }
}

#[cfg(test)]
mod tests;
