// Copyright (c) 2026 Henrik Widlund
// Copyright (c) 2023 Unfolded Circle ApS, Markus Zehnder <markus.z@unfoldedcircle.com>
// SPDX-License-Identifier: MPL-2.0

//! The setup of the driver on the standard setup flow of `ucr-integration`: discovery, pairing,
//! and the options of the Apple TVs.
//!
//! The library flow ([`DeviceSetupFlow`], built by [`apple_tv_flow`]) shows the menu, the
//! advanced setup page, the address page, the "No device found" and "No new device found" pages,
//! the choice of the found Apple TVs, the choice of a configured device and the backup and
//! restore pages, and stores the devices in the [`DeviceStore`]. [`AppleTvSetup`] finds and pairs
//! Apple TVs through a [`Network`], shows the options of a new Apple TV after the pairing, and
//! runs the own actions of the menu. The choice of a configured device marks a device that
//! rejected the credentials, see [`LostPairings`]. With a log handle, the library flow also
//! offers the log level in the menu of the advanced setup.
//! The library runs one setup at a time and ends a setup that takes longer than
//! `UC_SETUP_TIMEOUT`, if it is set.

mod pages;

use crate::config_store::{
    DeviceConfig, SiriMode, UnknownFields, clean_text, device_key, usable_id,
};
use crate::device::discovery;
use crate::driver::host::ManagerHost;
use crate::driver::lost_pairing::LostPairings;
use crate::logging::RemoteText;
use log::{info, warn};
use ratv::discovery::{Address, Device};
use ratv::{Credentials, Endpoints, PairOptions, PinPrompt};
use std::net::IpAddr;
use std::time::Duration;
use tracing::Instrument;
use ucr_integration::Text;
use ucr_integration::config::DeviceStore;
use ucr_integration::i18n::{Catalog, CatalogError};
use ucr_integration::setup::{
    Candidate, Confirmation, DeviceSetup, DeviceSetupFlow, Form, InputValues, MenuAction, Search,
    SettingsContext, SetupError, SetupUi,
};

/// The texts of the driver for the library pages, in English.
const TEXTS: &str = include_str!("../../locales/en_US.json");

/// The settings page of a new Apple TV, after the pairing.
const DEVICE_PAGE: &str = "device";
/// The own actions of the menu.
const CONFIGURE_DEVICE: &str = "configure_device";
const PAIR: &str = "pair";
/// What the user does for a device that rejected the credentials. The choice of a configured
/// device shows it after the name of the device.
const PAIR_AGAIN: &str = "Pair again";
/// How long the start of a pairing may take, until the Apple TV shows the PIN. With the default
/// options of ratv (5 s for each step), a pairing start ends with a ratv error after about 15 s
/// at most. This limit is longer, for a start that ratv does not end. After a wrong PIN, the
/// starts that are tried again all begin within [`PAIR_RETRY_LIMIT`], and the last one ends
/// about 15 s later at most.
const PAIR_TIME_LIMIT: Duration = Duration::from_secs(30);

/// How many wrong PINs a setup accepts. The last one ends the setup.
const MAX_WRONG_PINS: usize = 3;

/// How long the driver tries to start a new pairing after a wrong PIN: no start begins later.
/// Right after a wrong PIN, the Apple TV refuses a new pairing for a short time (1 s in a device
/// test with tvOS 27).
const PAIR_RETRY_LIMIT: Duration = Duration::from_secs(10);

