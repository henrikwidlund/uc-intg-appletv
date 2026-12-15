// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::config_store::SiriMode;
use crate::config_store::tests::device;
use crate::device::local;
use crate::driver::manager::tests::{Actors, Running, fake_actors, other};
use crate::test_support::{until, until_async};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use ucr_integration::i18n::Args;
use ucr_integration_testing::{RemoteSimulator, SetupPage, SetupResult, SetupSession};

#[test]
fn pin_error_refuses_empty_and_non_digit_pins() {
    assert_eq!(Some("Missing PIN"), pin_error(""));
    for pin in ["12a4", "12 4", "１２３４", "-123"] {
        assert_eq!(
            Some("The PIN must have only digits"),
            pin_error(pin),
            "{pin}"
        );
    }
    assert_eq!(None, pin_error("0123"));
}

#[test]
fn setup_error_timeouts_and_not_read() {
    for e in [ratv::Error::Timeout, ratv::Error::NoAnswer("x")] {
        assert_eq!(SetupErrorKind::Timeout, setup_error(&e), "{e}");
    }
    for e in [ratv::Error::SendTimeout("x"), ratv::Error::QueueFull] {
        assert_eq!(SetupErrorKind::Other, setup_error(&e), "{e}");
    }
    let step = ratv::Error::PairingStep {
        step: "pair-setup M2",
        skipped: Vec::new(),
        source: Box::new(ratv::Error::SendTimeout("x")),
    };
    assert!(step.is_not_reading(), "same cause as setup_error");
    assert_eq!(SetupErrorKind::Other, setup_error(&step));
}

#[test]
fn addresses() {
    assert_eq!(None, parse_address(None).expect("ok"));
    assert_eq!(None, parse_address(Some(" ")).expect("ok"));
    assert_eq!(
        Some(IpAddr::from([192, 0, 2, 2])),
        parse_address(Some("192.0.2.2")).expect("ok")
    );
    // The error text does not contain the input.
    for text in ["tv.local", "192.0.2.2\n[a] other line", "{\"version\":1}"] {
        assert_eq!(Err("Invalid IP address"), parse_address(Some(text)));
    }
}

#[test]
fn stored_address_is_the_typed_ipv4_address_of_the_device() {
    let first = IpAddr::from([192, 0, 2, 2]);
    let second = IpAddr::from([192, 0, 2, 3]);
    let v6: IpAddr = "2001:db8::2".parse().expect("ip");
    let local: IpAddr = "fe80::1".parse().expect("ip");
    let address = |ip| Address { ip, scope_id: 0 };
    let all = [address(first), address(second), address(v6)];
    let mixed = [address(local), address(v6), address(second)];
    let link_local = [
        address(local),
        Address {
            ip: local,
            scope_id: 4,
        },
    ];
    for (addresses, typed, stored) in [
        // IPv4 is stored before IPv6, also when it is not first.
        (&mixed[..], None, Some(second)),
        (&mixed[..], Some(v6), Some(second)),
        // A link-local address is not stored.
        (&mixed[..2], None, Some(v6)),
        (&mixed[..2], Some(local), Some(v6)),
        (&link_local[..], None, None),
        (&link_local[..], Some(local), None),
        (&link_local[..], Some(first), None),
        (&all[..], None, Some(first)),
        (&all[..], Some(first), Some(first)),
        (&all[..], Some(second), Some(second)),
        // A typed IPv6 address is not stored when the device has an IPv4 address.
        (&all[..], Some(v6), Some(first)),
        // Not an address of the device.
        (&all[..], Some(IpAddr::from([192, 0, 2, 9])), Some(first)),
        (&all[2..], Some(v6), Some(v6)),
        (&all[2..], Some(first), Some(v6)),
        (&all[..0], Some(first), None),
        (&all[..0], None, None),
    ] {
        assert_eq!(
            stored,
            stored_address(addresses, typed),
            "{addresses:?} {typed:?}"
        );
    }
}

#[test]
fn again_address_keeps_an_entered_address_of_the_device() {
    let entered = IpAddr::from([192, 0, 2, 7]);
    let picked = Some(IpAddr::from([192, 0, 2, 8]));
    let has = [
        Address::from(entered),
        Address::from(IpAddr::from([192, 0, 2, 8])),
    ];
    let base = DeviceConfig {
        address: Some(entered),
        ..device()
    };
    // Manual address, the device has the address, expected.
    for (manual, addresses, expected) in [
        (true, &has[..], Some(entered)),
        (true, &has[1..], picked),
        (false, &has[..], picked),
    ] {
        let cfg = DeviceConfig {
            manual_address: manual,
            ..base.clone()
        };
        assert_eq!(expected, again_address(&cfg, addresses, picked), "{manual}");
    }
    let no_address = DeviceConfig {
        address: None,
        manual_address: true,
        ..base
    };
    assert_eq!(picked, again_address(&no_address, &has, picked));
}

fn found(id: &str, address: Option<IpAddr>, known_ids: &[&str]) -> Found {
    Found {
        id: id.into(),
        name: id.into(),
        model: String::new(),
        address,
        endpoints: Endpoints::default(),
        known_ids: known_ids.iter().map(|k| (*k).to_owned()).collect(),
    }
}

fn input(values: &[(&str, &str)]) -> InputValues {
    values.iter().copied().collect()
}

/// The options of `values` with the typed `address`.
fn options(address: Option<IpAddr>, values: &[(&str, &str)]) -> DeviceOptions {
    DeviceOptions::read(&input(values), address)
}

