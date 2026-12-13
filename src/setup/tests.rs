// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::config_store::tests::device;
use crate::config_store::{SiriMode, backup_json};
use crate::device::{ConfigChanged, local};
use crate::driver::manager::tests::{Actors, Running, fake_actors};
use crate::test_support::{until, until_async};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use strum::VariantArray;
use ucr_integration_testing::RemoteSimulator;

impl Values for HashMap<String, String> {
    fn value(&self, id: &str) -> Option<&str> {
        self.get(id).map(String::as_str)
    }
}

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
fn restore_choice_page_says_what_a_first_setup_replaces() {
    let text = pages::restore_choice_text;
    assert!(!text(0).contains("replaces"));
    assert!(text(1).contains("replaces the 1 configured device when"));
    assert!(text(2).contains("replaces the 2 configured devices when"));
    for configured in 0..3 {
        assert!(text(configured).ends_with("choose _Backup configuration_."));
    }
}

#[test]
fn setup_span_only_with_debug_logs() {
    use tracing_subscriber::layer::SubscriberExt;
    let with = |filter: &str| {
        tracing_subscriber::registry().with(tracing_subscriber::EnvFilter::new(filter))
    };
    tracing::subscriber::with_default(with("info"), || {
        assert!(setup_span().is_disabled());
    });
    tracing::subscriber::with_default(with("info,uc_intg_appletv=debug"), || {
        let span = setup_span();
        assert!(!span.is_disabled());
        assert_eq!(Some("setup"), span.metadata().map(tracing::Metadata::name));
    });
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

#[test]
fn config_actions_are_checked() {
    // Id, action, needs the chosen device, needs a configured device.
    let actions = [
        ("settings", ConfigAction::Settings, false, false),
        ("add", ConfigAction::Add, false, false),
        ("remove", ConfigAction::Remove, true, false),
        ("configure", ConfigAction::Configure, true, false),
        ("pair", ConfigAction::Pair, true, false),
        ("backup", ConfigAction::Backup, false, true),
        ("restore", ConfigAction::Restore, false, false),
        ("reset", ConfigAction::Reset, false, false),
    ];
    assert_eq!(ConfigAction::VARIANTS.len(), actions.len());
    for (id, action, needs_device, needs_any) in actions {
        assert_eq!(id, <&str>::from(action));
        assert_eq!(Ok(action), check_config_action(id, true, true), "{id}");
        let no_choice = if needs_device {
            Err("Unknown device")
        } else {
            Ok(action)
        };
        assert_eq!(no_choice, check_config_action(id, false, true), "{id}");
        let no_devices = if needs_any {
            Err("Nothing to back up")
        } else {
            no_choice
        };
        assert_eq!(no_devices, check_config_action(id, false, false), "{id}");
    }
    // The error text does not contain the input.
    for id in ["", "Add", " add", "delete", "add\n[a] other line"] {
        assert_eq!(Err("Unknown action"), check_config_action(id, true, true));
    }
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

fn page(values: &[(&str, &str)]) -> HashMap<String, String> {
    values
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

/// The options of `values` with the typed `address`.
fn options(address: Option<IpAddr>, values: &[(&str, &str)]) -> DeviceOptions {
    DeviceOptions::read(&page(values), address)
}

#[test]
fn configure_sets_the_address() {
    let base = device();
    let stored = base.address;
    let typed = IpAddr::from([192, 0, 2, 7]);
    let seen = IpAddr::from([192, 0, 2, 8]);
    let list = [
        found("same", Some(seen), &["UUID-1"]),
        found("bare", None, &["UUID-1"]),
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
        (&base, None, "same", Some(seen), false),
        (&manual, None, "same", Some(seen), false),
        // A found device without an address, or an unknown choice, keeps the address.
        (&base, None, "bare", stored, false),
        (&base, None, "other", stored, false),
    ] {
        let mut cfg = start.clone();
        configure(
            &mut cfg,
            &list,
            &options(address, &[("device", device)]),
            false,
        );
        let case = format!("{address:?} {device:?} manual {}", start.manual_address);
        assert_eq!(expected, cfg.address, "{case}");
        assert_eq!(is_manual, cfg.manual_address, "{case}");
        // Nothing else changes.
        let rest = DeviceConfig {
            address: start.address,
            manual_address: start.manual_address,
            ..cfg
        };
        assert_eq!(*start, rest, "{case}");
    }
}

#[test]
fn configure_links_the_chosen_device_and_sets_the_volume_option() {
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
        for log in [false, true] {
            let mut cfg = base.clone();
            configure(&mut cfg, &list, &options(None, &[("device", device)]), log);
            assert_eq!(known_ids, cfg.known_ids, "{device:?}");
            assert_eq!(base.id, cfg.id, "{device:?}");
            assert_eq!(base.key, cfg.key, "{device:?}");
        }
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
        configure(&mut cfg, &list, &options(None, &values), false);
        assert_eq!(expected, cfg.global_volume, "{start} {value:?}");
    }
}

#[test]
fn matching_config_prefers_the_pairing_id() {
    let exact = device();
    let mut linked = exact.clone();
    linked.id = "11:22:33:44:55:66".into();
    linked.key = device_key(&linked.id);
    let mut other = exact.clone();
    other.id = "99:99:99:99:99:99".into();
    other.known_ids = vec!["OTHER".into()];
    let found = Found {
        id: exact.id.clone(),
        name: "Living Room".into(),
        model: String::new(),
        address: None,
        endpoints: Endpoints::default(),
        known_ids: vec![exact.id.clone(), "UUID-1".into()],
    };
    let configs = [linked.clone(), other.clone(), exact.clone()];
    assert_eq!(Some(&exact), matching_config(configs.iter(), &found));
    let configs = [other.clone(), linked.clone()];
    assert_eq!(Some(&linked), matching_config(configs.iter(), &found));
    let mut linked2 = linked.clone();
    linked2.id = "00:11:22:33:44:55".into();
    linked2.key = device_key(&linked2.id);
    let configs = [linked.clone(), linked2.clone()];
    assert_eq!(Some(&linked2), matching_config(configs.iter(), &found));
    let configs = [linked2.clone(), linked];
    assert_eq!(Some(&linked2), matching_config(configs.iter(), &found));
    assert_eq!(None, matching_config(std::iter::once(&other), &found));
}

#[test]
fn saved_list_of_each_change() {
    let first = device();
    let mut second = device();
    second.id = "02:00:00:00:00:01".into();
    second.key = device_key(&second.id);
    let devices = [first.clone(), second.clone()];
    let keys = |list: Option<Vec<&DeviceConfig>>| -> Option<Vec<String>> {
        list.map(|l| l.iter().map(|c| c.key.clone()).collect())
    };
    let remove = DeviceChange::Remove {
        key: first.key.clone(),
    };
    assert_eq!(
        Some(vec![second.key.clone()]),
        keys(remove.saved_list(&devices))
    );
    // A device that is not configured.
    assert!(remove.saved_list(&devices[1..]).is_none());
    let restore = DeviceChange::Restore(vec![second.clone()]);
    assert_eq!(
        Some(vec![second.key.clone()]),
        keys(restore.saved_list(&devices))
    );

    let mut paired = first;
    paired.name = "Den".into();
    for replace_all in [false, true] {
        let change = DeviceChange::Paired {
            cfg: paired.clone(),
            replace_all,
        };
        let list = change.saved_list(&devices).expect("list");
        let names: Vec<&str> = list.iter().map(|c| c.name.as_str()).collect();
        let expected = if replace_all {
            vec!["Den"]
        } else {
            vec![second.name.as_str(), "Den"]
        };
        assert_eq!(expected, names, "replace all: {replace_all}");
    }

    let configure = |cfg: &DeviceConfig| DeviceChange::Configure {
        cfg: cfg.clone(),
        found: Vec::new(),
        options: options(None, &[]),
    };
    let change = configure(&paired);
    let list = change.saved_list(&devices).expect("list");
    assert_eq!(
        vec!["Den", second.name.as_str()],
        list.iter().map(|c| c.name.as_str()).collect::<Vec<_>>()
    );
    // A device that is not configured.
    assert!(configure(&paired).saved_list(&devices[1..]).is_none());
}

#[test]
fn configure_again_applies_only_the_options_page() {
    let base = device();
    let typed = IpAddr::from([192, 0, 2, 7]);
    let change = DeviceChange::Configure {
        cfg: base.clone(),
        found: Vec::new(),
        options: options(Some(typed), &[("global_volume", "false")]),
    };
    let mut cfg = DeviceConfig {
        name: "Den".into(),
        ..base.clone()
    };
    change.configure_again(&mut cfg);
    assert_eq!("Den", cfg.name);
    assert_eq!(Some(typed), cfg.address);
    assert!(cfg.manual_address && !cfg.global_volume);
    let mut cfg = base.clone();
    DeviceChange::Remove {
        key: base.key.clone(),
    }
    .configure_again(&mut cfg);
    assert_eq!(base, cfg);
}

#[test]
fn page_settings_keep_missing_and_unknown_values() {
    let current = DriverSettings {
        debug_log: true,
        siri_mode: SiriMode::Mrp,
    };
    assert_eq!(current, page_settings(&page(&[]), current));
    assert_eq!(
        current,
        page_settings(&page(&[("siri_mode", "x"), ("debug_log", "true")]), current)
    );
    let changed = DriverSettings {
        debug_log: false,
        siri_mode: SiriMode::Auto,
    };
    let values = page(&[("siri_mode", "auto"), ("debug_log", "false")]);
    assert_eq!(changed, page_settings(&values, current));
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
            Err(io::Error::from(io::ErrorKind::ConnectionReset).into())
        } else {
            Ok(device().credentials)
        })
    }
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
    /// A driver with `devices` in the configuration directory of the test `name`.
    async fn start(name: &str, devices: &[&DeviceConfig]) -> Self {
        let (actors, start) = fake_actors();
        let network = Arc::<FakeNetwork>::default();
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

    async fn state(&self) -> HostState {
        self.running.host.state().await
    }

    /// The keys of the devices in memory.
    async fn keys(&self) -> Vec<String> {
        self.state()
            .await
            .devices
            .into_iter()
            .map(|c| c.key)
            .collect()
    }

    /// The device with `key` in memory.
    async fn device(&self, key: &str) -> Option<DeviceConfig> {
        self.state()
            .await
            .devices
            .into_iter()
            .find(|c| c.key == key)
    }

    async fn settings(&self) -> DriverSettings {
        self.state().await.settings
    }

    /// The number of device save requests of the setup flow and the test.
    fn saves(&self) -> usize {
        self.running.probe.saves.load(Ordering::Relaxed)
    }

    /// Waits until the manager has handled save request number `saves`. With a held store, the
    /// write is then queued.
    async fn until_write(&self, saves: usize) {
        until("the write", || self.saves() == saves).await;
        // The manager answers the requests in order: the write is queued when the state comes.
        self.state().await;
    }

    /// The devices in the configuration file, after the queued writes.
    fn saved(&self) -> Vec<DeviceConfig> {
        self.running.store.load_devices()
    }

    /// Makes each write fail: a directory has the name of the temporary file.
    fn break_writes(&self) {
        std::fs::create_dir(self.running.dir.join("config.json.tmp")).expect("dir");
    }
}