/// The wait between two starts of a pairing that failed for a short time.
const PAIR_RETRY_STEP: Duration = Duration::from_secs(1);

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

    /// How long the start of a pairing may take in all, with the starts that are tried again
    /// after a wrong PIN. If it takes longer, the setup ends with a timeout error.
    fn pair_time_limit(&self) -> Duration {
        PAIR_TIME_LIMIT
    }

    /// The wait between two starts of a pairing after a wrong PIN, while the Apple TV refuses
    /// them for a short time.
    fn pair_retry_step(&self) -> Duration {
        PAIR_RETRY_STEP
    }

    /// How long the starts of a pairing are tried again after a wrong PIN, see
    /// [`PAIR_RETRY_LIMIT`].
    fn pair_retry_limit(&self) -> Duration {
        PAIR_RETRY_LIMIT
    }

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
    /// `typed`: the IP address that the user entered for the discovery. `None` for a device
    /// that [`Self::from_parts`] leaves out.
    fn new(device: &Device, typed: Option<IpAddr>) -> Option<Self> {
        Self::from_parts(
            device.identifier(),
            device.name(),
            device.model().unwrap_or_default(),
            device.identifiers(),
            &device.addresses,
            typed,
            || Endpoints::from(device),
        )
    }

    /// [`Self::new`] with the values of the device.
    ///
    /// The name and the model are taken as [`clean_text`] gives them, so that the device passes
    /// [`DeviceConfig::check`]. A name that is then empty is replaced, see [`found_name`]. The
    /// identifiers stay as the network has them: `None` for a device whose main identifier is not
    /// a [`usable_id`], and each other identifier that is not one is left out. An empty identifier
    /// is also the "no change" item of the options page.
    fn from_parts<'a>(
        id: Option<&str>,
        name: &str,
        model: &str,
        ids: impl Iterator<Item = &'a str>,
        addresses: &[Address],
        typed: Option<IpAddr>,
        endpoints: impl FnOnce() -> Endpoints,
    ) -> Option<Self> {
        let id = id.filter(|id| usable_id(id))?.to_string();
        let model = clean_text(model).into_owned();
        Some(Self {
            id,
            name: found_name(name, &model),
            model,
            address: stored_address(addresses, typed),
            addresses: addresses.iter().map(|a| a.ip).collect(),
            endpoints: endpoints(),
            known_ids: ids.filter(|id| usable_id(id)).map(str::to_string).collect(),
        })
    }

    fn ids(&self) -> impl Iterator<Item = &str> {
        self.known_ids.iter().map(String::as_str)
    }
}

/// The name of a found Apple TV without a name.
const DEFAULT_NAME: &str = "Apple TV";