#[test]
fn configure_sets_the_address() {
    let base = device();
    let stored = base.address;
    let typed = IpAddr::from([192, 0, 2, 7]);
    let seen = IpAddr::from([192, 0, 2, 8]);
    let list = [
        found("same", Some(seen), &["UUID-1"]),
        found("bare", None, &["BARE-1"]),
        found("other", Some(seen), &["OTHER-1"]),
    ];
    let manual = DeviceConfig {
        manual_address: true,
        ..base.clone()
    };
    // Start, typed address, chosen device, stored address, manual address.
    for (start, address, device, expected, is_manual) in [
        (&base, None, "", stored, false),
        // An empty address field ends the manual address. The address stays.
        (&manual, None, "", stored, false),
        (&base, Some(typed), "", Some(typed), true),
        // The typed address comes before the address of the chosen device.
        (&base, Some(typed), "same", Some(typed), true),
        (&manual, Some(typed), "same", Some(typed), true),
        // The Apple TV of the device itself keeps the stored address.
        (&base, None, "same", stored, false),
        (&manual, None, "same", stored, false),
        // Another Apple TV gives its address, unless an address is typed.
        (&base, None, "other", Some(seen), false),
        (&manual, None, "other", Some(seen), false),
        (&base, Some(typed), "other", Some(typed), true),
        // Another Apple TV without an address, or an unknown choice, keeps the address.
        (&base, None, "bare", stored, false),
        (&base, None, "unknown", stored, false),
    ] {
        let mut cfg = start.clone();
        configure(&mut cfg, &list, &options(address, &[("device", device)]));
        let case = format!("{address:?} {device:?} manual {}", start.manual_address);
        assert_eq!(expected, cfg.address, "{case}");
        assert_eq!(is_manual, cfg.manual_address, "{case}");
        // Another Apple TV gives its ids. Nothing else changes.
        let linked = list.iter().find(|f| f.id == device && f.id != "same");
        let known_ids = linked.map_or(&start.known_ids, |f| &f.known_ids);
        assert_eq!(known_ids, &cfg.known_ids, "{case}");
        let rest = DeviceConfig {
            address: start.address,
            manual_address: start.manual_address,
            known_ids: start.known_ids.clone(),
            ..cfg
        };
        assert_eq!(*start, rest, "{case}");
    }
}

#[test]
fn configure_links_the_chosen_device_and_sets_the_options() {
    let base = device();
    let list = [
        found("same", None, &["UUID-1", "UUID-9"]),
        found("new", None, &["NEW-1", "NEW-2"]),
    ];
    for (device, known_ids) in [
        // A device that matches keeps the stored identifiers.
        ("same", base.known_ids.clone()),
        ("new", vec!["NEW-1".to_owned(), "NEW-2".to_owned()]),
        ("", base.known_ids.clone()),
        ("other", base.known_ids.clone()),
    ] {
        let mut cfg = base.clone();
        configure(&mut cfg, &list, &options(None, &[("device", device)]));
        assert_eq!(known_ids, cfg.known_ids, "{device:?}");
        assert_eq!(base.pairing_id, cfg.pairing_id, "{device:?}");
        assert_eq!(base.key, cfg.key, "{device:?}");
    }

    // A missing value keeps the volume option.
    for (start, value, expected) in [
        (true, None, true),
        (false, None, false),
        (true, Some("false"), false),
        (false, Some("true"), true),
    ] {
        let mut cfg = DeviceConfig {
            global_volume: start,
            ..base.clone()
        };
        let values = value.map_or_default(|v| vec![("global_volume", v)]);
        configure(&mut cfg, &list, &options(None, &values));
        assert_eq!(expected, cfg.global_volume, "{start} {value:?}");
    }

    // A missing or unknown value keeps the Siri mode.
    for (value, expected) in [
        (None, SiriMode::Mrp),
        (Some("x"), SiriMode::Mrp),
        (Some("auto"), SiriMode::Auto),
    ] {
        let mut cfg = DeviceConfig {
            siri_mode: SiriMode::Mrp,
            ..base.clone()
        };
        let values = value.map_or_default(|v| vec![("siri_mode", v)]);
        configure(&mut cfg, &list, &options(None, &values));
        assert_eq!(expected, cfg.siri_mode, "{value:?}");
    }
}

#[test]
fn matching_config_prefers_the_pairing_id() {
    let exact = device();
    let mut linked = exact.clone();
    linked.pairing_id = "11:22:33:44:55:66".into();
    linked.key = device_key(&linked.pairing_id);
    let mut other = exact.clone();
    other.pairing_id = "99:99:99:99:99:99".into();
    other.known_ids = vec!["OTHER".into()];
    let found = Found {
        id: exact.pairing_id.clone(),
        name: "Living Room".into(),
        model: String::new(),
        address: None,
        endpoints: Endpoints::default(),
        known_ids: vec![exact.pairing_id.clone(), "UUID-1".into()],
    };
    let configs = [linked.clone(), other.clone(), exact.clone()];
    assert_eq!(Some(&exact), matching_config(configs.iter(), &found));
    let configs = [other.clone(), linked.clone()];
    assert_eq!(Some(&linked), matching_config(configs.iter(), &found));
    let mut linked2 = linked.clone();
    linked2.pairing_id = "00:11:22:33:44:55".into();
    linked2.key = device_key(&linked2.pairing_id);
    let configs = [linked.clone(), linked2.clone()];
    assert_eq!(Some(&linked2), matching_config(configs.iter(), &found));
    let configs = [linked2.clone(), linked];
    assert_eq!(Some(&linked2), matching_config(configs.iter(), &found));
    assert_eq!(None, matching_config(std::iter::once(&other), &found));
}

/// Only another found Apple TV changes the ids, and the address without a manual address. The
/// Apple TV of the device, an empty, missing or unknown choice keep them.
#[test]
fn configure_links_only_another_apple_tv() {
    let cfg = device();
    let found = [found_again(), new_found()];
    for values in [
        &[("device", "UUID-1")][..],
        &[("device", "")],
        &[],
        &[("device", "unknown")],
    ] {
        let mut changed = cfg.clone();
        configure(&mut changed, &found, &options(None, values));
        assert_eq!(cfg, changed, "{values:?}");
    }
    let other = [("device", "02:00:00:00:00:02")];
    let mut changed = cfg.clone();
    configure(&mut changed, &found, &options(None, &other));
    assert_eq!(new_found().known_ids, changed.known_ids);
    assert_eq!(new_found().address, changed.address);
    // A typed address comes before the address of the Apple TV.
    let typed = Some(IpAddr::from([192, 0, 2, 50]));
    let mut changed = cfg;
    configure(&mut changed, &found, &options(typed, &other));
    assert_eq!(new_found().known_ids, changed.known_ids);
    assert_eq!(typed, changed.address);
    assert!(changed.manual_address);
}

