// Copyright (c) 2026 Henrik Widlund
// Copyright (c) 2023 Unfolded Circle ApS, Markus Zehnder <markus.z@unfoldedcircle.com>
// SPDX-License-Identifier: MPL-2.0

//! The setup of the driver on the standard setup flow of `ucr-integration`: discovery, pairing,
//! the options of the Apple TVs and the driver settings.
//!
//! The library flow ([`DeviceSetupFlow`]) shows the menu, the search page, the choice of the
//! found Apple TVs, the choice of a configured device and the backup page, and stores the
//! devices in the [`DeviceStore`]. [`AppleTvSetup`] finds and pairs Apple TVs through a
//! [`Network`], shows the options of a new Apple TV with the driver settings after the pairing,
//! and runs the own actions of the menu. It changes the driver settings through a
//! [`ManagerHost`]. The library runs one setup at a time and ends a setup that takes longer than
//! `UC_SETUP_TIMEOUT`, if it is set.

mod pages;

use crate::config_store::{DeviceConfig, DriverSettings, SiriMode, device_key};
use crate::device::{discovery, pairing_not_valid};
use crate::driver::manager::ManagerHost;
use crate::errors::NOT_SENT;
use log::{info, warn};
use ratv::discovery::{Address, Device};
use ratv::{Credentials, Endpoints, PairOptions, PinPrompt};
use std::net::IpAddr;
use std::sync::{Arc, Mutex, PoisonError};
use tracing::Instrument;
use ucr_integration::config::DeviceStore;
use ucr_integration::i18n::{Catalog, CatalogError};
use ucr_integration::setup::{
    Candidate, Confirmation, DeviceSetup, DeviceSetupFlow, Field, Form, InputValues, MenuAction,
    Search, SettingsContext, SetupContext, SetupError, SetupErrorKind, SetupFlow, SetupUi,
};

/// The texts of the driver for the library pages, in English.
const TEXTS: &str = include_str!("../../locales/en_US.json");

/// The settings page of a new Apple TV, after the pairing.
const DEVICE_PAGE: &str = "device";
/// The own actions of the menu.
const CONFIGURE_DEVICE: &str = "configure_device";
const PAIR: &str = "pair";
const DRIVER_SETTINGS: &str = "driver_settings";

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

/// An Apple TV that the user can choose, for [`DeviceSetup::pair`].
#[derive(Debug)]
pub struct Choice {
    found: Found,
    /// The key of the configured device of the Apple TV, or the key of a new device.
    key: String,
    /// The user entered the address on the search page.
    typed: bool,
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

/// The values of the options page of a configured device.
#[derive(Debug)]
pub struct DeviceOptions {
    /// Id of the chosen Apple TV on the network. Empty or unknown: keep the identifiers.
    pub(crate) device: String,
    /// The typed IP address. `None` ends a manual address.
    pub(crate) address: Option<IpAddr>,
    /// `None`: keep the volume option.
    pub(crate) global_volume: Option<bool>,
    /// `None`: keep the Siri mode.
    pub(crate) siri_mode: Option<SiriMode>,
}

impl DeviceOptions {
    /// `address`: the parsed address field.
    fn read(values: &InputValues, address: Option<IpAddr>) -> Self {
        Self {
            device: values.get("device").unwrap_or_default().to_owned(),
            address,
            global_volume: values.get("global_volume").map(|v| v == "true"),
            siri_mode: read_siri_mode(values),
        }
    }
}

/// Apply the options page to the configuration of a device, and log a new link. An empty or
/// missing address ends a manual address: the page always has the field.
fn configure(cfg: &mut DeviceConfig, found: &[Found], options: &DeviceOptions) {
    if let Some(on) = options.global_volume {
        cfg.global_volume = on;
    }
    if let Some(mode) = options.siri_mode {
        cfg.siri_mode = mode;
    }
    cfg.manual_address = options.address.is_some();
    if options.address.is_some() {
        cfg.address = options.address;
    }
    // The identifiers can all change, for example after a tvOS update. Link to the chosen device.
    if let Some(f) = found.iter().find(|f| f.id == options.device) {
        if !cfg.matches_any(f.ids()) {
            info!("[{}] linked to {} ({:?})", cfg.name, f.name, f.known_ids);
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
        if cfg.pairing_id == found.id {
            return Some(cfg);
        }
        if first.is_none_or(|f: &DeviceConfig| cfg.key < f.key) && cfg.matches_any(found.ids()) {
            first = Some(cfg);
        }
    }
    first
}

/// The configuration of a new pairing, with the identifiers, address and credentials of `found`.
/// `existing`, the configuration of the same device, keeps its key, pairing id, name and Siri
/// mode. The callers keep its volume option (`pair` and `pair_again`) and its manual address
/// (`pair_again`; `pair` sets it only for a typed address).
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
            pairing_id: found.id,
            name: found.name,
            known_ids: found.known_ids,
            address: found.address,
            manual_address,
            credentials,
            global_volume,
            siri_mode: SiriMode::default(),
        },
    }
}

