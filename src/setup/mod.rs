// Copyright (c) 2026 Henrik Widlund
// Copyright (c) 2023 Unfolded Circle ApS, Markus Zehnder <markus.z@unfoldedcircle.com>
// SPDX-License-Identifier: MPL-2.0

//! The setup of the driver on the standard setup flow of `ucr-integration`: discovery, pairing,
//! the options of the Apple TVs and the driver settings.
//!
//! The library flow ([`DeviceSetupFlow`]) shows the menu, the advanced setup page, the address
//! page, the "No device found" and "No new device found" pages, the choice of the found Apple
//! TVs, the choice of a configured device and the backup and restore pages, and stores the
//! devices in the [`DeviceStore`]. [`AppleTvSetup`] finds and pairs Apple TVs through a
//! [`Network`], shows the options of a new Apple TV after the pairing, and runs the own actions
//! of the menu. It changes the driver settings through a [`ManagerHost`]. The library runs one
//! setup at a time and ends a setup that takes longer than `UC_SETUP_TIMEOUT`, if it is set.

mod pages;

use crate::config_store::{DeviceConfig, DriverSettings, SiriMode, device_key};
use crate::device::{discovery, pairing_not_valid};
use crate::driver::manager::ManagerHost;
use crate::errors::NOT_SENT;
use log::{info, warn};
use ratv::discovery::{Address, Device};
use ratv::{Credentials, Endpoints, PairOptions, PinPrompt};
use std::net::IpAddr;
use tracing::Instrument;
use ucr_integration::config::DeviceStore;
use ucr_integration::i18n::{Catalog, CatalogError};
use ucr_integration::setup::{
    Candidate, Confirmation, DeviceSetup, DeviceSetupFlow, Form, InputValues, MenuAction, Search,
    SettingsContext, SetupContext, SetupError, SetupErrorKind, SetupFlow, SetupUi,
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

    /// Find a configured Apple TV to pair it again.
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
            .and_then(|device| Found::new(&device, None)))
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
    /// All addresses of the device, to check that it still has the stored address.
    addresses: Vec<IpAddr>,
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
            addresses: device.addresses.iter().map(|a| a.ip).collect(),
            endpoints: Endpoints::from(device),
            known_ids: device.identifiers().map(str::to_string).collect(),
        })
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
    /// The address that the user entered on the address page, when this Apple TV has it and it
    /// is stored for it (see [`stored_address`]). `None` after a search.
    typed: Option<IpAddr>,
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

/// The Apple TV of a device in the search of the setup.
#[derive(Debug, Clone, Copy)]
enum Seen<'a> {
    /// The search did not find it, or the page has no search.
    Unknown,
    /// The Apple TV of the device itself.
    Same(&'a Found),
    /// Another Apple TV, the new link of the device.
    Other(&'a Found),
}

impl Seen<'_> {
    /// The address to store of the found Apple TV.
    const fn address(self) -> Option<IpAddr> {
        match self {
            Self::Unknown => None,
            Self::Same(f) | Self::Other(f) => f.address,
        }
    }
}

/// The address and the manual address of a device after a setup page, from its `address` and
/// `manual` address before, for every path of the setup. A new device has the found address
/// and no manual address before. This is the one rule for an address that the user entered:
///
/// - An entered address in a shown field is the manual address.
/// - Otherwise the address stays while the own Apple TV of the device still has it, or while
///   the search did not find its Apple TV. Else the device takes the address of the found Apple
///   TV, its own or a new link, if it has one.
/// - An empty field ends the manual address. Without the field, the manual address stays only
///   when the address stays. With an empty or hidden field, a link to another Apple TV always
///   ends the entered address. When the own Apple TV moved but has no address to store, the
///   address stays and the manual address ends.
fn device_address(
    address: Option<IpAddr>,
    manual: bool,
    field: AddressField,
    seen: Seen<'_>,
) -> (Option<IpAddr>, bool) {
    let stays = match seen {
        Seen::Unknown => true,
        Seen::Same(f) => address.is_some_and(|a| f.addresses.contains(&a)),
        Seen::Other(_) => false,
    };
    let kept = if stays {
        address
    } else {
        seen.address().or(address)
    };
    match field {
        AddressField::Entered(entered) => (Some(entered), true),
        AddressField::Empty => (kept, false),
        AddressField::Missing => (kept, manual && stays),
    }
}

/// The values of the options page of a configured device.
#[derive(Debug)]
pub struct DeviceOptions {
    /// Id of the chosen Apple TV on the network. The device's own Apple TV, empty, missing (the
    /// page had no list) or unknown: keep the identifiers.
    pub(crate) device: String,
    /// The address field.
    pub(crate) address: AddressField,
    /// `None`: keep the volume option.
    pub(crate) global_volume: Option<bool>,
    /// `None`: keep the Siri mode.
    pub(crate) siri_mode: Option<SiriMode>,
}