#[test]
fn page_settings_keep_missing_values() {
    let current = DriverSettings { debug_log: true };
    assert_eq!(current, page_settings(&input(&[]), current));
    let changed = DriverSettings { debug_log: false };
    // A field that is not a driver setting is ignored.
    let page = input(&[("siri_mode", "auto"), ("debug_log", "false")]);
    assert_eq!(changed, page_settings(&page, current));
}

// The `#[proptest]` macro writes paths that the lint finds too long.
#[allow(unused_qualifications)]
mod props {
    use super::super::{parse_address, parse_bool};
    use proptest::prelude::*;
    use std::net::IpAddr;
    use test_strategy::proptest;

    /// An address with white space around it is read.
    #[proptest]
    fn address_round_trip(ip: IpAddr, #[strategy("\\s{0,3}")] pad: String) {
        let text = format!("{pad}{ip}{pad}");
        prop_assert_eq!(Ok(Some(ip)), parse_address(Some(&text)));
    }

    /// Any text: an address, nothing, or an error. No panic.
    #[proptest]
    fn address_matches_std(text: String) {
        let trimmed = text.trim();
        let expected = if trimmed.is_empty() {
            Some(None)
        } else {
            trimmed.parse::<IpAddr>().ok().map(Some)
        };
        prop_assert_eq!(expected, parse_address(Some(&text)).ok());
    }

    /// `true`, texts close to it, and `false`.
    const BOOLS: &[&str] = &["true", "True", " true", "false"];

    /// Only `true` is true. A missing value gives the default.
    #[proptest]
    fn bool_only_true(
        #[strategy(prop_oneof![
            prop::sample::select(BOOLS).prop_map(str::to_owned),
            any::<String>(),
        ])]
        value: String,
        default: bool,
    ) {
        prop_assert_eq!(value == "true", parse_bool(Some(&value), default));
        prop_assert_eq!(default, parse_bool(None, default));
    }
}

/// Sets the flag when it is dropped.
struct DropFlag(Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// What [`FakeNetwork::pair`] does.
#[derive(Clone, Default)]
enum Pairing {
    #[default]
    Ok,
    /// Does not end. The flag is set when the pairing is dropped.
    Pending(Arc<AtomicBool>),
    /// Fails with a timeout.
    Fail,
}

/// Apple TVs for the flow, without a network.
#[derive(Default)]
struct FakeNetwork {
    /// The result of each scan.
    found: Mutex<Vec<Found>>,
    /// Each scan and each search for a configured device fails.
    fail_scan: AtomicBool,
    /// The result of each search for a configured device.
    again: Mutex<Option<Found>>,
    pairing: Mutex<Pairing>,
    /// The number of started pairings.
    pairs: AtomicUsize,
    /// The PINs that were sent.
    pins: Mutex<Vec<String>>,
    /// Each end of a pairing fails.
    fail_finish: AtomicBool,
}

impl Network for Arc<FakeNetwork> {
    type Prompt = ();

    fn scan(
        &self,
        _: Option<IpAddr>,
    ) -> impl Future<Output = Result<Vec<Found>, ratv::Error>> + Send {
        std::future::ready(if self.fail_scan.load(Ordering::Relaxed) {
            Err(ratv::Error::Timeout)
        } else {
            Ok(self.found.lock().expect("lock").clone())
        })
    }

    fn find(
        &self,
        _: &DeviceConfig,
    ) -> impl Future<Output = Result<Option<Found>, ratv::Error>> + Send {
        std::future::ready(if self.fail_scan.load(Ordering::Relaxed) {
            Err(ratv::Error::Timeout)
        } else {
            Ok(self.again.lock().expect("lock").clone())
        })
    }

    async fn pair(&self, _: &Found) -> Result<(), ratv::Error> {
        let pairing = self.pairing.lock().expect("lock").clone();
        self.pairs.fetch_add(1, Ordering::Relaxed);
        match pairing {
            Pairing::Ok => Ok(()),
            Pairing::Pending(flag) => {
                let _flag = DropFlag(flag);
                std::future::pending().await
            }
            Pairing::Fail => Err(ratv::Error::Timeout),
        }
    }

    fn finish(
        &self,
        (): (),
        pin: &str,
    ) -> impl Future<Output = Result<Credentials, ratv::Error>> + Send {
        self.pins.lock().expect("lock").push(pin.to_owned());
        std::future::ready(if self.fail_finish.load(Ordering::Relaxed) {
            Err(std::io::Error::from(std::io::ErrorKind::ConnectionReset).into())
        } else {
            Ok(new_credentials())
        })
    }
}

/// The credentials of a new pairing.
fn new_credentials() -> Credentials {
    let text = format!("{}:{}:4343:4444", "c3".repeat(32), "d4".repeat(32));
    text.parse().expect("credentials")
}

/// A driver with the setup flow on a [`FakeNetwork`], and a manager with fake actors. Run it on
/// a `LocalSet`.
struct Setup {
    running: Running,
    network: Arc<FakeNetwork>,
    actors: Actors,
}

// The fake actors are in an `Rc`.
#[allow(clippy::future_not_send)]
impl Setup {
    /// A driver with `devices` in the configuration directory of the test `name`. A scan finds
    /// `found`.
    async fn start(name: &str, devices: &[&DeviceConfig], found: Vec<Found>) -> Self {
        let (actors, start) = fake_actors();
        let network = Arc::<FakeNetwork>::default();
        *network.found.lock().expect("lock") = found;
        let name = format!("setup-{name}");
        let running = Running::start_with(&name, devices, &[], start, Arc::clone(&network)).await;
        Self {
            running,
            network,
            actors,
        }
    }

    async fn remote(&self) -> RemoteSimulator {
        self.running.driver.remote().await
    }

    /// The stored devices.
    fn stored(&self) -> Vec<DeviceConfig> {
        self.running.devices.all()
    }

    /// The keys of the stored devices.
    fn keys(&self) -> Vec<String> {
        self.stored().into_iter().map(|c| c.key).collect()
    }

    fn settings(&self) -> DriverSettings {
        self.running.host.settings()
    }

    fn set_pairing(&self, pairing: Pairing) {
        *self.network.pairing.lock().expect("lock") = pairing;
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.running.dir);
    }
}