impl Drop for Setup {
    fn drop(&mut self) {
        // A save queued at the end of a write must not land in the removed directory.
        self.running.store.flush();
        let _ = std::fs::remove_dir_all(&self.running.dir);
    }
}

/// Starts a setup and returns its first page.
async fn start_setup(remote: &mut RemoteSimulator, reconfigure: bool) -> Value {
    let data = json!({ "reconfigure": reconfigure, "setup_data": {} });
    let answer = remote
        .request("setup_driver", Some(data))
        .await
        .expect("an answer");
    assert_eq!(200, answer["code"], "{answer}");
    next_page(remote).await
}

/// The data of the next setup event that shows a page or ends the setup.
async fn next_page(remote: &mut RemoteSimulator) -> Value {
    loop {
        let event = remote
            .expect_event("driver_setup_change")
            .await
            .expect("a setup event");
        let data = &event["msg_data"];
        if data["state"] == "WAIT_USER_ACTION" || data["event_type"] == "STOP" {
            return data.clone();
        }
    }
}

/// Sends the values of a page.
async fn send_values(remote: &mut RemoteSimulator, values: &[(&str, &str)]) {
    let values: Map<String, Value> = values
        .iter()
        .map(|(k, v)| ((*k).to_owned(), json!(v)))
        .collect();
    let data = json!({ "input_values": values });
    let answer = remote
        .request("set_driver_user_data", Some(data))
        .await
        .expect("an answer");
    assert_eq!(200, answer["code"], "{answer}");
}