/// `cfg` if it passes [`DeviceConfig::check`]: a device that fails it cannot be read again.
fn checked(cfg: DeviceConfig) -> Result<DeviceConfig, SetupError> {
    match cfg.check() {
        Ok(()) => Ok(cfg),
        Err(e) => {
            warn!("[{:?}] cannot be stored: {e}", cfg.name);
            Err(SetupErrorKind::Other.into())
        }
    }
}

/// The setup flow of the driver: the library flow with [`AppleTvSetup`]. The driver settings of
/// the device page take effect only when the setup ends without an error, after the device
/// was stored.
pub struct AppleTvFlow<N: Network = Ratv> {
    flow: DeviceSetupFlow<AppleTvSetup<N>>,
    host: ManagerHost,
    pending: Arc<Mutex<Option<DriverSettings>>>,
}

impl<N: Network> AppleTvFlow<N> {
    /// The setup flow of the driver, with its texts.
    ///
    /// # Errors
    ///
    /// The texts of the driver cannot be read.
    pub fn new(
        host: ManagerHost,
        network: N,
        store: DeviceStore<DeviceConfig>,
    ) -> Result<Self, CatalogError> {
        let texts = Catalog::builder().language("en_US", TEXTS).build()?;
        let pending = Arc::<Mutex<Option<DriverSettings>>>::default();
        let setup = AppleTvSetup {
            host: host.clone(),
            network,
            store: store.clone(),
            pending: pending.clone(),
        };
        Ok(Self {
            flow: DeviceSetupFlow::new(setup, store).with_texts(&texts),
            host,
            pending,
        })
    }

    fn take_pending(&self) -> Option<DriverSettings> {
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }
}

impl<N: Network> SetupFlow for AppleTvFlow<N> {
    async fn run(&self, ctx: SetupContext) -> Result<(), SetupError> {
        self.take_pending();
        let result = self.flow.run(ctx).await;
        if let Some(settings) = self.take_pending()
            && result.is_ok()
        {
            self.host.change_settings(settings).await;
        }
        result
    }

    fn first_page_fields(&self) -> Vec<Field> {
        self.flow.first_page_fields()
    }
}

/// The settings of a page with the debug log field. A missing value keeps the setting.
fn page_settings(values: &InputValues, current: DriverSettings) -> DriverSettings {
    DriverSettings {
        debug_log: parse_bool(values.get("debug_log"), current.debug_log),
    }
}

/// The Siri mode of a page. `None` for a missing or unknown value.
fn read_siri_mode(values: &InputValues) -> Option<SiriMode> {
    values.get("siri_mode").and_then(|id| id.parse().ok())
}

/// Read the optional IP address of a setup page. The error text does not contain the input.
fn parse_address(value: Option<&str>) -> Result<Option<IpAddr>, &'static str> {
    match value.map(str::trim) {
        None | Some("") => Ok(None),
        Some(v) => v.parse().map(Some).map_err(|_| "Invalid IP address"),
    }
}

/// [`parse_address`] with the error of the library, which shows the page again.
fn read_address(value: Option<&str>) -> Result<Option<IpAddr>, SetupError> {
    parse_address(value).map_err(|message| {
        info!("invalid setup input: {message}");
        SetupError::invalid_input(message)
    })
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
    if e.is_not_reading() {
        warn!("pairing failed: {NOT_SENT} ({e})");
    } else {
        warn!("pairing failed: {e}");
    }
    setup_error(e).into()
}

fn discovery_failed(e: &ratv::Error) -> SetupError {
    warn!("discovery failed: {e}");
    SetupErrorKind::Other.into()
}