/// An Apple TV that is not configured.
fn new_found() -> Found {
    Found {
        id: "02:00:00:00:00:02".into(),
        name: "Bedroom".into(),
        model: String::new(),
        address: Some(IpAddr::from([192, 0, 2, 8])),
        endpoints: Endpoints::default(),
        known_ids: vec!["02:00:00:00:00:02".into()],
    }
}

/// The Apple TV of [`device`], found by a known id with a new address.
fn found_again() -> Found {
    Found {
        id: "UUID-1".into(),
        name: "Living Room".into(),
        model: String::new(),
        address: Some(IpAddr::from([192, 0, 2, 9])),
        endpoints: Endpoints::default(),
        known_ids: vec!["UUID-1".into(), "NEW-ID".into()],
    }
}

/// Starts a setup. The library shows no first page.
async fn start(remote: &mut RemoteSimulator, reconfigure: bool) -> SetupSession<'_> {
    remote
        .start_setup(reconfigure, json!({}))
        .await
        .expect("a setup")
}

/// The next page, which must have the title.
async fn page(setup: &mut SetupSession<'_>, title: &str) -> SetupPage {
    setup.expect_page(title).await.expect("the page")
}

/// Answers the page and returns the next page, which must have the title.
async fn answer(setup: &mut SetupSession<'_>, values: Value, title: &str) -> SetupPage {
    setup.answer(values).await.expect("answered");
    page(setup, title).await
}

/// Answers the page and returns the result of the setup.
async fn last(setup: &mut SetupSession<'_>, values: Value) -> SetupResult {
    setup.answer(values).await.expect("answered");
    setup.expect_result().await.expect("a result")
}

/// The value of a field of a page, as a text.
fn field_value<'a>(page: &'a SetupPage, id: &str) -> &'a Value {
    let field = &page.field(id).expect("the field")["field"];
    let (_, kind) = field
        .as_object()
        .and_then(|f| f.iter().next())
        .expect("kind");
    &kind["value"]
}

/// A first setup up to the PIN page of the found Apple TV with the key `key`.
async fn to_pin_page(setup: &mut SetupSession<'_>, key: &str) {
    let search = page(setup, SEARCH).await;
    assert_eq!(["info", "address"], search.field_ids().as_slice());
    assert_eq!("IP address (optional)", field_label(&search, "address"));
    let choice = answer(setup, json!({ "address": "" }), CHOICE).await;
    assert!(choice.items("choice").contains(&key), "{choice:?}");
    assert_eq!("Apple TV", field_label(&choice, "choice"));
    answer(setup, json!({ "choice": key }), PIN).await;
}

const SEARCH: &str = "Search for Apple TV";
const CHOICE: &str = "Choose your Apple TV";
const PIN: &str = "Enter the PIN";
const DEVICE: &str = "Apple TV settings";
const MENU: &str = "What do you want to do?";
/// The options page of [`device`], with its name.
const OPTIONS: &str = "Configure Living Room";

/// The label of a field of a page.
fn field_label<'a>(page: &'a SetupPage, id: &str) -> &'a Value {
    &page.field(id).expect("the field")["label"]["en"]
}

/// Each own text has a key of the library and replaces its text. A text with a placeholder of
/// the library keeps it.
#[test]
fn own_texts_replace_library_texts() {
    fn leaves(prefix: &str, value: &Value, out: &mut Vec<(String, String)>) {
        match value {
            Value::Object(map) => {
                for (k, v) in map {
                    let key = if prefix.is_empty() {
                        k.clone()
                    } else {
                        format!("{prefix}.{k}")
                    };
                    leaves(&key, v, out);
                }
            }
            Value::String(text) => out.push((prefix.to_owned(), text.clone())),
            other => panic!("{prefix}: {other}"),
        }
    }
    let mut own = Vec::new();
    leaves("", &serde_json::from_str(TEXTS).expect("json"), &mut own);
    assert!(own.len() > 10, "{own:?}");
    let library = Catalog::library();
    let texts = Catalog::builder()
        .language("en_US", TEXTS)
        .build()
        .expect("texts")
        .over(&library);
    let values = [("name", "@name@"), ("line", "7771"), ("column", "7772")];
    let args = Args::new()
        .with("name", "@name@")
        .with("line", 7771_usize)
        .with("column", 7772_usize);
    for (key, text) in &own {
        let base = library.format(key, &args);
        let base = base.get("en").expect("english");
        assert_ne!(key, base, "not a library key");
        let mut expected = text.clone();
        for (name, value) in values {
            let placeholder = format!("{{{name}}}");
            assert_eq!(
                base.contains(value),
                text.contains(&placeholder),
                "{key}: {name}"
            );
            expected = expected.replace(&placeholder, value);
        }
        assert_eq!(
            Some(expected.as_str()),
            texts.format(key, &args).get("en"),
            "{key}"
        );
    }
}

#[test]
fn own_actions_have_no_library_id() {
    let library = [
        "add",
        "configure",
        "remove",
        "reset",
        "backup_restore",
        "log_level",
    ];
    for id in [CONFIGURE_DEVICE, PAIR, DRIVER_SETTINGS] {
        assert!(!library.contains(&id), "{id}");
    }
}

#[tokio::test]
async fn invalid_input_shows_the_page_again() {
    local(async {
        let setup = Setup::start("invalid-input", &[], Vec::new()).await;
        let mut a = setup.remote().await;
        let mut b = setup.remote().await;
        let mut session = start(&mut a, false).await;
        page(&mut session, SEARCH).await;

        // Another Remote cannot send input.
        let data = json!({ "input_values": { "address": "" } });
        let other = b.request("set_driver_user_data", Some(data)).await;
        assert_eq!(400, other.expect("an answer")["code"]);

        for text in ["no-ip", "also-no-ip"] {
            let again = answer(&mut session, json!({ "address": text }), SEARCH).await;
            assert_eq!(Some("INVALID_INPUT"), again.error(), "{again:?}");
            assert_eq!(Some("Invalid IP address"), again.error_message());
        }
        // Nothing found: the search page again.
        let again = answer(&mut session, json!({ "address": "" }), SEARCH).await;
        assert_eq!(Some("No device was found."), again.error_message());
    })
    .await;
}