impl DeviceOptions {
    /// `address`: the parsed address field.
    fn read(values: &InputValues, address: AddressField) -> Self {
        Self {
            device: values.get("device").unwrap_or_default().to_owned(),
            address,
            global_volume: values.get("global_volume").map(|v| v == "true"),
            siri_mode: read_siri_mode(values),
        }
    }
}

/// The address field of the device page or the options page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AddressField {
    /// The page has no address field: see [`device_address`].
    Missing,
    /// An empty field: it ends a manual address.
    Empty,
    /// An entered address: the manual address of the device.
    Entered(IpAddr),
}

impl AddressField {
    /// Read the field. The error text does not contain the input.
    fn parse(value: Option<&str>) -> Result<Self, &'static str> {
        Ok(match value {
            None => Self::Missing,
            Some(v) => parse_address(Some(v))?.map_or(Self::Empty, Self::Entered),
        })
    }
}

/// Apply the options page to the configuration of a device, and log a new link. The Apple TV of
/// the device itself keeps the stored identifiers; only another Apple TV gives its identifiers.
/// See [`device_address`] for the address.
fn configure(cfg: &mut DeviceConfig, found: &[Found], options: &DeviceOptions) {
    if let Some(on) = options.global_volume {
        cfg.global_volume = on;
    }
    if let Some(mode) = options.siri_mode {
        cfg.siri_mode = mode;
    }
    // The identifiers can all change, for example after a tvOS update. Link to another chosen
    // Apple TV.
    let linked = found
        .iter()
        .find(|f| f.id == options.device && !cfg.matches_any(f.ids()));
    let seen = linked.map_or_else(
        || {
            found
                .iter()
                .find(|f| cfg.matches_any(f.ids()))
                .map_or(Seen::Unknown, Seen::Same)
        },
        Seen::Other,
    );
    (cfg.address, cfg.manual_address) =
        device_address(cfg.address, cfg.manual_address, options.address, seen);
    if let Some(f) = linked {
        info!("[{}] linked to {} ({:?})", cfg.name, f.name, f.known_ids);
        cfg.known_ids.clone_from(&f.known_ids);
    }
}

/// The device to store after an own action: `edited`, with the values that the running driver
/// found on the network and stored meanwhile, where the action did not change them. The actions
/// never change the name. A new pairing gives new identifiers and an address. Without one, the
/// identifiers of `edited` stay only when they belong to another Apple TV (a new link). The
/// address of `edited` (see [`device_address`]) stays with a new link, and when the device has
/// a manual address before or after the action: the running driver never changes the manual
/// address. Without a manual address, the address of the running driver wins.
fn merged(stored: &DeviceConfig, mut edited: DeviceConfig) -> DeviceConfig {
    if stored.pairing_id != edited.pairing_id {
        return edited;
    }
    edited.name.clone_from(&stored.name);
    let paired = edited.credentials != stored.credentials;
    let linked = !edited.known_ids.is_empty()
        && !stored.matches_any(edited.known_ids.iter().map(String::as_str));
    if !paired && !linked {
        edited.known_ids.clone_from(&stored.known_ids);
        if !edited.manual_address && !stored.manual_address {
            edited.address = stored.address;
        }
    }
    edited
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

/// The configuration of a new pairing, with the identifiers and credentials of `found`, and the
/// address of [`device_address`] with the address `field` of the path. `existing`, the
/// configuration of the same device, keeps its key, pairing id, name and Siri mode. The callers
/// keep its volume option.
fn paired_config(
    existing: Option<DeviceConfig>,
    credentials: Credentials,
    found: Found,
    global_volume: bool,
    field: AddressField,
) -> DeviceConfig {
    let (address, manual_address) = match &existing {
        Some(cfg) => device_address(cfg.address, cfg.manual_address, field, Seen::Same(&found)),
        None => device_address(found.address, false, field, Seen::Same(&found)),
    };
    match existing {
        Some(mut cfg) => {
            cfg.credentials = credentials;
            cfg.known_ids = found.known_ids;
            cfg.address = address;
            cfg.manual_address = manual_address;
            cfg.global_volume = global_volume;
            cfg
        }
        None => DeviceConfig {
            key: device_key(&found.id),
            pairing_id: found.id,
            name: found.name,
            known_ids: found.known_ids,
            address,
            manual_address,
            credentials,
            global_volume,
            siri_mode: SiriMode::default(),
        },
    }
}

/// The values of the device page. A missing field keeps its value.
fn device_page(mut cfg: DeviceConfig, input: &InputValues) -> Result<DeviceConfig, SetupError> {
    let field = AddressField::parse(input.get("address")).map_err(invalid_input)?;
    (cfg.address, cfg.manual_address) =
        device_address(cfg.address, cfg.manual_address, field, Seen::Unknown);
    cfg.global_volume = parse_bool(input.get("global_volume"), cfg.global_volume);
    if let Some(mode) = read_siri_mode(input) {
        cfg.siri_mode = mode;
    }
    Ok(cfg)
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

/// The setup flow of the driver: the library flow with [`AppleTvSetup`].
pub struct AppleTvFlow<N: Network = Ratv> {
    flow: DeviceSetupFlow<AppleTvSetup<N>>,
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
        let setup = AppleTvSetup {
            host,
            network,
            store: store.clone(),
        };
        Ok(Self {
            flow: DeviceSetupFlow::new(setup, store).with_texts(&texts),
        })
    }
}

impl<N: Network> SetupFlow for AppleTvFlow<N> {
    async fn run(&self, ctx: SetupContext) -> Result<(), SetupError> {
        self.flow.run(ctx).await
    }

    fn intro_fields(&self) -> &'static [&'static str] {
        self.flow.intro_fields()
    }
}