/// The Apple TV part of the setup flow. See the module documentation.
///
/// The library stores what [`DeviceSetup::pair`] and [`DeviceSetup::action`] return after they
/// returned. The running driver can store values that it found on the network meanwhile: so
/// they read the device from the store again right before they return, and change only what the
/// user chose. [`DeviceSetup::apply_settings`] keeps a name that was found while the device page
/// was shown. A value that is stored between that read and the store of the library is undone
/// until the device finds it again.
pub struct AppleTvSetup<N = Ratv> {
    host: ManagerHost,
    network: N,
    store: DeviceStore<DeviceConfig>,
    /// The driver settings of the device page, for [`AppleTvFlow`].
    pending: Arc<Mutex<Option<DriverSettings>>>,
}

impl<N: Network> AppleTvSetup<N> {
    /// The values of the device page.
    fn device_page(
        &self,
        mut cfg: DeviceConfig,
        input: &InputValues,
    ) -> Result<DeviceConfig, SetupError> {
        let typed = input.get("address");
        let address = read_address(typed)?;
        if typed.is_some() {
            cfg.manual_address = address.is_some();
            if address.is_some() {
                cfg.address = address;
            }
        }
        cfg.global_volume = parse_bool(input.get("global_volume"), cfg.global_volume);
        if let Some(mode) = read_siri_mode(input) {
            cfg.siri_mode = mode;
        }
        // A name that the device found while the page was shown stays.
        if let Some(stored) = self.store.get(&cfg.key)
            && stored.pairing_id == cfg.pairing_id
        {
            cfg.name = stored.name;
        }
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        let current = pending.unwrap_or_else(|| self.host.settings());
        *pending = Some(page_settings(input, current));
        Ok(cfg)
    }

    /// Start the pairing, ask for the PIN and end the pairing. The pairing ends when the
    /// returned future is dropped, for example when the setup is aborted.
    async fn pair_with(&self, ui: &mut SetupUi, found: &Found) -> Result<Credentials, SetupError> {
        let endpoints = &found.endpoints;
        let at = endpoints.companion.or(endpoints.airplay);
        info!("pairing with {} ({}) at {at:?}", found.name, found.model);
        let prompt = self
            .network
            .pair(found)
            .instrument(setup_span())
            .await
            .map_err(|e| pairing_failed(&e))?;
        let mut values = ui.ask(pages::pin(&found.name)).await?;
        let pin = loop {
            let pin = values.get("pin").map_or("", str::trim);
            match pin_error(pin) {
                None => break pin.to_owned(),
                Some(message) => {
                    info!("invalid setup input: {message}");
                    values = ui.ask_again(message).await?;
                }
            }
        };
        let credentials = self
            .network
            .finish(prompt, &pin)
            .instrument(setup_span())
            .await
            .map_err(|e| pairing_failed(&e))?;
        info!("paired with {}", found.name);
        Ok(credentials)
    }

    /// Find a configured device and pair it again. It keeps its options, see `paired_config`.
    async fn pair_again(
        &self,
        ui: &mut SetupUi,
        cfg: DeviceConfig,
    ) -> Result<DeviceConfig, SetupError> {
        let mut found = self
            .network
            .find(&cfg)
            .instrument(setup_span())
            .await
            .map_err(|e| discovery_failed(&e))?
            .ok_or(SetupErrorKind::NotFound)?;
        // Keep the id from the first pairing.
        found.id.clone_from(&cfg.pairing_id);
        found.name.clone_from(&cfg.name);
        let credentials = self.pair_with(ui, &found).await?;
        // A device that is gone meanwhile is added again, with its old key and name: the new
        // pairing is kept. `configure_device` has nothing to keep and fails instead.
        let cfg = self.store.get(&cfg.key).unwrap_or(cfg);
        let (global_volume, manual_address) = (cfg.global_volume, cfg.manual_address);
        checked(paired_config(
            Some(cfg),
            credentials,
            found,
            global_volume,
            manual_address,
        ))
    }

    /// Scan the network, then show the options of a configured device.
    async fn configure_device(
        &self,
        ui: &mut SetupUi,
        cfg: DeviceConfig,
    ) -> Result<DeviceConfig, SetupError> {
        let page = Confirmation::new("Searching for Apple TV devices").id("scan");
        let scan = self.network.scan(None).instrument(setup_span());
        // After a failed scan, the page shows no found device.
        let mut found = ui
            .wait_for(page, scan)
            .await?
            .map_err(|e| discovery_failed(&e))
            .unwrap_or_default();
        let devices = self.store.all();
        // The device itself, and devices that are not configured.
        found.retain(|f| {
            cfg.matches_any(f.ids()) || !devices.iter().any(|c| c.matches_any(f.ids()))
        });
        let mut values = ui.ask(pages::configure(&cfg, &found)).await?;
        let address = loop {
            match parse_address(values.get("address")) {
                Ok(address) => break address,
                Err(message) => {
                    info!("invalid setup input: {message}");
                    values = ui.ask_again(message).await?;
                }
            }
        };
        let options = DeviceOptions::read(&values, address);
        // The device can have changed while the page was shown.
        let mut cfg = self.store.get(&cfg.key).ok_or(SetupErrorKind::NotFound)?;
        configure(&mut cfg, &found, &options);
        checked(cfg)
    }