/// A first setup pairs the chosen Apple TV, shows its options, and replaces the configured
/// devices. The page has no driver settings: a debug log value is ignored.
#[tokio::test]
async fn a_first_setup_pairs_and_replaces_the_devices() {
    local(async {
        let cfg = device();
        let setup = Setup::start("first", &[&cfg], vec![new_found()]).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, false).await;
        let key = device_key(&new_found().id);
        to_pin_page(&mut session, &key).await;
        let options = answer(&mut session, json!({ "pin": "0123" }), DEVICE).await;
        assert_eq!(
            ["address", "global_volume", "siri_mode"],
            options.field_ids().as_slice()
        );
        assert_eq!("", field_value(&options, "address"));
        assert_eq!(
            "IP address (leave empty to search the network)",
            field_label(&options, "address")
        );
        assert_eq!(true, *field_value(&options, "global_volume"));
        assert_eq!("auto", field_value(&options, "siri_mode"));
        let values = json!({
            "address": "",
            "global_volume": "false",
            "debug_log": "true",
            "siri_mode": "mrp",
        });
        assert_eq!(SetupResult::Completed, last(&mut session, values).await);
        let expected = DeviceConfig {
            pairing_id: new_found().id,
            key: key.clone(),
            name: "Bedroom".into(),
            known_ids: new_found().known_ids,
            address: new_found().address,
            manual_address: false,
            credentials: new_credentials(),
            global_volume: false,
            siri_mode: SiriMode::Mrp,
        };
        assert_eq!(vec![expected], setup.stored());
        assert_eq!(DriverSettings::default(), setup.settings());
        assert_eq!(
            ["0123"],
            setup.network.pins.lock().expect("lock").as_slice()
        );
        until_async(
            "the new device",
            async || setup.running.host.devices().await.len(),
            |n| *n == 1,
        )
        .await;
        assert!(setup.running.device(&key).await.is_some());
    })
    .await;
}

/// With a typed address, the one Apple TV there is paired without the choice page. The
/// address is the entered address of the device.
#[tokio::test]
async fn a_typed_address_is_entered_for_the_device() {
    local(async {
        let setup = Setup::start("typed", &[], vec![new_found()]).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, false).await;
        page(&mut session, SEARCH).await;
        answer(&mut session, json!({ "address": " 192.0.2.8 " }), PIN).await;
        let options = answer(&mut session, json!({ "pin": "1234" }), DEVICE).await;
        assert_eq!("192.0.2.8", field_value(&options, "address"));
        // A bad address shows the page again.
        let again = answer(&mut session, json!({ "address": "x" }), DEVICE).await;
        assert_eq!(Some("Invalid IP address"), again.error_message());
        // Missing fields keep their values.
        assert_eq!(SetupResult::Completed, last(&mut session, json!({})).await);
        let stored = setup.stored();
        assert!(stored[0].manual_address && stored[0].global_volume);
        assert_eq!(SiriMode::Auto, stored[0].siri_mode);
        assert_eq!(new_found().address, stored[0].address);
        assert_eq!(DriverSettings::default(), setup.settings());
    })
    .await;
}

/// A first setup and a reset keep the devices until a device is paired. The menu has the own
/// actions and no library `configure`.
#[tokio::test]
async fn first_setup_and_reset_keep_the_devices_until_a_device_is_paired() {
    local(async {
        let cfg = device();
        let setup = Setup::start("keep-devices", &[&cfg], vec![new_found()]).await;
        let mut remote = setup.remote().await;
        let key = device_key(&new_found().id);

        // A first setup that is aborted at the PIN page keeps the device.
        let mut session = start(&mut remote, false).await;
        to_pin_page(&mut session, &key).await;
        session.abort().await.expect("abort");

        // A reset keeps the device until a device is paired.
        let mut session = start(&mut remote, true).await;
        let menu = page(&mut session, MENU).await;
        assert_eq!(
            [
                "add",
                "remove",
                "reset",
                "backup_restore",
                CONFIGURE_DEVICE,
                PAIR,
                DRIVER_SETTINGS
            ],
            menu.items("action").as_slice()
        );
        assert_eq!("add", field_value(&menu, "action"));
        answer(&mut session, json!({ "action": "reset" }), SEARCH).await;
        session.abort().await.expect("abort");

        assert_eq!(vec![cfg.clone()], setup.stored());
        assert_eq!(Some(cfg.clone()), setup.running.device(&cfg.key).await);
    })
    .await;
}

/// A first setup of a configured Apple TV keeps its key, name, volume option and Siri mode.
#[tokio::test]
async fn a_first_setup_of_a_configured_apple_tv_keeps_its_key() {
    local(async {
        let cfg = DeviceConfig {
            global_volume: false,
            siri_mode: SiriMode::Mrp,
            ..device()
        };
        let setup = Setup::start("first-again", &[&cfg], vec![found_again()]).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, false).await;
        to_pin_page(&mut session, &cfg.key).await;
        let options = answer(&mut session, json!({ "pin": "1234" }), DEVICE).await;
        assert_eq!(false, *field_value(&options, "global_volume"));
        assert_eq!("mrp", field_value(&options, "siri_mode"));
        assert_eq!(SetupResult::Completed, last(&mut session, json!({})).await);
        let expected = DeviceConfig {
            known_ids: found_again().known_ids,
            address: found_again().address,
            credentials: new_credentials(),
            ..cfg
        };
        assert_eq!(vec![expected], setup.stored());
    })
    .await;
}

/// The own action `pair` keeps the changes of the stored device from during the PIN page.
#[tokio::test]
async fn pairing_again_keeps_device_changes_from_during_the_pin_page() {
    local(async {
        let cfg = device();
        let setup = Setup::start("pair-again-changed", &[&cfg], Vec::new()).await;
        *setup.network.again.lock().expect("lock") = Some(found_again());
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, true).await;
        page(&mut session, MENU).await;
        answer(&mut session, json!({ "action": PAIR }), PIN).await;
        setup
            .running
            .devices
            .update(&cfg.key, |c| {
                c.name = "Renamed".into();
                c.global_volume = false;
            })
            .await
            .expect("stored");
        let result = last(&mut session, json!({ "pin": "1234" })).await;
        assert_eq!(SetupResult::Completed, result);
        let stored = setup.running.devices.get(&cfg.key).expect("stored");
        assert_eq!("Renamed", stored.name);
        assert!(!stored.global_volume);
        assert_eq!(new_credentials(), stored.credentials);
    })
    .await;
}

