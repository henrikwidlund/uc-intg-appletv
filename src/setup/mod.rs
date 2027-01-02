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
//! rejected the credentials, a device that needs an AirPlay password, and a device whose Apple TV
//! allows only people of its home, see [`LostPairings`], [`PasswordMarks`] and [`AccessMarks`].
//! A pairing does not start with an Apple TV that announces that it allows only people of its
//! home. With a log handle, the library flow also offers the log level in the menu of
//! the advanced setup. The Apple Music actions of the menu are in [`music`].
//! The library runs one setup at a time and ends a setup that takes longer than
//! `UC_SETUP_TIMEOUT`, if it is set.

mod music;
mod pages;

pub use music::MusicSetup;

use crate::config_store::{
    AirplayPassword, DeviceConfig, UnknownFields, clean_text, device_key, usable_id,
};
use crate::device::discovery;
use crate::driver::host::ManagerHost;
use crate::driver::lost_pairing::{AccessMarks, LostPairings, PasswordMarks};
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
/// What the user does for a device whose Apple TV asked for an AirPlay password that the driver
/// did not have, did not accept the stored one, or locked its password check. The choice of a
/// configured device shows it after the name of the device.
const PASSWORD_NEEDED: &str = "AirPlay password needed";
/// What the user does for a device whose Apple TV refused the last MRP connect because it allows
/// only people of its home. The choice of a configured device shows it after the name of the
/// device.
const CHANGE_ACCESS: &str = "Change Allow Access on the Apple TV";
/// How long the start of a pairing may take, until the Apple TV shows the PIN or the password
/// page can show. With the default
/// options of ratv (5 s for each step), a pairing start ends with a ratv error after about 15 s
/// at most. This limit is longer, for a start that ratv does not end. After a wrong PIN, the
/// starts that are tried again all begin within [`PAIR_RETRY_LIMIT`], and the last one ends
/// about 15 s later at most.
const PAIR_TIME_LIMIT: Duration = Duration::from_secs(30);

/// How many wrong PINs a setup accepts, or wrong AirPlay passwords in a pairing with the
/// password page. The last one ends the setup.
const MAX_WRONG_PINS: usize = 3;

/// How long the driver tries to start a new pairing after a wrong PIN or a wrong AirPlay
/// password: no start begins later. Right after a wrong PIN, the Apple TV refuses a new pairing for
/// a short time (1 s in a device test with tvOS 27).
const PAIR_RETRY_LIMIT: Duration = Duration::from_secs(10);

/// The wait between two starts of a pairing that failed for a short time.
const PAIR_RETRY_STEP: Duration = Duration::from_secs(1);