/// Sends the values of a page and returns the next page.
async fn answer(remote: &mut RemoteSimulator, values: &[(&str, &str)]) -> Value {
    send_values(remote, values).await;
    next_page(remote).await
}

async fn abort(remote: &mut RemoteSimulator) {
    remote
        .send_event("abort_driver_setup", None)
        .await
        .expect("send");
}

/// The setting `i` of a page.
fn setting(page: &Value, i: usize) -> &Value {
    &page["require_user_action"]["input"]["settings"][i]
}

/// A first setup up to the PIN page of the found Apple TV `id`.
async fn to_pin_page(remote: &mut RemoteSimulator, id: &str) -> Value {
    start_setup(remote, false).await;
    let page = answer(remote, &[("restore_from_backup", "false")]).await;
    assert_eq!("address", setting(&page, 1)["id"], "{page}");
    let page = answer(remote, &[("address", "")]).await;
    assert_eq!("choice", setting(&page, 0)["id"], "{page}");
    let page = answer(remote, &[("choice", id), ("global_volume", "false")]).await;
    assert_eq!("pin", setting(&page, 0)["id"], "{page}");
    page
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

fn assert_stop(event: &Value, state: &str) {
    assert_eq!("STOP", event["event_type"], "{event}");
    assert_eq!(state, event["state"], "{event}");
}

#[tokio::test]
async fn invalid_input_shows_the_page_again() {
    local(async {
        let setup = Setup::start("invalid-input", &[]).await;
        let mut a = setup.remote().await;
        let mut b = setup.remote().await;
        let page = start_setup(&mut a, false).await;
        assert_eq!("WAIT_USER_ACTION", page["state"]);
        assert_eq!("restore_from_backup", setting(&page, 1)["id"]);

        // Another Remote cannot send input or start a setup.
        let data = json!({ "input_values": { "restore_from_backup": "false" } });
        let other = b.request("set_driver_user_data", Some(data)).await;
        assert_eq!(400, other.expect("an answer")["code"]);
        let data = json!({ "setup_data": {} });
        let other = b.request("setup_driver", Some(data)).await;
        assert_eq!(503, other.expect("an answer")["code"]);

        // Continue without a restore.
        let page = answer(&mut a, &[("restore_from_backup", "false")]).await;
        assert_eq!("address", setting(&page, 1)["id"]);

        for text in ["no-ip", "also-no-ip"] {
            let page = answer(&mut a, &[("address", text)]).await;
            assert_eq!("WAIT_USER_ACTION", page["state"], "{page}");
            assert_eq!("INVALID_INPUT", page["error"], "{page}");
            assert_eq!("Invalid IP address", page["error_message"]["en"], "{page}");
            assert_eq!("address", setting(&page, 1)["id"], "{page}");
        }

        // A disconnect of the owner ends the setup, so another Remote can start one.
        a.close().await;
        until_async(
            "a setup of the other Remote",
            async || {
                let data = json!({ "setup_data": {} });
                b.request("setup_driver", Some(data))
                    .await
                    .expect("an answer")["code"]
                    .clone()
            },
            |code| *code == 200,
        )
        .await;
        let page = next_page(&mut b).await;
        assert_eq!("restore_from_backup", setting(&page, 1)["id"]);
    })
    .await;
}

#[tokio::test]
async fn failing_save_ends_the_setup_with_an_error() {
    local(async {
        let cfg = device();
        let setup = Setup::start("save-error", &[&cfg]).await;
        let mut remote = setup.remote().await;
        start_setup(&mut remote, true).await;
        setup.break_writes();
        let event = answer(&mut remote, &[("action", "remove"), ("choice", &cfg.key)]).await;
        assert_stop(&event, "ERROR");
        assert_eq!("OTHER", event["error"]);
        // Nothing changed: the device is still configured.
        assert_eq!(vec![cfg.key], setup.keys().await);
    })
    .await;
}

#[tokio::test]
async fn failing_restore_write_changes_nothing() {
    local(async {
        let cfg = device();
        let setup = Setup::start("restore-error", &[&cfg]).await;
        let mut remote = setup.remote().await;
        let mut other = device();
        other.id = "02:00:00:00:00:01".into();
        other.key = device_key(&other.id);
        let backup = backup_json(&mut [&other]).expect("backup");

        start_setup(&mut remote, false).await;
        let page = answer(&mut remote, &[("restore_from_backup", "true")]).await;
        assert_eq!("restore_data", setting(&page, 1)["id"]);
        setup.break_writes();
        let event = answer(&mut remote, &[("restore_data", &backup)]).await;
        assert_stop(&event, "ERROR");
        assert_eq!("OTHER", event["error"]);
        assert_eq!(vec![cfg.key], setup.keys().await, "kept, not added");
    })
    .await;
}

#[tokio::test]
async fn first_setup_and_reset_keep_the_devices_until_a_device_is_paired() {
    local(async {
        let cfg = device();
        let setup = Setup::start("keep-devices", &[&cfg]).await;
        let mut remote = setup.remote().await;

        // A first setup that is aborted keeps the device.
        let page = start_setup(&mut remote, false).await;
        let text = &setting(&page, 0)["field"]["label"]["value"]["en"];
        assert!(
            text.as_str()
                .is_some_and(|t| t.contains("replaces the 1 configured device when")),
            "{text}"
        );
        abort(&mut remote).await;

        // A reset keeps the device until a device is paired.
        start_setup(&mut remote, true).await;
        let page = answer(&mut remote, &[("action", "reset"), ("choice", &cfg.key)]).await;
        assert_eq!("address", setting(&page, 1)["id"]);
        abort(&mut remote).await;

        // The device is still configured.
        let page = start_setup(&mut remote, true).await;
        assert_eq!(cfg.key, setting(&page, 0)["field"]["dropdown"]["value"]);
        assert_eq!(0, setup.saves());
        assert_eq!(vec![cfg.key.clone()], setup.keys().await);
        assert_eq!(vec![cfg], setup.saved());
    })
    .await;
}

#[tokio::test]
async fn pairing_again_keeps_the_key_and_name() {
    local(async {
        let cfg = device();
        let setup = Setup::start("pair-again", &[&cfg]).await;
        let mut remote = setup.remote().await;
        let mut found = new_found();
        found.known_ids = vec!["NEW-ID".into()];
        let other_id = found.id.clone();
        for step in 0..3 {
            if step == 0 {
                // "pair" on the configuration page: the device is found with new ids.
                *setup.network.again.lock().expect("lock") = Some(found.clone());
                start_setup(&mut remote, true).await;
                let page = answer(&mut remote, &[("action", "pair"), ("choice", &cfg.key)]).await;
                assert_eq!("pin", setting(&page, 0)["id"], "{page}");
                let label = format!("Enter the PIN shown on {}", cfg.name);
                assert_eq!(label, setting(&page, 0)["label"]["en"], "{page}");
            } else {
                if step == 1 {
                    // A first setup finds a configured device by its id. The found ids are not in
                    // the configuration: only the id can match.
                    found.id.clone_from(&cfg.id);
                } else {
                    // A first setup finds a configured device by an id that step 1 saved.
                    found.id.clone_from(&other_id);
                }
                found.known_ids = vec![cfg.known_ids[1].clone()];
                *setup.network.found.lock().expect("lock") = vec![found.clone()];
                to_pin_page(&mut remote, &found.id).await;
            }
            let event = answer(&mut remote, &[("pin", "1234")]).await;
            assert_stop(&event, "OK");
            let now = setup
                .device(&cfg.key)
                .await
                .unwrap_or_else(|| panic!("step {step}: same key"));
            assert_eq!(cfg.name, now.name, "step {step}");
            assert_eq!(cfg.id, now.id, "step {step}");
            assert_eq!(found.known_ids, now.known_ids, "step {step}");
            assert_eq!(found.address, now.address, "step {step}");
            // Pairing again keeps the volume option. The other steps chose `false`.
            assert_eq!(step == 0, now.global_volume, "step {step}");
            assert_eq!(1, setup.keys().await.len(), "step {step}: no new key");
            assert_eq!(vec![now], setup.saved(), "step {step}");
        }
    })
    .await;
}

#[tokio::test]
async fn configure_keeps_device_changes_from_during_the_write() {
    local(async {
        let cfg = device();
        let setup = Setup::start("configure-write", &[&cfg]).await;
        let mut remote = setup.remote().await;
        start_setup(&mut remote, true).await;
        let page = answer(
            &mut remote,
            &[("action", "configure"), ("choice", &cfg.key)],
        )
        .await;
        assert_eq!("device", setting(&page, 0)["id"], "{page}");
        let hold = setup.running.store.hold();
        send_values(
            &mut remote,
            &[("device", ""), ("address", ""), ("global_volume", "false")],
        )
        .await;
        setup.until_write(1).await;
        // The device finds a new name and address while the write waits.
        let mut found = setup.device(&cfg.key).await.expect("device");
        assert!(found.global_volume, "no change before the write");
        found.name = "Den".into();
        found.address = Some(IpAddr::from([192, 0, 2, 7]));
        {
            let actor = &setup.actors.borrow()[0];
            let changed = ConfigChanged {
                key: actor.key.clone(),
                cfg: found,
                version: 0,
            };
            actor.configs.send(changed).expect("the manager runs");
        }
        // The manager takes the configurations of the actors before a later request.
        assert_eq!("Den", setup.device(&cfg.key).await.expect("device").name);
        drop(hold);
        assert_stop(&next_page(&mut remote).await, "OK");
        let check = |c: &DeviceConfig| {
            assert_eq!("Den", c.name);
            assert_eq!(Some(IpAddr::from([192, 0, 2, 7])), c.address);
            assert!(!c.global_volume);
        };
        check(&setup.device(&cfg.key).await.expect("device"));
        let saved = setup.saved();
        assert_eq!(1, saved.len());
        check(&saved[0]);
    })
    .await;
}

#[tokio::test]
async fn abort_during_the_write_still_uses_the_devices() {
    local(async {
        let cfg = device();
        let setup = Setup::start("abort-write", &[]).await;
        let mut remote = setup.remote().await;
        start_setup(&mut remote, false).await;
        answer(&mut remote, &[("restore_from_backup", "true")]).await;
        let hold = setup.running.store.hold();
        let backup = backup_json(&mut [&cfg]).expect("backup");
        send_values(&mut remote, &[("restore_data", &backup)]).await;
        setup.until_write(1).await;
        abort(&mut remote).await;
        // The driver handles the messages of a Remote in order: the abort comes first.
        let answer = remote.request("get_driver_version", None).await;
        assert_eq!(200, answer.expect("an answer")["code"]);
        drop(hold);
        until_async(
            "the restored device",
            async || setup.device(&cfg.key).await,
            Option::is_some,
        )
        .await;
        // Time for an end event that must not come: the aborted setup sends none.
        no_setup_event(&mut remote, Duration::from_millis(300)).await;
        assert_eq!(vec![cfg], setup.saved());
    })
    .await;
}

#[tokio::test]
async fn abort_stops_the_pairing() {
    local(async {
        let setup = Setup::start("pair-abort", &[]).await;
        let found = new_found();
        *setup.network.found.lock().expect("lock") = vec![found.clone()];
        // An abort event, then a disconnect of the Remote.
        for (step, disconnect) in [false, true].into_iter().enumerate() {
            let mut remote = setup.remote().await;
            let stopped = Arc::new(AtomicBool::new(false));
            *setup.network.pairing.lock().expect("lock") = Pairing::Pending(Arc::clone(&stopped));
            start_setup(&mut remote, false).await;
            answer(&mut remote, &[("restore_from_backup", "false")]).await;
            answer(&mut remote, &[("address", "")]).await;
            send_values(&mut remote, &[("choice", &found.id)]).await;
            until("the pairing", || {
                setup.network.pairs.load(Ordering::Relaxed) == step + 1
            })
            .await;
            if disconnect {
                remote.close().await;
            } else {
                abort(&mut remote).await;
            }
            until("the end of the pairing", || stopped.load(Ordering::Relaxed)).await;
        }
        assert_eq!(0, setup.saves());
    })
    .await;
}

#[tokio::test]
async fn an_aborted_pairing_is_never_saved() {
    local(async {
        let setup = Setup::start("pin-abort", &[]).await;
        let found = new_found();
        *setup.network.found.lock().expect("lock") = vec![found.clone()];
        let mut remote = setup.remote().await;
        to_pin_page(&mut remote, &found.id).await;
        abort(&mut remote).await;
        // A new setup starts when the aborted flow has ended.
        start_setup(&mut remote, false).await;
        assert_eq!(0, setup.saves());
        assert_eq!(
            Vec::<String>::new(),
            *setup.network.pins.lock().expect("lock")
        );
        assert_eq!(Vec::<String>::new(), setup.keys().await);
    })
    .await;
}

#[tokio::test]
async fn pin_is_checked_and_keeps_a_leading_zero() {
    local(async {
        let setup = Setup::start("pin", &[]).await;
        let found = new_found();
        *setup.network.found.lock().expect("lock") = vec![found.clone()];
        let mut remote = setup.remote().await;
        let page = to_pin_page(&mut remote, &found.id).await;
        assert_eq!("^[0-9]{4}$", setting(&page, 0)["field"]["text"]["regex"]);
        let page = answer(&mut remote, &[("pin", "12a4")]).await;
        assert_eq!("INVALID_INPUT", page["error"], "{page}");
        assert_eq!("The PIN must have only digits", page["error_message"]["en"]);
        let event = answer(&mut remote, &[("pin", " 0123 ")]).await;
        assert_stop(&event, "OK");
        assert_eq!(vec!["0123"], *setup.network.pins.lock().expect("lock"));
        assert_eq!(vec![device_key(&found.id)], setup.keys().await);
    })
    .await;
}

#[tokio::test]
async fn invalid_restore_data_is_rejected_without_echo() {
    local(async {
        let setup = Setup::start("restore", &[]).await;
        let mut remote = setup.remote().await;
        start_setup(&mut remote, false).await;
        let page = answer(&mut remote, &[("restore_from_backup", "true")]).await;
        assert_eq!("restore_data", setting(&page, 1)["id"]);
        assert!(setting(&page, 1)["field"]["password"].is_object(), "{page}");

        let page = answer(&mut remote, &[("restore_data", "secret-not-a-backup")]).await;
        assert_eq!("INVALID_INPUT", page["error"]);
        assert!(!page.to_string().contains("secret-not-a-backup"));
        assert_eq!("restore_data", setting(&page, 1)["id"]);
        assert_eq!(0, setup.saves());
    })
    .await;
}

#[tokio::test]
async fn failing_pairing_write_changes_nothing() {
    local(async {
        let cfg = device();
        let setup = Setup::start("pair-error", &[&cfg]).await;
        let found = new_found();
        *setup.network.found.lock().expect("lock") = vec![found.clone()];
        let mut remote = setup.remote().await;
        // A first setup replaces the devices when the pairing is saved.
        to_pin_page(&mut remote, &found.id).await;
        setup.break_writes();
        let event = answer(&mut remote, &[("pin", "1234")]).await;
        assert_stop(&event, "ERROR");
        assert_eq!("OTHER", event["error"]);
        assert_eq!(vec![cfg.key], setup.keys().await, "kept, not added");
    })
    .await;
}

#[tokio::test]
async fn pairing_changes_the_devices_after_the_write() {
    local(async {
        let cfg = device();
        let setup = Setup::start("pair-write", &[&cfg]).await;
        let found = new_found();
        let new_key = device_key(&found.id);
        *setup.network.found.lock().expect("lock") = vec![found.clone()];
        let mut remote = setup.remote().await;
        to_pin_page(&mut remote, &found.id).await;
        let hold = setup.running.store.hold();
        send_values(&mut remote, &[("pin", "1234")]).await;
        setup.until_write(1).await;
        assert_eq!(
            vec![cfg.key.clone()],
            setup.keys().await,
            "no change before the write"
        );
        drop(hold);
        assert_stop(&next_page(&mut remote).await, "OK");
        assert_eq!(vec![new_key.clone()], setup.keys().await, "replaced");
        let saved: Vec<String> = setup.saved().into_iter().map(|c| c.key).collect();
        assert_eq!(vec![new_key], saved);
    })
    .await;
}

#[tokio::test]
async fn saves_and_the_device_list_use_the_list_order() {
    local(async {
        let lower = DeviceConfig {
            name: "den".into(),
            ..device()
        };
        let mut upper = device();
        upper.id = "02:00:00:00:00:01".into();
        upper.key = device_key(&upper.id);
        upper.name = "Den".into();
        let setup = Setup::start("list-order", &[&lower, &upper]).await;
        let saved_keys = || -> Vec<String> { setup.saved().into_iter().map(|c| c.key).collect() };
        let expected = vec![upper.key.clone(), lower.key.clone()];
        assert_eq!(expected, saved_keys());

        let mut remote = setup.remote().await;
        let page = start_setup(&mut remote, true).await;
        let items: Vec<Value> = setting(&page, 0)["field"]["dropdown"]["items"]
            .as_array()
            .expect("items")
            .iter()
            .map(|i| i["id"].clone())
            .collect();
        assert_eq!(vec![json!(upper.key), json!(lower.key)], items);

        // Configure the second device in the list. The other one stays as it is.
        answer(
            &mut remote,
            &[("action", "configure"), ("choice", &lower.key)],
        )
        .await;
        let event = answer(&mut remote, &[("global_volume", "false")]).await;
        assert_stop(&event, "OK");
        let saved = setup.saved();
        assert_eq!(expected, saved_keys());
        assert_eq!(upper, saved[0]);
        assert!(!saved[1].global_volume);

        // A backup with the devices in the other order is saved in the list order.
        let mut backup: Value =
            serde_json::from_str(&backup_json(&mut [&upper, &lower]).expect("backup"))
                .expect("json");
        backup["devices"].as_array_mut().expect("devices").reverse();
        assert_eq!(json!(lower.key), backup["devices"][0]["key"]);
        start_setup(&mut remote, false).await;
        answer(&mut remote, &[("restore_from_backup", "true")]).await;
        let event = answer(&mut remote, &[("restore_data", &backup.to_string())]).await;
        assert_stop(&event, "OK");
        assert_eq!(expected, saved_keys());
    })
    .await;
}

#[tokio::test]
async fn invalid_config_action_changes_no_settings() {
    local(async {
        let setup = Setup::start("config-action", &[]).await;
        let mut remote = setup.remote().await;
        start_setup(&mut remote, true).await;
        let before = setup.settings().await;
        let other = if before.siri_mode == SiriMode::Mrp {
            "auto"
        } else {
            "mrp"
        };
        let page = answer(
            &mut remote,
            &[
                ("action", "remove"),
                ("choice", "none"),
                ("siri_mode", other),
            ],
        )
        .await;
        assert_eq!("Unknown device", page["error_message"]["en"], "{page}");
        assert_eq!(before, setup.settings().await);
    })
    .await;
}

#[tokio::test]
async fn settings_action_changes_the_settings() {
    local(async {
        let setup = Setup::start("settings", &[]).await;
        let mut remote = setup.remote().await;
        let page = start_setup(&mut remote, true).await;
        assert_eq!("siri_mode", setting(&page, 3)["id"]);
        let event = answer(
            &mut remote,
            &[
                ("action", "settings"),
                ("debug_log", "true"),
                ("siri_mode", "mrp"),
            ],
        )
        .await;
        assert_stop(&event, "OK");
        let expected = DriverSettings {
            debug_log: true,
            siri_mode: SiriMode::Mrp,
        };
        assert_eq!(expected, setup.settings().await);

        // The first page of a first setup has the settings too.
        start_setup(&mut remote, false).await;
        let values = [("restore_from_backup", "false"), ("debug_log", "false")];
        let page = answer(&mut remote, &values).await;
        assert_eq!("address", setting(&page, 1)["id"]);
        let expected = DriverSettings {
            debug_log: false,
            ..expected
        };
        assert_eq!(expected, setup.settings().await);
    })
    .await;
}

#[tokio::test]
async fn add_shows_only_devices_that_are_not_configured() {
    local(async {
        let cfg = device();
        let setup = Setup::start("add", &[&cfg]).await;
        let configured = found("configured", None, &[cfg.id.as_str()]);
        let new = new_found();
        *setup.network.found.lock().expect("lock") = vec![configured, new.clone()];
        let mut remote = setup.remote().await;
        start_setup(&mut remote, true).await;
        let page = answer(&mut remote, &[("action", "add"), ("choice", "")]).await;
        assert_eq!("address", setting(&page, 1)["id"]);
        let page = answer(&mut remote, &[("address", "")]).await;
        let items = &setting(&page, 0)["field"]["dropdown"]["items"];
        assert_eq!(json!([new.id]), json!([items[0]["id"]]), "{page}");
        assert_eq!(1, items.as_array().map_or(0, Vec::len), "{page}");
    })
    .await;
}

#[tokio::test]
async fn failed_steps_end_the_setup_with_their_error() {
    local(async {
        let cfg = device();
        let setup = Setup::start("failed-steps", &[&cfg]).await;
        let network = &setup.network;
        let mut remote = setup.remote().await;
        let to_scan = async |remote: &mut RemoteSimulator| {
            start_setup(remote, false).await;
            answer(remote, &[("restore_from_backup", "false")]).await;
            answer(remote, &[("address", "")]).await
        };
        // No Apple TV found.
        let event = to_scan(&mut remote).await;
        assert_stop(&event, "ERROR");
        assert_eq!("NOT_FOUND", event["error"]);
        // The scan fails.
        network.fail_scan.store(true, Ordering::Relaxed);
        let event = to_scan(&mut remote).await;
        assert_eq!("OTHER", event["error"], "{event}");
        network.fail_scan.store(false, Ordering::Relaxed);
        // The pairing fails.
        let found = new_found();
        *network.found.lock().expect("lock") = vec![found.clone()];
        *network.pairing.lock().expect("lock") = Pairing::Fail;
        let page = to_scan(&mut remote).await;
        let event = answer(&mut remote, &[("choice", &found.id)]).await;
        assert_eq!("choice", setting(&page, 0)["id"], "{page}");
        assert_eq!("TIMEOUT", event["error"], "{event}");
        // A configured device that is not found to pair it again.
        start_setup(&mut remote, true).await;
        let event = answer(&mut remote, &[("action", "pair"), ("choice", &cfg.key)]).await;
        assert_eq!("NOT_FOUND", event["error"], "{event}");
        // The search for it fails.
        network.fail_scan.store(true, Ordering::Relaxed);
        start_setup(&mut remote, true).await;
        let event = answer(&mut remote, &[("action", "pair"), ("choice", &cfg.key)]).await;
        assert_eq!("OTHER", event["error"], "{event}");
        // A failed scan shows the options page without Apple TVs on the network.
        start_setup(&mut remote, true).await;
        let page = answer(
            &mut remote,
            &[("action", "configure"), ("choice", &cfg.key)],
        )
        .await;
        let items = &setting(&page, 0)["field"]["dropdown"]["items"];
        assert_eq!(json!([""]), json!([items[0]["id"]]), "{page}");
        assert_eq!(1, items.as_array().map_or(0, Vec::len), "{page}");
        abort(&mut remote).await;
        assert_eq!(0, setup.saves());
    })
    .await;
}

#[tokio::test]
async fn invalid_address_shows_the_options_page_again() {
    local(async {
        let cfg = device();
        let setup = Setup::start("configure-address", &[&cfg]).await;
        let mut remote = setup.remote().await;
        start_setup(&mut remote, true).await;
        answer(
            &mut remote,
            &[("action", "configure"), ("choice", &cfg.key)],
        )
        .await;
        let page = answer(&mut remote, &[("address", "tv.local")]).await;
        assert_eq!("Invalid IP address", page["error_message"]["en"], "{page}");
        assert_eq!("device", setting(&page, 0)["id"], "{page}");
        let event = answer(&mut remote, &[("address", " 192.0.2.7 ")]).await;
        assert_stop(&event, "OK");
        let now = setup.device(&cfg.key).await.expect("device");
        assert_eq!(Some(IpAddr::from([192, 0, 2, 7])), now.address);
        assert!(now.manual_address);
    })
    .await;
}

#[tokio::test]
async fn backup_page_has_the_backup_text() {
    local(async {
        let cfg = device();
        let setup = Setup::start("backup", &[&cfg]).await;
        let mut remote = setup.remote().await;
        start_setup(&mut remote, true).await;
        let page = answer(&mut remote, &[("action", "backup"), ("choice", &cfg.key)]).await;
        let text = backup_json(&mut [&cfg]).expect("backup");
        assert_eq!(
            text,
            setting(&page, 1)["field"]["textarea"]["value"],
            "{page}"
        );
        assert_stop(&answer(&mut remote, &[]).await, "OK");
        assert_eq!(0, setup.saves());
    })
    .await;
}

/// The error for bad setup data has no value of the data.
#[tokio::test]
async fn bad_setup_data_error_has_no_value() {
    local(async {
        let setup = Setup::start("setup-data-error", &[]).await;
        let mut remote = setup.remote().await;
        // The setup waits for the values of a page.
        start_setup(&mut remote, false).await;
        for (msg, data) in [
            ("setup_driver", json!({ "setup_data": { "pin": 1234 } })),
            (
                "set_driver_user_data",
                json!({ "input_values": { "pin": 1234 } }),
            ),
        ] {
            let answer = remote.request(msg, Some(data)).await.expect("an answer");
            assert_eq!(400, answer["code"], "{answer}");
            assert!(!answer.to_string().contains("1234"), "{answer}");
        }
    })
    .await;
}

#[tokio::test]
async fn an_abort_before_the_save_saves_nothing() {
    local(async {
        let setup = Setup::start("abort-before-save", &[]).await;
        let found = new_found();
        *setup.network.found.lock().expect("lock") = vec![found.clone()];
        let mut remote = setup.remote().await;
        to_pin_page(&mut remote, &found.id).await;
        // The flow reads the devices after the pairing, and waits there.
        let probe = &setup.running.probe;
        probe.hold_state.send_replace(true);
        send_values(&mut remote, &[("pin", "1234")]).await;
        until("the read of the devices", || {
            probe.state_waits.load(Ordering::Relaxed) == 1
        })
        .await;
        abort(&mut remote).await;
        // The driver handles the messages of a Remote in order: the abort comes first.
        let answer = remote.request("get_driver_version", None).await;
        assert_eq!(200, answer.expect("an answer")["code"]);
        probe.hold_state.send_replace(false);
        // A new setup starts when the aborted flow has ended.
        start_setup(&mut remote, false).await;
        assert_eq!(0, setup.saves());
        assert_eq!(Vec::<String>::new(), setup.keys().await);
    })
    .await;
}

#[tokio::test]
async fn remove_reset_and_add_change_the_devices() {
    local(async {
        let cfg = device();
        let mut other = device();
        other.id = "02:00:00:00:00:01".into();
        other.key = device_key(&other.id);
        other.known_ids = vec!["OTHER".into()];
        let setup = Setup::start("remove-reset-add", &[&cfg, &other]).await;
        let found = new_found();
        let new_key = device_key(&found.id);
        *setup.network.found.lock().expect("lock") = vec![found.clone()];
        let mut remote = setup.remote().await;

        // Remove one device.
        start_setup(&mut remote, true).await;
        let event = answer(&mut remote, &[("action", "remove"), ("choice", &other.key)]).await;
        assert_stop(&event, "OK");
        assert_eq!(vec![cfg.key.clone()], setup.keys().await);

        // Add keeps the configured device.
        start_setup(&mut remote, true).await;
        answer(&mut remote, &[("action", "add"), ("choice", "")]).await;
        answer(&mut remote, &[("address", "192.0.2.8")]).await;
        answer(&mut remote, &[("choice", &found.id)]).await;
        assert_stop(&answer(&mut remote, &[("pin", "1234")]).await, "OK");
        // "Bedroom" comes before "Living Room".
        assert_eq!(vec![new_key.clone(), cfg.key.clone()], setup.keys().await);
        let added = setup.device(&new_key).await.expect("added");
        assert!(added.manual_address, "typed address");
        assert!(added.global_volume, "default");

        // Reset replaces all devices with the paired one.
        start_setup(&mut remote, true).await;
        answer(&mut remote, &[("action", "reset"), ("choice", &cfg.key)]).await;
        answer(&mut remote, &[("address", "")]).await;
        answer(&mut remote, &[("choice", &found.id)]).await;
        assert_stop(&answer(&mut remote, &[("pin", "1234")]).await, "OK");
        assert_eq!(vec![new_key.clone()], setup.keys().await);
        let saved: Vec<String> = setup.saved().into_iter().map(|c| c.key).collect();
        assert_eq!(vec![new_key], saved);
    })
    .await;
}

#[tokio::test]
async fn restore_action_and_configure_link() {
    local(async {
        let cfg = device();
        let setup = Setup::start("restore-link", &[&cfg]).await;
        let mut remote = setup.remote().await;

        // The options page links the device to another Apple TV on the network.
        let linked = found("linked", Some(IpAddr::from([192, 0, 2, 9])), &["NEW-1"]);
        *setup.network.found.lock().expect("lock") = vec![linked.clone()];
        start_setup(&mut remote, true).await;
        let page = answer(
            &mut remote,
            &[("action", "configure"), ("choice", &cfg.key)],
        )
        .await;
        assert_eq!(
            json!(linked.id),
            setting(&page, 0)["field"]["dropdown"]["items"][0]["id"]
        );
        let event = answer(&mut remote, &[("device", &linked.id), ("address", "")]).await;
        assert_stop(&event, "OK");
        let now = setup.device(&cfg.key).await.expect("device");
        assert_eq!(linked.known_ids, now.known_ids);
        assert_eq!(linked.address, now.address);

        // The restore action of the configuration page replaces the devices.
        let mut other = device();
        other.id = "02:00:00:00:00:01".into();
        other.key = device_key(&other.id);
        let backup = backup_json(&mut [&other]).expect("backup");
        start_setup(&mut remote, true).await;
        let page = answer(&mut remote, &[("action", "restore"), ("choice", "")]).await;
        assert_eq!("restore_data", setting(&page, 1)["id"]);
        assert_stop(
            &answer(&mut remote, &[("restore_data", &backup)]).await,
            "OK",
        );
        assert_eq!(vec![other.key.clone()], setup.keys().await);
        assert_eq!(vec![other], setup.saved());
    })
    .await;
}

#[tokio::test]
async fn unknown_choice_failed_pairing_and_removed_device() {
    local(async {
        let cfg = device();
        let setup = Setup::start("choice-pin-gone", &[&cfg]).await;
        let found = new_found();
        *setup.network.found.lock().expect("lock") = vec![found.clone()];
        let mut remote = setup.remote().await;

        // An unknown choice shows the page again.
        start_setup(&mut remote, false).await;
        answer(&mut remote, &[("restore_from_backup", "false")]).await;
        answer(&mut remote, &[("address", "")]).await;
        let page = answer(&mut remote, &[("choice", "other")]).await;
        assert_eq!("Unknown device", page["error_message"]["en"], "{page}");
        assert_eq!("choice", setting(&page, 0)["id"], "{page}");
        // The end of the pairing fails.
        setup.network.fail_finish.store(true, Ordering::Relaxed);
        answer(&mut remote, &[("choice", &found.id)]).await;
        let event = answer(&mut remote, &[("pin", "1234")]).await;
        assert_stop(&event, "ERROR");
        assert_eq!("CONNECTION_REFUSED", event["error"]);

        // The device is removed while its options page is shown.
        start_setup(&mut remote, true).await;
        answer(
            &mut remote,
            &[("action", "configure"), ("choice", &cfg.key)],
        )
        .await;
        let gone = DeviceChange::Remove {
            key: cfg.key.clone(),
        };
        setup
            .running
            .host
            .save_then_apply(gone)
            .await
            .expect("removed");
        let saves = setup.saves();
        let event = answer(&mut remote, &[("address", "")]).await;
        assert_stop(&event, "ERROR");
        assert_eq!("NOT_FOUND", event["error"]);
        assert_eq!(saves, setup.saves(), "the flow saved nothing");
    })
    .await;
}

#[tokio::test]
async fn options_page_hides_apple_tvs_of_other_devices() {
    local(async {
        let cfg = device();
        let mut other = device();
        other.id = "02:00:00:00:00:01".into();
        other.key = device_key(&other.id);
        other.known_ids = vec!["OTHER".into()];
        let setup = Setup::start("configure-filter", &[&cfg, &other]).await;
        let itself = found("itself", None, &["UUID-1"]);
        let of_other = found("of-other", None, &["OTHER"]);
        let free = found("free", None, &["FREE"]);
        *setup.network.found.lock().expect("lock") = vec![itself, of_other, free];
        let mut remote = setup.remote().await;
        start_setup(&mut remote, true).await;
        let page = answer(
            &mut remote,
            &[("action", "configure"), ("choice", &cfg.key)],
        )
        .await;
        let dropdown = &setting(&page, 0)["field"]["dropdown"];
        let ids: Vec<&Value> = dropdown["items"]
            .as_array()
            .expect("items")
            .iter()
            .map(|i| &i["id"])
            .collect();
        assert_eq!(vec!["itself", "free", ""], ids, "{page}");
        assert_eq!("itself", dropdown["value"], "{page}");
    })
    .await;
}