/// A first setup of a configured Apple TV keeps a name that the device found while the device
/// page was shown.
#[tokio::test]
async fn the_device_page_keeps_a_found_name() {
    local(async {
        let cfg = device();
        let setup = Setup::start("device-page-name", &[&cfg], vec![found_again()]).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, false).await;
        to_pin_page(&mut session, &cfg.key).await;
        answer(&mut session, json!({ "pin": "1234" }), DEVICE).await;
        setup
            .running
            .devices
            .update(&cfg.key, |c| c.name = "Renamed".into())
            .await
            .expect("stored");
        assert_eq!(SetupResult::Completed, last(&mut session, json!({})).await);
        let stored = setup.running.devices.get(&cfg.key).expect("stored");
        assert_eq!("Renamed", stored.name);
        assert_eq!(new_credentials(), stored.credentials);
    })
    .await;
}

#[tokio::test]
async fn pairing_again_keeps_the_key_and_name() {
    local(async {
        let cfg = DeviceConfig {
            manual_address: true,
            siri_mode: SiriMode::Mrp,
            ..device()
        };
        let setup = Setup::start("pair-again", &[&cfg], Vec::new()).await;
        *setup.network.again.lock().expect("lock") = Some(found_again());
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, true).await;
        page(&mut session, MENU).await;
        // One device: no device page.
        let pin = answer(&mut session, json!({ "action": PAIR }), PIN).await;
        let label = &pin.field("pin").expect("pin")["label"]["en"];
        assert_eq!("Enter the PIN shown on Living Room", label);
        assert_eq!(
            SetupResult::Completed,
            last(&mut session, json!({ "pin": "1234" })).await
        );
        let expected = DeviceConfig {
            known_ids: found_again().known_ids,
            address: found_again().address,
            credentials: new_credentials(),
            ..cfg.clone()
        };
        assert_eq!(vec![expected.clone()], setup.stored());
        until_async(
            "the new configuration",
            async || setup.running.device(&cfg.key).await,
            |d| d.as_ref() == Some(&expected),
        )
        .await;
        assert_eq!(1, setup.actors.borrow().len());

        // Not found: the setup ends.
        *setup.network.again.lock().expect("lock") = None;
        let mut session = start(&mut remote, true).await;
        page(&mut session, MENU).await;
        let result = last(&mut session, json!({ "action": PAIR })).await;
        assert_eq!(SetupResult::Failed("NOT_FOUND".into()), result);
    })
    .await;
}

/// A change of the stored device while the options page is shown stays: the page changes
/// only its options. The Apple TV of the device itself keeps the stored ids and address.
#[tokio::test]
async fn configure_keeps_device_changes_from_during_the_page() {
    local(async {
        let cfg = device();
        let setup = Setup::start("configure", &[&cfg], vec![found_again()]).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, true).await;
        page(&mut session, MENU).await;
        let options = answer(&mut session, json!({ "action": CONFIGURE_DEVICE }), OPTIONS).await;
        // The device itself is found: no item that keeps the identifiers.
        assert_eq!(vec!["UUID-1"], options.items("device"));
        assert_eq!("UUID-1", field_value(&options, "device"));
        assert_eq!(
            "IP address (leave empty to search the network)",
            field_label(&options, "address")
        );
        let moved = Some(IpAddr::from([192, 0, 2, 77]));
        setup
            .running
            .devices
            .update(&cfg.key, |c| {
                c.name = "Renamed".into();
                c.address = moved;
            })
            .await
            .expect("stored");
        let again = answer(&mut session, json!({ "address": "bad" }), OPTIONS).await;
        assert_eq!(Some("Invalid IP address"), again.error_message());
        assert_eq!("auto", field_value(&again, "siri_mode"));
        let values = json!({
            "device": "UUID-1",
            "address": "",
            "global_volume": "false",
            "siri_mode": "mrp",
        });
        assert_eq!(SetupResult::Completed, last(&mut session, values).await);
        let expected = DeviceConfig {
            name: "Renamed".into(),
            address: moved,
            global_volume: false,
            siri_mode: SiriMode::Mrp,
            ..cfg
        };
        assert_eq!(vec![expected], setup.stored());
    })
    .await;
}

/// The options page offers the device itself and the Apple TVs that are not configured. A
/// chosen Apple TV links the device to its ids. The options change only that device.
#[tokio::test]
async fn options_page_hides_apple_tvs_of_other_devices() {
    local(async {
        let (cfg, den) = (device(), other());
        let den_found = Found {
            id: den.pairing_id.clone(),
            known_ids: vec![den.pairing_id.clone()],
            ..new_found()
        };
        let found = vec![found_again(), den_found, new_found()];
        let setup = Setup::start("options", &[&cfg, &den], found).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, true).await;
        page(&mut session, MENU).await;
        let devices = answer(
            &mut session,
            json!({ "action": CONFIGURE_DEVICE }),
            "Configure a device",
        )
        .await;
        assert_eq!(
            vec![cfg.key.as_str(), den.key.as_str()],
            devices.items("device")
        );
        assert_eq!("Choose an Apple TV", field_label(&devices, "device"));
        let options = answer(&mut session, json!({ "device": cfg.key }), OPTIONS).await;
        assert_eq!(vec!["UUID-1", "02:00:00:00:00:02"], options.items("device"));
        let values = json!({ "device": "02:00:00:00:00:02", "address": "", "siri_mode": "mrp" });
        assert_eq!(SetupResult::Completed, last(&mut session, values).await);
        let stored = setup.running.devices.get(&cfg.key).expect("stored");
        assert_eq!(new_found().known_ids, stored.known_ids);
        assert_eq!(new_found().address, stored.address);
        assert_eq!(SiriMode::Mrp, stored.siri_mode);
        assert_eq!(Some(den.clone()), setup.running.devices.get(&den.key));
    })
    .await;
}