/// The settings of the driver settings page. A missing value keeps the setting.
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
    parse_address(value).map_err(invalid_input)
}

/// The error of the library for invalid input, which shows the page again with `message`.
fn invalid_input(message: &'static str) -> SetupError {
    info!("invalid setup input: {message}");
    SetupError::invalid_input(message)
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
/// The running driver can store values that it found on the network while a page is shown:
/// [`DeviceSetup::merge`] keeps them for the device of an own action.
pub struct AppleTvSetup<N = Ratv> {
    host: ManagerHost,
    network: N,
    store: DeviceStore<DeviceConfig>,
}

impl<N: Network> AppleTvSetup<N> {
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
        let global_volume = cfg.global_volume;
        checked(paired_config(
            Some(cfg),
            credentials,
            found,
            global_volume,
            AddressField::Missing,
        ))
    }

    /// Scan the network, then show the options of a configured device.
    async fn configure_device(
        &self,
        ui: &mut SetupUi,
        mut cfg: DeviceConfig,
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
        let mut values = ui.ask(pages::configure(&cfg, &found, ui.expert())).await?;
        let address = loop {
            match AddressField::parse(values.get("address")) {
                Ok(address) => break address,
                Err(message) => {
                    info!("invalid setup input: {message}");
                    values = ui.ask_again(message).await?;
                }
            }
        };
        let options = DeviceOptions::read(&values, address);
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

    /// Scan the network, or the address of the address page first. A found Apple TV that is
    /// configured has the key of its configured device, so that the library leaves it out when
    /// the user adds a device.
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
            // Only an Apple TV that has the typed address, and stores it, gets it as the
            // entered address.
            let typed = address.filter(|a| found.address == Some(*a));
            let choice = Choice {
                found,
                key: key.clone(),
                typed,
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
        // The address page is the address field of this path.
        let field = typed.map_or(AddressField::Missing, AddressField::Entered);
        checked(paired_config(
            existing,
            credentials,
            found,
            global_volume,
            field,
        ))
    }

    /// The options of a new Apple TV, after the pairing. A configured device has none: the own
    /// action [`CONFIGURE_DEVICE`] scans the network first.
    fn settings_form(&self, page: &str, cfg: &DeviceConfig, ctx: &SettingsContext) -> Option<Form> {
        (page == DEVICE_PAGE && ctx.is_new()).then(|| pages::device(cfg, ctx.expert()))
    }

    /// A missing field keeps its value.
    fn apply_settings(
        &self,
        page: &str,
        cfg: DeviceConfig,
        input: &InputValues,
    ) -> impl Future<Output = Result<DeviceConfig, SetupError>> + Send {
        std::future::ready(if page == DEVICE_PAGE {
            device_page(cfg, input)
        } else {
            Ok(cfg)
        })
    }

    fn menu_actions(&self) -> Vec<MenuAction> {
        vec![
            MenuAction::for_device(CONFIGURE_DEVICE, "Configure a device"),
            MenuAction::for_device(PAIR, "Pair a device again").advanced(),
            MenuAction::new(DRIVER_SETTINGS, "Driver settings").advanced(),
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

    /// See [`merged`].
    fn merge(&self, stored: &DeviceConfig, edited: DeviceConfig) -> DeviceConfig {
        merged(stored, edited)
    }
}

#[cfg(test)]
mod tests;