/// The name of a found Apple TV, for the pages and the stored device: `name` as [`clean_text`]
/// gives it. If that is empty, `model`, which the caller has cleaned. If that is empty too,
/// [`DEFAULT_NAME`].
fn found_name(name: &str, model: &str) -> String {
    let name = clean_text(name);
    if !name.is_empty() {
        name.into_owned()
    } else if model.is_empty() {
        DEFAULT_NAME.to_string()
    } else {
        model.to_string()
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
/// - Otherwise the address stays while the own Apple TV of the device still has it, or while the
///   search did not find its Apple TV. Else the device takes the address of the found Apple TV, its
///   own or a new link, if it has one.
/// - An empty field ends the manual address. Without the field, the manual address stays only when
///   the address stays. With an empty or hidden field, a link to another Apple TV always ends the
///   entered address. When the own Apple TV moved but has no address to store, the address stays
///   and the manual address ends.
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

/// Apply the volume option and the Siri mode of a page to the configuration of a device. A
/// missing field keeps its value, and so does a Siri mode that is not known.
fn apply_options(cfg: &mut DeviceConfig, values: &InputValues) {
    cfg.global_volume = parse_bool(values.get("global_volume"), cfg.global_volume);
    if let Some(mode) = values.get("siri_mode").and_then(|id| id.parse().ok()) {
        cfg.siri_mode = mode;
    }
}

/// Apply the options page to the configuration of a device, and log a new link. `address` is
/// the parsed address field: see [`device_address`] for the address.
///
/// The field `device` is the id of the chosen Apple TV on the network. The Apple TV of the
/// device itself keeps the stored identifiers; only another Apple TV gives its identifiers. An
/// empty, missing (the page had no list) or unknown id keeps them too.
fn configure(cfg: &mut DeviceConfig, found: &[Found], values: &InputValues, address: AddressField) {
    apply_options(cfg, values);
    let device = values.get("device").unwrap_or_default();
    // The identifiers can all change, for example after a tvOS update. Link to another chosen
    // Apple TV.
    let linked = found
        .iter()
        .find(|f| f.id == device && !cfg.matches_any(f.ids()));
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
        device_address(cfg.address, cfg.manual_address, address, seen);
    if let Some(f) = linked {
        info!(
            "[{}] linked to {} ({:?})",
            cfg.name,
            RemoteText(&f.name),
            f.known_ids
        );
        cfg.known_ids.clone_from(&f.known_ids);
    }
}

/// The device to store in place of the stored device with its id, after a pairing, the device
/// page or an own action: `edited`, with the values that the running driver found on the
/// network and stored meanwhile, where the setup did not change them. `before` is the device
/// when the setup took its copy, `stored` the device as it is stored now.
///
/// The setup never changes the name: it comes from `stored`. A new pairing (other credentials
/// than `before`) or a new link (other identifiers than `before`) gives the identifiers and the
/// address of `edited`. Without one, the identifiers of `stored` stay. The address of `edited`
/// (see [`device_address`]) also stays when the device has a manual address in `stored` or in
/// `edited`: the running driver never changes the manual address. Otherwise the address of
/// `stored`, from the running driver, wins. Without `before`, the device was stored only after
/// the setup took its copy: `edited` comes from a pairing. A device with another pairing id is
/// stored as `edited`. A restore does not merge.
fn merged(
    before: Option<&DeviceConfig>,
    stored: &DeviceConfig,
    mut edited: DeviceConfig,
) -> DeviceConfig {
    if stored.pairing_id != edited.pairing_id {
        return edited;
    }
    edited.name.clone_from(&stored.name);
    let Some(before) = before else {
        return edited;
    };
    let paired = edited.credentials != before.credentials;
    let linked = edited.known_ids != before.known_ids;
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
/// configuration of the same device, keeps its key, pairing id, name, volume option, Siri mode
/// and the fields that this version does not know. A new device has the volume option on.
fn paired_config(
    existing: Option<DeviceConfig>,
    credentials: Credentials,
    found: Found,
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
            global_volume: true,
            siri_mode: SiriMode::default(),
            unknown: UnknownFields::default(),
        },
    }
}

/// The values of the device page. A missing field keeps its value, see [`apply_options`].
fn device_page(mut cfg: DeviceConfig, input: &InputValues) -> Result<DeviceConfig, SetupError> {
    let field = AddressField::parse(input.get("address")).map_err(invalid_input)?;
    (cfg.address, cfg.manual_address) =
        device_address(cfg.address, cfg.manual_address, field, Seen::Unknown);
    apply_options(&mut cfg, input);
    Ok(cfg)
}

/// `cfg` if it passes [`DeviceConfig::check`]: a device that fails it cannot be read again.
fn checked(cfg: DeviceConfig) -> Result<DeviceConfig, SetupError> {
    match cfg.check() {
        Ok(()) => Ok(cfg),
        Err(e) => {
            warn!("[{}] cannot be stored: {e}", RemoteText(&cfg.name));
            Err(SetupError::other(
                Catalog::library().text("setup.devices.error.not_stored"),
            ))
        }
    }
}

/// The setup flow of the driver: the library flow with [`AppleTvSetup`] and the texts of the
/// driver. `lost` has the devices that rejected the credentials, see
/// [`DeviceSetup::attention`]. `host` asks the device manager to start a device without an
/// actor, see [`ManagerHost::start_again`].
///
/// # Errors
///
/// The texts of the driver cannot be read.
pub fn apple_tv_flow<N: Network>(
    network: N,
    store: DeviceStore<DeviceConfig>,
    lost: LostPairings,
    host: ManagerHost,
) -> Result<DeviceSetupFlow<AppleTvSetup<N>>, CatalogError> {
    let texts = Catalog::builder().language("en_US", TEXTS).build()?;
    let setup = AppleTvSetup {
        network,
        store: store.clone(),
        lost,
        host,
    };
    Ok(DeviceSetupFlow::new(setup, store).with_texts(&texts))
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

/// Error text for a PIN that ratv refuses without a send, by the rule of [`ratv::is_valid_pin`].
/// The error text does not contain the input.
fn pin_error(pin: &str) -> Option<&'static str> {
    if pin.is_empty() {
        Some("Missing PIN")
    } else if !ratv::is_valid_pin(pin) {
        Some("The PIN must have only digits")
    } else {
        None
    }
}

/// Only `true` is true. A missing value gives `default`.
fn parse_bool(value: Option<&str>, default: bool) -> bool {
    value.map_or(default, |v| v == "true")
}

/// The value that `read` gets from the answers of the shown page. While `read` gives an error
/// text, the page is shown again with it. Returns the value and the answers it comes from.
async fn ask_until_valid<T>(
    ui: &mut SetupUi,
    mut values: InputValues,
    read: impl Fn(&InputValues) -> Result<T, &'static str>,
) -> Result<(T, InputValues), SetupError> {
    loop {
        match read(&values) {
            Ok(value) => return Ok((value, values)),
            Err(message) => {
                info!("invalid setup input: {message}");
                values = ui.ask_again(message).await?;
            }
        }
    }
}

/// Log span of the network work of the setup. Debug level: it costs very little while debug
/// logs are off.
fn setup_span() -> tracing::Span {
    tracing::debug_span!("setup")
}

/// Texts of the setup errors, for the user.
mod error_texts {
    pub const WRONG_PIN: &str = "The Apple TV did not accept the PIN.";
    pub const NEW_PIN: &str =
        "The Apple TV did not accept the PIN. Enter the new PIN that it shows now.";
    pub const PAIRING_FAILED: &str = "The pairing with the Apple TV failed. Try again later.";
    pub const ENDED: &str = "The Apple TV ended the pairing. Try again.";
    pub const TIMEOUT: &str = "The Apple TV did not answer in time. Make sure it is on.";
    pub const UNREACHABLE: &str =
        "The Apple TV could not be reached. Make sure it is on and on the same network.";
    pub const NOT_FOUND: &str =
        "The Apple TV was not found. Make sure it is on and on the same network.";
    pub const SEARCH_FAILED: &str = "The search for Apple TV devices failed. Try again.";
}

/// The setup error of a failed pairing, with a text for the user.
fn setup_error(e: &ratv::Error) -> SetupError {
    use error_texts as t;
    match e {
        e if e.is_auth() => SetupError::authorization(t::WRONG_PIN),
        e if e.is_closed() => SetupError::other(t::ENDED),
        ratv::Error::PairingStep { source, .. } => setup_error(source),
        ratv::Error::Hap(_) => SetupError::authorization(t::PAIRING_FAILED),
        ratv::Error::Timeout | ratv::Error::NoAnswer(_) => SetupError::timeout(t::TIMEOUT),
        ratv::Error::Io(_) | ratv::Error::NoEndpoints => {
            SetupError::connection_refused(t::UNREACHABLE)
        }
        _ => SetupError::other(Catalog::library().text("setup.error.unexpected")),
    }
}

/// Log a failed pairing and return its setup error, see [`setup_error`].
fn pairing_failed(e: &ratv::Error) -> SetupError {
    warn!("pairing failed: {e}");
    setup_error(e)
}

/// Log a failed scan.
fn log_discovery_failed(e: &ratv::Error) {
    warn!("discovery failed: {e}");
}

/// Log a failed scan and return its setup error, with a text for the user. The kind follows
/// the cause of the error, as in [`setup_error`].
fn discovery_failed(e: &ratv::Error) -> SetupError {
    log_discovery_failed(e);
    let text = error_texts::SEARCH_FAILED;
    match e.root_cause() {
        ratv::Error::Timeout | ratv::Error::NoAnswer(_) => SetupError::timeout(text),
        ratv::Error::Io(_) | ratv::Error::NoEndpoints => SetupError::connection_refused(text),
        _ => SetupError::other(text),
    }
}

/// The page that shows while the setup searches the network.
fn search_page() -> Confirmation {
    Confirmation::new("Searching for Apple TV devices").id("scan")
}

/// The Apple TV part of the setup flow. See the module documentation.
///
/// The running driver can store values that it found on the network while a page is shown:
/// [`DeviceSetup::merge`] keeps them for a device that is stored already.
pub struct AppleTvSetup<N = Ratv> {
    network: N,
    store: DeviceStore<DeviceConfig>,
    /// The devices that rejected the credentials, set by the links of the devices.
    lost: LostPairings,
    /// Asks the device manager to start a device without an actor, see [`Self::to_store`].
    host: ManagerHost,
}

impl<N: Network> AppleTvSetup<N> {
    /// Start the pairing, ask for the PIN and end the pairing. The pairing ends when the
    /// returned future is dropped, for example when the setup is aborted. A wrong PIN starts a
    /// new pairing, because the Apple TV closes its PIN dialog and shows a new PIN for the next
    /// pairing. The PIN page then shows again, until the last of [`MAX_WRONG_PINS`] wrong PINs ends
    /// the setup.
    async fn pair_with(&self, ui: &mut SetupUi, found: &Found) -> Result<Credentials, SetupError> {
        let endpoints = &found.endpoints;
        let at = endpoints.companion.or(endpoints.airplay);
        info!(
            "pairing with {} ({}) at {at:?}",
            RemoteText(&found.name),
            RemoteText(&found.model)
        );
        let mut wrong = 0;
        loop {
            let prompt = self.start_pairing(ui, found, wrong > 0).await?;
            let values = if wrong == 0 {
                ui.ask(pages::pin(&found.name)).await?
            } else {
                // The last asked form is the PIN page: no other form is asked in between.
                ui.ask_again(error_texts::NEW_PIN).await?
            };
            let (pin, _) = ask_until_valid(ui, values, |values| {
                let pin = values.get("pin").map_or("", str::trim);
                pin_error(pin).map_or_else(|| Ok(pin.to_owned()), Err)
            })
            .await?;
            match self
                .network
                .finish(prompt, &pin)
                .instrument(setup_span())
                .await
            {
                Ok(credentials) => {
                    info!("paired with {}", RemoteText(&found.name));
                    return Ok(credentials);
                }
                Err(e) if e.is_auth() && wrong + 1 < MAX_WRONG_PINS => {
                    wrong += 1;
                    info!("wrong PIN {wrong} of {MAX_WRONG_PINS}, pairing again: {e}");
                }
                Err(e) => return Err(pairing_failed(&e)),
            }
        }
    }

    /// Start a pairing: the Apple TV shows a PIN. While the pairing starts, a page shows that the
    /// driver connects to the Apple TV. With `after_wrong_pin`, a start that fails for a short
    /// time (refused by the Apple TV or a network error, see [`ratv::Error::is_transient`]) is
    /// tried again. No start begins later than [`Network::pair_retry_limit`] after the first. A
    /// start that takes longer than [`Network::pair_time_limit`] in all fails with a timeout.
    async fn start_pairing(
        &self,
        ui: &mut SetupUi,
        found: &Found,
        after_wrong_pin: bool,
    ) -> Result<N::Prompt, SetupError> {
        let page = Confirmation::new(format!("Connecting to {}", found.name)).id("connect");
        let step = self.network.pair_retry_step();
        let retry_limit = self.network.pair_retry_limit();
        let start = async {
            let last_start = tokio::time::Instant::now() + retry_limit;
            loop {
                match self.network.pair(found).await {
                    Err(e)
                        if after_wrong_pin
                            && e.is_transient()
                            && tokio::time::Instant::now() + step <= last_start =>
                    {
                        info!("pairing start failed, again in {step:?}: {e}");
                        tokio::time::sleep(step).await;
                    }
                    result => return result,
                }
            }
        }
        .instrument(setup_span());
        let limit = self.network.pair_time_limit();
        let Ok(started) = ui
            .wait_for(page, tokio::time::timeout(limit, start))
            .await?
        else {
            warn!("pairing did not start within {limit:?}");
            return Err(setup_error(&ratv::Error::Timeout));
        };
        started.map_err(|e| pairing_failed(&e))
    }

    /// `cfg` as [`checked`] gives it, for the library to store. Then ask the device manager to
    /// start the device again if it has no actor, see [`ManagerHost::start_again`]. The pairing,
    /// the pairing again and the options of a configured device end with it: a setup starts a
    /// device that the driver gave up, also when it stores the same values. The settings page
    /// of [`DeviceSetup::apply_settings`] and the restore ([`DeviceSetup::check_restore`]) send
    /// the request themselves.
    fn to_store(&self, cfg: DeviceConfig) -> Result<DeviceConfig, SetupError> {
        let cfg = checked(cfg)?;
        self.host.start_again(&cfg.key);
        Ok(cfg)
    }

    /// Find a configured device and pair it again. It keeps its options, see `paired_config`.
    /// While the search runs, the search page shows. A device without an actor starts again, see
    /// [`Self::to_store`].
    async fn pair_again(
        &self,
        ui: &mut SetupUi,
        cfg: DeviceConfig,
    ) -> Result<DeviceConfig, SetupError> {
        let find = self.network.find(&cfg).instrument(setup_span());
        let mut found = ui
            .wait_for(search_page(), find)
            .await?
            .map_err(|e| discovery_failed(&e))?
            .ok_or_else(|| SetupError::not_found(error_texts::NOT_FOUND))?;
        found.name.clone_from(&cfg.name);
        let credentials = self.pair_with(ui, &found).await?;
        self.to_store(paired_config(
            Some(cfg),
            credentials,
            found,
            AddressField::Missing,
        ))
    }

    /// Scan the network, then show the options of a configured device. A device without an actor
    /// starts again, see [`Self::to_store`].
    async fn configure_device(
        &self,
        ui: &mut SetupUi,
        mut cfg: DeviceConfig,
    ) -> Result<DeviceConfig, SetupError> {
        let scan = self.network.scan(None).instrument(setup_span());
        // After a failed scan, the page shows no found device.
        let mut found = ui
            .wait_for(search_page(), scan)
            .await?
            .inspect_err(log_discovery_failed)
            .unwrap_or_default();
        let devices = self.store.all();
        // The device itself, and devices that are not configured.
        found.retain(|f| {
            cfg.matches_any(f.ids()) || !devices.iter().any(|c| c.matches_any(f.ids()))
        });
        let values = ui.ask(pages::configure(&cfg, &found, ui.expert())).await?;
        let (address, values) = ask_until_valid(ui, values, |values| {
            AddressField::parse(values.get("address"))
        })
        .await?;
        configure(&mut cfg, &found, &values, address);
        self.to_store(cfg)
    }
}

impl<N: Network> DeviceSetup for AppleTvSetup<N> {
    type Device = DeviceConfig;
    type Found = Choice;
    const SETTINGS_PAGES: &[&str] = &[DEVICE_PAGE];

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
    /// `paired_config`, and starts again if it has no actor, see [`Self::to_store`].
    async fn pair(&self, ui: &mut SetupUi, choice: Choice) -> Result<DeviceConfig, SetupError> {
        let Choice { found, key, typed } = choice;
        let credentials = self.pair_with(ui, &found).await?;
        // The device can have changed while the PIN page was shown.
        let existing = self.store.get(&key);
        // The address page is the address field of this path.
        let field = typed.map_or(AddressField::Missing, AddressField::Entered);
        self.to_store(paired_config(existing, credentials, found, field))
    }

    /// The options of a new Apple TV, after the pairing. A configured device has none: the own
    /// action [`CONFIGURE_DEVICE`] scans the network first.
    fn settings_form(&self, page: &str, cfg: &DeviceConfig, ctx: &SettingsContext) -> Option<Form> {
        (page == DEVICE_PAGE && ctx.is_new()).then(|| pages::device(cfg, ctx.expert()))
    }

    /// A missing field keeps its value. A device without an actor starts again, see
    /// [`ManagerHost::start_again`]: the device can have lost its actor while the page was
    /// shown.
    fn apply_settings(
        &self,
        page: &str,
        cfg: DeviceConfig,
        input: &InputValues,
    ) -> impl Future<Output = Result<DeviceConfig, SetupError>> + Send {
        std::future::ready(if page == DEVICE_PAGE {
            device_page(cfg, input).inspect(|cfg| self.host.start_again(&cfg.key))
        } else {
            Ok(cfg)
        })
    }

    /// Marks only a device that rejected the credentials in its last connect, from the last
    /// status that its link got: pairing again fixes it. Not marked: a device where another
    /// device answers at the address, a device that cannot be reached, and a device that did
    /// not try to connect since the driver started.
    fn attention(&self, cfg: &DeviceConfig) -> Option<Text> {
        self.lost.contains(&cfg.key).then(|| Text::from(PAIR_AGAIN))
    }

    fn menu_actions(&self) -> Vec<MenuAction> {
        vec![
            MenuAction::for_device(CONFIGURE_DEVICE, "Configure a device"),
            MenuAction::for_device(PAIR, "Pair a device again").advanced(),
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
            _ => Err(SetupError::not_supported()),
        }
    }

    /// Accepts each backup: the device checks ran when the library read the list. The library
    /// calls it only for a backup that differs from the configured devices. Each restored
    /// device without an actor starts again, see [`ManagerHost::start_again`], also a device
    /// that the backup does not change.
    fn check_restore(
        &self,
        devices: &[DeviceConfig],
    ) -> impl Future<Output = Result<(), SetupError>> + Send {
        for cfg in devices {
            self.host.start_again(&cfg.key);
        }
        std::future::ready(Ok(()))
    }

    /// See [`merged`].
    fn merge(
        &self,
        before: Option<&DeviceConfig>,
        stored: &DeviceConfig,
        edited: DeviceConfig,
    ) -> DeviceConfig {
        merged(before, stored, edited)
    }
}

#[cfg(test)]
mod tests;