/// When the device itself is not found, the list of the options page ends with a selected item
/// that keeps the identifiers. The other options are saved.
#[tokio::test]
async fn options_page_keeps_the_ids_of_a_device_that_is_not_found() {
    local(async {
        let cfg = device();
        let setup = Setup::start("options-not-found", &[&cfg], vec![new_found()]).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, true).await;
        page(&mut session, MENU).await;
        let options = answer(&mut session, json!({ "action": CONFIGURE_DEVICE }), OPTIONS).await;
        assert_eq!(vec!["02:00:00:00:00:02", ""], options.items("device"));
        assert_eq!("", field_value(&options, "device"));
        assert_eq!("Apple TV on the network", field_label(&options, "device"));
        let items = &options.field("device").expect("the list")["field"]["dropdown"]["items"];
        assert_eq!("Not in the list: no change", items[1]["label"]["en"]);
        let values = json!({ "device": "", "address": "", "global_volume": "false" });
        assert_eq!(SetupResult::Completed, last(&mut session, values).await);
        let expected = DeviceConfig {
            global_volume: false,
            ..cfg
        };
        assert_eq!(vec![expected], setup.stored());
    })
    .await;
}

/// Without a found Apple TV, the options page has no list. The answer without it keeps the
/// identifiers and saves the other options.
#[tokio::test]
async fn options_page_without_found_apple_tvs_has_no_list() {
    local(async {
        let cfg = device();
        let setup = Setup::start("options-none", &[&cfg], Vec::new()).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, true).await;
        page(&mut session, MENU).await;
        let options = answer(&mut session, json!({ "action": CONFIGURE_DEVICE }), OPTIONS).await;
        assert_eq!(
            ["address", "global_volume", "siri_mode"],
            options.field_ids().as_slice()
        );
        let values = json!({ "address": "192.0.2.50", "siri_mode": "mrp" });
        assert_eq!(SetupResult::Completed, last(&mut session, values).await);
        let expected = DeviceConfig {
            address: Some(IpAddr::from([192, 0, 2, 50])),
            manual_address: true,
            siri_mode: SiriMode::Mrp,
            ..cfg
        };
        assert_eq!(vec![expected], setup.stored());
    })
    .await;
}

/// When only Apple TVs of other configured devices are found, the options page has no list.
#[tokio::test]
async fn options_page_without_apple_tvs_to_link_has_no_list() {
    local(async {
        let (cfg, den) = (device(), other());
        let den_found = Found {
            id: den.pairing_id.clone(),
            known_ids: vec![den.pairing_id.clone()],
            ..new_found()
        };
        let setup = Setup::start("options-others", &[&cfg, &den], vec![den_found]).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, true).await;
        page(&mut session, MENU).await;
        answer(
            &mut session,
            json!({ "action": CONFIGURE_DEVICE }),
            "Configure a device",
        )
        .await;
        let options = answer(&mut session, json!({ "device": cfg.key }), OPTIONS).await;
        assert_eq!(
            ["address", "global_volume", "siri_mode"],
            options.field_ids().as_slice()
        );
        session.abort().await.expect("abort");
    })
    .await;
}

#[tokio::test]
async fn abort_stops_the_pairing() {
    local(async {
        let setup = Setup::start("abort-pairing", &[], vec![new_found()]).await;
        let flag = Arc::new(AtomicBool::new(false));
        setup.set_pairing(Pairing::Pending(flag.clone()));
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, false).await;
        page(&mut session, SEARCH).await;
        let key = device_key(&new_found().id);
        answer(&mut session, json!({ "address": "" }), CHOICE).await;
        session
            .answer(json!({ "choice": key }))
            .await
            .expect("sent");
        until("the start of the pairing", || {
            setup.network.pairs.load(Ordering::Relaxed) == 1
        })
        .await;
        session.abort().await.expect("abort");
        until("the end of the pairing", || flag.load(Ordering::Relaxed)).await;
        assert_eq!(Vec::<DeviceConfig>::new(), setup.stored());
    })
    .await;
}

#[tokio::test]
async fn an_aborted_pairing_is_never_saved() {
    local(async {
        let cfg = device();
        let setup = Setup::start("abort-pin", &[&cfg], vec![new_found()]).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, false).await;
        to_pin_page(&mut session, &device_key(&new_found().id)).await;
        session
            .answer(json!({ "pin": "1234" }))
            .await
            .expect("sent");
        // The device page waits.
        page(&mut session, DEVICE).await;
        let values = json!({ "address": "x", "siri_mode": "mrp" });
        answer(&mut session, values, DEVICE).await;
        session.abort().await.expect("abort");
        no_setup_event(&mut remote, Duration::from_millis(200)).await;
        assert_eq!(vec![cfg], setup.stored());
        assert_eq!(DriverSettings::default(), setup.settings());
    })
    .await;
}

#[tokio::test]
async fn pin_is_checked_and_keeps_a_leading_zero() {
    local(async {
        let setup = Setup::start("pin", &[], vec![new_found()]).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, false).await;
        to_pin_page(&mut session, &device_key(&new_found().id)).await;
        for (pin, message) in [
            ("", "Missing PIN"),
            ("12a4", "The PIN must have only digits"),
        ] {
            let again = answer(&mut session, json!({ "pin": pin }), PIN).await;
            assert_eq!(Some(message), again.error_message(), "{pin:?}");
        }
        answer(&mut session, json!({ "pin": " 0123 " }), DEVICE).await;
        assert_eq!(
            ["0123"],
            setup.network.pins.lock().expect("lock").as_slice()
        );
    })
    .await;
}

#[tokio::test]
async fn settings_action_changes_the_settings() {
    local(async {
        // The action needs no device.
        let setup = Setup::start("settings", &[], Vec::new()).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, true).await;
        let menu = page(&mut session, MENU).await;
        assert_eq!(
            ["add", "backup_restore", DRIVER_SETTINGS],
            menu.items("action").as_slice()
        );
        let page = answer(
            &mut session,
            json!({ "action": DRIVER_SETTINGS }),
            "Driver settings",
        )
        .await;
        assert_eq!(["debug_log"], page.field_ids().as_slice());
        let result = last(&mut session, json!({ "debug_log": "true" })).await;
        assert_eq!(SetupResult::Completed, result);
        let expected = DriverSettings { debug_log: true };
        assert_eq!(expected, setup.settings());
        // The settings file is written before the directory is removed.
        setup.running.files.flush().await;
    })
    .await;
}