    /// Show the driver settings and use the new values.
    async fn driver_settings(&self, ui: &mut SetupUi) -> Result<(), SetupError> {
        let current = self.host.settings();
        let values = ui.ask(pages::settings(current)).await?;
        self.host
            .change_settings(page_settings(&values, current))
            .await;
        Ok(())
    }
}

impl<N: Network> DeviceSetup for AppleTvSetup<N> {
    type Device = DeviceConfig;
    type Found = Choice;
    const SETTINGS_PAGES: &'static [&'static str] = &[DEVICE_PAGE];

    /// Scan the network, or the typed address first. A found Apple TV that is configured has
    /// the key of its configured device, so that the library leaves it out when the user adds
    /// a device.
    async fn discover(&self, search: &Search) -> Result<Vec<Candidate<Choice>>, SetupError> {
        let address = read_address(search.address())?;
        info!("discovering Apple TV devices, address: {address:?}");
        let found = self
            .network
            .scan(address)
            .instrument(setup_span())
            .await
            .map_err(|e| discovery_failed(&e))?;
        let devices = self.store.all();
        let candidate = |found: Found| {
            let key = matching_config(devices.iter(), &found)
                .map_or_else(|| device_key(&found.id), |c| c.key.clone());
            let label = pages::device_label(&found);
            let choice = Choice {
                found,
                key: key.clone(),
                typed: address.is_some(),
            };
            Candidate::new(key, label, choice)
        };
        Ok(found.into_iter().map(candidate).collect())
    }

    /// Pair the chosen Apple TV. A configured device of the same Apple TV keeps its options, see
    /// `paired_config`.
    async fn pair(&self, ui: &mut SetupUi, choice: Choice) -> Result<DeviceConfig, SetupError> {
        let Choice { found, key, typed } = choice;
        let credentials = self.pair_with(ui, &found).await?;
        // The device can have changed while the PIN page was shown.
        let existing = self.store.get(&key);
        let global_volume = existing.as_ref().is_none_or(|c| c.global_volume);
        checked(paired_config(
            existing,
            credentials,
            found,
            global_volume,
            typed,
        ))
    }

    /// The options of a new Apple TV and the driver settings, after the pairing. A configured
    /// device has none: the own action [`CONFIGURE_DEVICE`] scans the network first.
    fn settings_form(&self, page: &str, cfg: &DeviceConfig, ctx: &SettingsContext) -> Option<Form> {
        (page == DEVICE_PAGE && ctx.is_new()).then(|| pages::device(cfg, self.host.settings()))
    }

    /// A missing field keeps its value. The driver settings take effect when the setup ends,
    /// see [`AppleTvFlow`].
    fn apply_settings(
        &self,
        page: &str,
        cfg: DeviceConfig,
        input: &InputValues,
    ) -> impl Future<Output = Result<DeviceConfig, SetupError>> + Send {
        std::future::ready(if page == DEVICE_PAGE {
            self.device_page(cfg, input)
        } else {
            Ok(cfg)
        })
    }

    fn menu_actions(&self) -> Vec<MenuAction> {
        vec![
            MenuAction::for_device(CONFIGURE_DEVICE, "Configure"),
            MenuAction::for_device(PAIR, "Pair a device again"),
            MenuAction::new(DRIVER_SETTINGS, "Driver settings"),
        ]
    }

    async fn action(
        &self,
        ui: &mut SetupUi,
        action: &str,
        device: Option<DeviceConfig>,
    ) -> Result<Option<DeviceConfig>, SetupError> {
        match (action, device) {
            (CONFIGURE_DEVICE, Some(cfg)) => self.configure_device(ui, cfg).await.map(Some),
            (PAIR, Some(cfg)) => self.pair_again(ui, cfg).await.map(Some),
            (DRIVER_SETTINGS, _) => self.driver_settings(ui).await.map(|()| None),
            _ => Err(SetupError::not_supported()),
        }
    }
}

#[cfg(test)]
mod tests;