/// Finds and pairs Apple TVs. [`Ratv`] does it on the network. Only this module and its tests
/// can build a [`Found`].
pub trait Network: Send + Sync + 'static {
    /// A started pairing: the Apple TV shows a PIN, or it waits for its AirPlay password.
    type Prompt: Send;

    /// Scan for Apple TVs. With an address, that host is asked first. A found device stores the
    /// typed address when it has it, see [`stored_address`].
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

    /// Send the AirPlay password in place of a PIN and end the pairing, for an Apple TV with
    /// `Require Password` on. The caller gives only a password that
    /// [`AirplayPassword::is_valid`] accepts.
    fn finish_with_password(
        &self,
        prompt: Self::Prompt,
        password: &AirplayPassword,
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

    async fn finish_with_password(
        &self,
        prompt: PinPrompt,
        password: &AirplayPassword,
    ) -> Result<Credentials, ratv::Error> {
        prompt.finish_with_password(password.secret()).await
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
    /// The Apple TV announces that it requires an AirPlay password (`Require Password` in its
    /// AirPlay settings). The value is from the search and can be old.
    password_required: bool,
    /// The Apple TV announces that it allows only people of its home (`Allow Access` in its
    /// AirPlay settings). The value is from the search and can be old.
    home_only: bool,
}

impl Found {
    /// `typed`: the IP address that the user entered for the discovery. `None` for a device
    /// that [`Self::from_parts`] leaves out. A device whose password setting ratv cannot read
    /// counts as one that requires no AirPlay password, and a device whose access setting ratv
    /// cannot read as one that allows the driver.
    fn new(device: &Device, typed: Option<IpAddr>) -> Option<Self> {
        let mut found = Self::from_parts(
            device.identifier(),
            device.name(),
            device.model().unwrap_or_default(),
            device.identifiers(),
            &device.addresses,
            typed,
            || Endpoints::from(device),
        )?;
        found.password_required = device.airplay_password_required().unwrap_or(false);
        found.home_only = device.pairing_disabled().unwrap_or(false);
        Some(found)
    }

    /// [`Self::new`] with the values of the device.
    ///
    /// The name and the model are taken as [`clean_text`] gives them, so that the device passes
    /// [`DeviceConfig::check`]. A name that is then empty is replaced, see [`found_name`]. The
    /// identifiers stay as the network has them: `None` for a device whose main identifier is not
    /// a [`usable_id`], and each other identifier that is not one is left out. An empty identifier
    /// is also the "no change" item of the options page. The device requires no AirPlay
    /// password and allows the driver.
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
            password_required: false,
            home_only: false,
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

/// The address to store for a found device: `typed` if the device has it and it is not a
/// link-local IPv6 address, else the address from [`discovery::pick_address`], which takes an
/// IPv4 address first. The configuration has no scope id, and a link-local address needs one.
/// `None` for a device with only link-local IPv6 addresses.
fn stored_address(addresses: &[Address], typed: Option<IpAddr>) -> Option<IpAddr> {
    typed
        .filter(|t| !discovery::is_link_local(*t) && addresses.iter().any(|a| a.ip == *t))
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

/// Apply the volume option and the play/pause option of a page to the configuration of a device.
/// A missing field keeps its value.
fn apply_options(cfg: &mut DeviceConfig, values: &InputValues) {
    cfg.global_volume = parse_bool(values.get("global_volume"), cfg.global_volume);
    cfg.play_pause_key = parse_bool(values.get("play_pause_key"), cfg.play_pause_key);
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
/// configuration of the same device, keeps its key, pairing id, name, volume option,
/// play/pause option, Music User Token and the fields that this version does not know. A new device
/// has the volume option and the play/pause option on.
///
/// `password` is the AirPlay password that ended the pairing, and the device stores it. `None`
/// after a pairing with a PIN: `existing` then keeps its stored password, and a new device has
/// none.
fn paired_config(
    existing: Option<DeviceConfig>,
    credentials: Credentials,
    password: Option<AirplayPassword>,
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
            if password.is_some() {
                cfg.airplay_password = password;
            }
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
            play_pause_key: true,
            airplay_password: password,
            apple_music_user_token: None,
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
/// driver. `lost` has the devices that rejected the credentials, `passwords` the devices
/// that need an AirPlay password, and `access` the devices whose Apple TV allows only people of
/// its home, see [`DeviceSetup::attention`]. `host` asks the device manager
/// to start a device without an actor, see [`ManagerHost::start_again`], and tells it that the
/// user entered the stored AirPlay password again, see [`ManagerHost::password_stored`]. `music`
/// is for the Apple Music actions of the menu.
///
/// # Errors
///
/// The texts of the driver cannot be read.
pub fn apple_tv_flow<N: Network>(
    network: N,
    store: DeviceStore<DeviceConfig>,
    lost: LostPairings,
    passwords: PasswordMarks,
    access: AccessMarks,
    host: ManagerHost,
    music: MusicSetup,
) -> Result<DeviceSetupFlow<AppleTvSetup<N>>, CatalogError> {
    let texts = Catalog::builder().language("en_US", TEXTS).build()?;
    let setup = AppleTvSetup {
        network,
        store: store.clone(),
        lost,
        passwords,
        access,
        host,
        music,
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

/// The AirPlay password of a page, as the user entered it: nothing is trimmed. `None` for an
/// empty or missing value. A text that [`AirplayPassword::fits`] refuses gives the error text,
/// which does not contain the input.
fn read_password(values: &InputValues) -> Result<Option<AirplayPassword>, &'static str> {
    match values.get(pages::PASSWORD) {
        None | Some("") => Ok(None),
        Some(text) if AirplayPassword::fits(text) => {
            Ok(Some(AirplayPassword::from(text.to_owned())))
        }
        Some(_) => Err(error_texts::PASSWORD_TOO_LONG),
    }
}

/// The secret that ends a pairing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Secret {
    /// The PIN that the Apple TV shows.
    Pin,
    /// The AirPlay password, for an Apple TV that announces that it requires one. Such an Apple
    /// TV shows no PIN.
    Password,
}

impl Secret {
    /// The secret that the pairing with `found` ends with.
    const fn of(found: &Found) -> Self {
        if found.password_required {
            Self::Password
        } else {
            Self::Pin
        }
    }

    /// The page that asks for the secret of the Apple TV `name`.
    fn page(self, name: &str) -> Form {
        match self {
            Self::Pin => pages::pin(name),
            Self::Password => pages::password(name),
        }
    }

    /// The name of the secret in a log line.
    const fn name(self) -> &'static str {
        match self {
            Self::Pin => "PIN",
            Self::Password => "AirPlay password",
        }
    }

    /// The text of the page that asks again after a wrong secret.
    const fn again_text(self) -> &'static str {
        match self {
            Self::Pin => error_texts::NEW_PIN,
            Self::Password => error_texts::WRONG_PASSWORD,
        }
    }

    /// The text of the setup error of a wrong secret.
    const fn wrong_text(self) -> &'static str {
        match self {
            Self::Pin => error_texts::WRONG_PIN,
            Self::Password => error_texts::WRONG_PASSWORD,
        }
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
    pub const WRONG_PASSWORD: &str = "The Apple TV did not accept the AirPlay password.";
    pub const NO_PASSWORD: &str = "Enter the AirPlay password.";
    pub const PASSWORD_TOO_LONG: &str =
        "The AirPlay password is too long (255 characters at most).";
    pub const PAIRING_FAILED: &str = "The pairing with the Apple TV failed. Try again later.";
    pub const HOME_ONLY: &str = "The Apple TV allows only people of its home. Change \"Allow \
                                 Access\" in its AirPlay settings and try again.";
    pub const ENDED: &str = "The Apple TV ended the pairing. Try again.";
    pub const TIMEOUT: &str = "The Apple TV did not answer in time. Make sure it is on.";
    pub const UNREACHABLE: &str =
        "The Apple TV could not be reached. Make sure it is on and on the same network.";
    pub const NOT_FOUND: &str =
        "The Apple TV was not found. Make sure it is on and on the same network.";
    pub const SEARCH_FAILED: &str = "The search for Apple TV devices failed. Try again.";
}

/// The setup error of a failed pairing, with a text for the user. `secret` is the secret that
/// the pairing ends with: an error of a secret that the Apple TV did not accept names it. An
/// error of an Apple TV that allows only people of its home names the setting. That check comes
/// first, because it reads the whole error, also inside a pairing step.
fn setup_error(e: &ratv::Error, secret: Secret) -> SetupError {
    use error_texts as t;
    match e {
        e if e.is_access_denied() => SetupError::authorization(t::HOME_ONLY),
        e if e.is_auth() => SetupError::authorization(secret.wrong_text()),
        e if e.is_closed() => SetupError::other(t::ENDED),
        ratv::Error::PairingStep { source, .. } => setup_error(source, secret),
        ratv::Error::Hap(_) => SetupError::authorization(t::PAIRING_FAILED),
        ratv::Error::Timeout | ratv::Error::NoAnswer(_) => SetupError::timeout(t::TIMEOUT),
        ratv::Error::Io(_) | ratv::Error::NoEndpoints => {
            SetupError::connection_refused(t::UNREACHABLE)
        }
        _ => SetupError::other(Catalog::library().text("setup.error.unexpected")),
    }
}

/// Log a failed pairing and return its setup error, see [`setup_error`].
fn pairing_failed(e: &ratv::Error, secret: Secret) -> SetupError {
    warn!("pairing failed: {e}");
    setup_error(e, secret)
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
    /// The devices that need an AirPlay password, set by the links of the devices.
    passwords: PasswordMarks,
    /// The devices whose Apple TV allows only people of its home, set by the links of the
    /// devices.
    access: AccessMarks,
    /// Asks the device manager to start a device without an actor, see [`Self::to_store`], and
    /// tells it that the user entered the stored AirPlay password again, see
    /// [`Self::configure_device`].
    host: ManagerHost,
    /// The Apple Music actions of the menu.
    music: MusicSetup,
}

impl<N: Network> AppleTvSetup<N> {
    /// Start the pairing, ask for the PIN and end the pairing. The pairing ends when the
    /// returned future is dropped, for example when the setup is aborted. A wrong PIN starts a
    /// new pairing, because the Apple TV closes its PIN dialog and shows a new PIN for the next
    /// pairing. The PIN page then shows again, until the last of [`MAX_WRONG_PINS`] wrong PINs ends
    /// the setup.
    ///
    /// For an Apple TV that announces that it requires an AirPlay password, the password page
    /// takes the place of the PIN page, see [`Secret`], and the pairing ends with the entered
    /// password. A stored password is never used. A wrong password follows the rules of a wrong
    /// PIN. An empty or too long password is asked again and is not given to the network.
    /// Returns the credentials, and the password if the password page asked for it.
    ///
    /// For an Apple TV that announces that it allows only people of its home, no pairing
    /// starts and no page shows: the setup ends with [`error_texts::HOME_ONLY`].
    async fn pair_with(
        &self,
        ui: &mut SetupUi,
        found: &Found,
    ) -> Result<(Credentials, Option<AirplayPassword>), SetupError> {
        if found.home_only {
            warn!(
                "pairing not started: {} allows only people of its home",
                RemoteText(&found.name)
            );
            return Err(SetupError::authorization(error_texts::HOME_ONLY));
        }
        let endpoints = &found.endpoints;
        let at = endpoints.companion.or(endpoints.airplay);
        info!(
            "pairing with {} ({}) at {at:?}",
            RemoteText(&found.name),
            RemoteText(&found.model)
        );
        let secret = Secret::of(found);
        let mut wrong = 0;
        loop {
            let prompt = self.start_pairing(ui, found, secret, wrong > 0).await?;
            let values = if wrong == 0 {
                ui.ask(secret.page(&found.name)).await?
            } else {
                // The last asked form is the page of the secret: no other form is asked in
                // between.
                ui.ask_again(secret.again_text()).await?
            };
            let finished = match secret {
                Secret::Pin => {
                    let (pin, _) = ask_until_valid(ui, values, |values| {
                        let pin = values.get("pin").map_or("", str::trim);
                        pin_error(pin).map_or_else(|| Ok(pin.to_owned()), Err)
                    })
                    .await?;
                    self.network
                        .finish(prompt, &pin)
                        .instrument(setup_span())
                        .await
                        .map(|credentials| (credentials, None))
                }
                Secret::Password => {
                    let (password, _) = ask_until_valid(ui, values, |values| {
                        read_password(values)?.ok_or(error_texts::NO_PASSWORD)
                    })
                    .await?;
                    self.network
                        .finish_with_password(prompt, &password)
                        .instrument(setup_span())
                        .await
                        .map(|credentials| (credentials, Some(password)))
                }
            };
            match finished {
                Ok(paired) => {
                    info!("paired with {}", RemoteText(&found.name));
                    return Ok(paired);
                }
                Err(e) if e.is_auth() && wrong + 1 < MAX_WRONG_PINS => {
                    wrong += 1;
                    info!(
                        "wrong {} {wrong} of {MAX_WRONG_PINS}, pairing again: {e}",
                        secret.name()
                    );
                }
                Err(e) => return Err(pairing_failed(&e, secret)),
            }
        }
    }

    /// Start a pairing: the Apple TV shows a PIN, or it waits for its AirPlay password. While the
    /// pairing starts, a page shows that the driver connects to the Apple TV. With `after_wrong`,
    /// after a wrong PIN or a wrong AirPlay password, a start that fails for a short
    /// time (refused by the Apple TV or a network error, see [`ratv::Error::is_transient`]) is
    /// tried again. No start begins later than [`Network::pair_retry_limit`] after the first. A
    /// start that takes longer than [`Network::pair_time_limit`] in all fails with a timeout.
    /// `secret` is for the text of an error, see [`setup_error`].
    async fn start_pairing(
        &self,
        ui: &mut SetupUi,
        found: &Found,
        secret: Secret,
        after_wrong: bool,
    ) -> Result<N::Prompt, SetupError> {
        let page = Confirmation::new(format!("Connecting to {}", found.name)).id("connect");
        let step = self.network.pair_retry_step();
        let retry_limit = self.network.pair_retry_limit();
        let start = async {
            let last_start = tokio::time::Instant::now() + retry_limit;
            loop {
                match self.network.pair(found).await {
                    Err(e)
                        if after_wrong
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
            return Err(setup_error(&ratv::Error::Timeout, secret));
        };
        started.map_err(|e| pairing_failed(&e, secret))
    }

    /// `cfg` as [`checked`] gives it, for the library to store. Then ask the device manager to
    /// start the device again if it has no actor, see [`ManagerHost::start_again`]. The pairing,
    /// the pairing again, the options of a configured device and the Apple Music sign-in end
    /// with it: a setup starts a device that the driver gave up, also when it stores the same
    /// values. The settings page of [`DeviceSetup::apply_settings`] and the restore
    /// ([`DeviceSetup::check_restore`]) send the request themselves.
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
        let (credentials, password) = self.pair_with(ui, &found).await?;
        self.to_store(paired_config(
            Some(cfg),
            credentials,
            password,
            found,
            AddressField::Missing,
        ))
    }

    /// Scan the network, then show the options of a configured device. A device without an actor
    /// starts again, see [`Self::to_store`].
    ///
    /// The page has the AirPlay password field in three cases, see [`pages::configure`]. An
    /// empty field keeps the stored password, and a password that is too long is asked again.
    /// The setup makes no connect to check an entered password. Another password than the
    /// stored one is stored with the device. The stored password, entered again, changes
    /// nothing in the store, so the device manager is told with
    /// [`ManagerHost::password_stored`]. That request is sent in no other case.
    ///
    /// For a device whose Apple TV allows only people of its home, the page names the setting,
    /// see [`pages::configure`].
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
        let marked = self.passwords.contains(&cfg.key);
        let home_only = self.access.contains(&cfg.key);
        let page = pages::configure(&cfg, &found, ui.expert(), marked, home_only);
        let values = ui.ask(page).await?;
        let ((address, password), values) = ask_until_valid(ui, values, |values| {
            Ok((
                AddressField::parse(values.get("address"))?,
                read_password(values)?,
            ))
        })
        .await?;
        configure(&mut cfg, &found, &values, address);
        // Checked before the password request: no request is sent for a device that cannot be
        // stored.
        let mut cfg = checked(cfg)?;
        if let Some(password) = password {
            if cfg.airplay_password.as_ref() == Some(&password) {
                // Before the request of `to_store`: a device without an actor gets no message,
                // and its new actor tries the password at its first connect.
                self.host.password_stored(&cfg.key);
            } else {
                cfg.airplay_password = Some(password);
            }
        }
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
        let (credentials, password) = self.pair_with(ui, &found).await?;
        // The device can have changed while the PIN page or the password page was shown.
        let existing = self.store.get(&key);
        // The address page is the address field of this path.
        let field = typed.map_or(AddressField::Missing, AddressField::Entered);
        self.to_store(paired_config(existing, credentials, password, found, field))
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
    ///
    /// A device that needs an AirPlay password has a second mark, from the last
    /// [`DeviceEvent::PasswordNeeded`](crate::device::DeviceEvent::PasswordNeeded) that its link
    /// got. A device with both marks shows the mark of the rejected credentials.
    ///
    /// A device whose Apple TV allows only people of its home has a third mark, from the last
    /// [`DeviceEvent::AccessDenied`](crate::device::DeviceEvent::AccessDenied) that its link
    /// got. It shows only for a device without the other two marks.
    fn attention(&self, cfg: &DeviceConfig) -> Option<Text> {
        if self.lost.contains(&cfg.key) {
            Some(Text::from(PAIR_AGAIN))
        } else if self.passwords.contains(&cfg.key) {
            Some(Text::from(PASSWORD_NEEDED))
        } else if self.access.contains(&cfg.key) {
            Some(Text::from(CHANGE_ACCESS))
        } else {
            None
        }
    }

    /// The own actions, then the Apple Music actions, see [`MusicSetup`]. The library reads them
    /// each time it shows the menu.
    fn menu_actions(&self) -> Vec<MenuAction> {
        let mut actions = vec![
            MenuAction::for_device(CONFIGURE_DEVICE, "Configure a device"),
            MenuAction::for_device(PAIR, "Pair a device again").advanced(),
        ];
        self.music.menu_actions(&mut actions);
        actions
    }

    /// The Apple Music sign-in applies only to some devices, see [`MusicSetup`]. The other own
    /// actions apply to each device.
    fn action_applies(&self, action: &str, device: &DeviceConfig) -> bool {
        action != music::SIGN_IN_ACTION || self.music.sign_in_applies(device)
    }

    /// The developer token page changes no device. The sign-in stores the device with its new
    /// Music User Token, or without one, and starts a device without an actor again, see
    /// [`Self::to_store`].
    async fn action(
        &self,
        ui: &mut SetupUi,
        action: &str,
        device: Option<DeviceConfig>,
    ) -> Result<Option<DeviceConfig>, SetupError> {
        match (action, device) {
            (CONFIGURE_DEVICE, Some(cfg)) => self.configure_device(ui, cfg).await.map(Some),
            (PAIR, Some(cfg)) => self.pair_again(ui, cfg).await.map(Some),
            (music::TOKEN_ACTION, None) => self.music.token_page(ui).await.map(|()| None),
            (music::SIGN_IN_ACTION, Some(cfg)) => {
                let cfg = self.music.sign_in(ui, cfg).await?;
                self.to_store(cfg).map(Some)
            }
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