/// When a device is added, a found Apple TV that is configured has the key of its device and
/// is not offered.
#[tokio::test]
async fn add_shows_only_devices_that_are_not_configured() {
    local(async {
        let cfg = device();
        let found = vec![found_again(), new_found()];
        let setup = Setup::start("add", &[&cfg], found).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, true).await;
        page(&mut session, MENU).await;
        answer(&mut session, json!({ "action": "add" }), SEARCH).await;
        let choice = answer(&mut session, json!({ "address": "" }), CHOICE).await;
        assert_eq!(vec![device_key(&new_found().id)], choice.items("choice"));
        session.abort().await.expect("abort");

        // Only the configured one.
        *setup.network.found.lock().expect("lock") = vec![found_again()];
        let mut session = start(&mut remote, true).await;
        page(&mut session, MENU).await;
        answer(&mut session, json!({ "action": "add" }), SEARCH).await;
        let result = last(&mut session, json!({ "address": "" })).await;
        assert_eq!(SetupResult::Failed("ALREADY_CONFIGURED".into()), result);
    })
    .await;
}

#[tokio::test]
async fn failed_steps_end_the_setup_with_their_error() {
    local(async {
        let setup = Setup::start("failed", &[], vec![new_found()]).await;
        let mut remote = setup.remote().await;
        let key = device_key(&new_found().id);

        setup.network.fail_scan.store(true, Ordering::Relaxed);
        let mut session = start(&mut remote, false).await;
        page(&mut session, SEARCH).await;
        let result = last(&mut session, json!({ "address": "" })).await;
        assert_eq!(SetupResult::Failed("OTHER".into()), result);
        setup.network.fail_scan.store(false, Ordering::Relaxed);

        setup.set_pairing(Pairing::Fail);
        let mut session = start(&mut remote, false).await;
        page(&mut session, SEARCH).await;
        answer(&mut session, json!({ "address": "" }), CHOICE).await;
        let result = last(&mut session, json!({ "choice": key })).await;
        assert_eq!(SetupResult::Failed("TIMEOUT".into()), result);
        setup.set_pairing(Pairing::Ok);

        setup.network.fail_finish.store(true, Ordering::Relaxed);
        let mut session = start(&mut remote, false).await;
        to_pin_page(&mut session, &key).await;
        let result = last(&mut session, json!({ "pin": "1234" })).await;
        assert_eq!(SetupResult::Failed("CONNECTION_REFUSED".into()), result);
        assert_eq!(Vec::<DeviceConfig>::new(), setup.stored());
    })
    .await;
}

/// The backup page has the stored devices with their Siri mode. A changed list replaces them, a
/// list that fails the check of a device is refused on the same page. An unknown Siri mode is
/// restored as Auto.
#[tokio::test]
async fn backup_page_has_the_devices_and_restores_them() {
    local(async {
        let cfg = DeviceConfig {
            siri_mode: SiriMode::Mrp,
            ..device()
        };
        let setup = Setup::start("backup", &[&cfg], Vec::new()).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, true).await;
        page(&mut session, MENU).await;
        let title = "Back up or restore";
        let backup = answer(&mut session, json!({ "action": "backup_restore" }), title).await;
        assert_eq!("Backup", field_label(&backup, "config"));
        let text = field_value(&backup, "config")
            .as_str()
            .expect("text")
            .to_owned();
        let list: Value = serde_json::from_str(&text).expect("json");
        assert_eq!(cfg.key, list[0]["key"]);
        assert_eq!(cfg.pairing_id, list[0]["id"]);
        assert_eq!("mrp", list[0]["siri_mode"]);

        let again = answer(&mut session, json!({ "config": "x" }), title).await;
        assert_eq!(
            Some("This is not a backup of this integration (line 1, column 1)."),
            again.error_message()
        );
        let mut bad = list.clone();
        bad[0]["key"] = "000000000000".into();
        let again = answer(&mut session, json!({ "config": bad.to_string() }), title).await;
        assert!(again.error_message().is_some(), "{again:?}");
        // An unknown Siri mode is restored as Auto.
        let mut renamed = list;
        renamed[0]["name"] = "Bedroom".into();
        renamed[0]["siri_mode"] = "fast".into();
        let result = last(&mut session, json!({ "config": renamed.to_string() })).await;
        assert_eq!(SetupResult::Completed, result);
        let expected = DeviceConfig {
            name: "Bedroom".into(),
            siri_mode: SiriMode::Auto,
            ..cfg.clone()
        };
        assert_eq!(vec![expected], setup.stored());
        until("the new configuration", || {
            setup.actors.borrow_mut()[0].messages() == ["UpdateConfig(Bedroom)"]
        })
        .await;
    })
    .await;
}

/// The first setup restores a backup when the first page chose it.
#[tokio::test]
async fn a_first_setup_restores_a_backup() {
    local(async {
        let setup = Setup::start("first-restore", &[], Vec::new()).await;
        let mut remote = setup.remote().await;
        let mut session = remote
            .start_setup(false, json!({ "setup_mode": "restore" }))
            .await
            .expect("a setup");
        page(&mut session, "Restore a backup").await;
        let list = serde_json::to_string(&[device()]).expect("json");
        let result = last(&mut session, json!({ "config": list })).await;
        assert_eq!(SetupResult::Completed, result);
        assert_eq!(vec![device()], setup.stored());
        until("the device", || setup.actors.borrow().len() == 1).await;
    })
    .await;
}

#[tokio::test]
async fn remove_removes_the_device() {
    local(async {
        let cfg = device();
        let setup = Setup::start("remove", &[&cfg], Vec::new()).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, true).await;
        page(&mut session, MENU).await;
        let result = last(&mut session, json!({ "action": "remove" })).await;
        assert_eq!(SetupResult::Completed, result);
        assert_eq!(Vec::<String>::new(), setup.keys());
        until("the stop of the actor", || {
            setup.actors.borrow_mut()[0].messages() == ["Stop(true)"]
        })
        .await;
    })
    .await;
}

/// Fails when a setup event comes within `time`. Other messages, for example the entities of a
/// new device, are skipped.
async fn no_setup_event(remote: &mut RemoteSimulator, time: Duration) {
    // Own limit: the caller sets the wait time.
    let end = tokio::time::Instant::now() + time;
    while let Ok(message) = tokio::time::timeout_at(end, remote.next_message()).await {
        let message = message.expect("a message");
        assert_ne!("driver_setup_change", message["msg"], "{message}");
    }
}
