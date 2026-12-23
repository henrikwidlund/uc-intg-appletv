// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::config_store::open_devices;
use crate::config_store::tests::{device, test_dir, with_unknown};
use crate::config_store::{SiriMode, UnknownFields};
use crate::device::{DeviceStatus, local};
use crate::driver::manager::tests::{Actors, Running, fake_actors, other, past_the_limit};
use crate::panics::RESTARTS;
use crate::test_support::{until, until_async};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use ucr_integration::i18n::Args;
use ucr_integration_testing::{SetupPage, SetupResult, SetupSession, SetupStep, TestRemote};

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
fn setup_errors_have_kind_and_text() {
    use error_texts as t;
    use ratv_hap::{DeviceError, Error as Hap};
    use std::io::ErrorKind;
    use ucr_integration::setup::SetupErrorKind as K;
    /// Builds the error, and the expected kind and text.
    type Case = (fn() -> ratv::Error, K, Text);
    let unexpected = Catalog::library().text("setup.error.unexpected");
    // A missing key gives the key as text.
    assert_ne!(Some("setup.error.unexpected"), unexpected.get("en"));
    // Each error is checked as it is and as the cause of a pairing step.
    let cases: [Case; 12] = [
        (|| ratv::Error::Timeout, K::Timeout, Text::en(t::TIMEOUT)),
        (
            || ratv::Error::NoAnswer("x"),
            K::Timeout,
            Text::en(t::TIMEOUT),
        ),
        (
            || ratv::Error::Hap(Hap::BadProof),
            K::AuthorizationError,
            Text::en(t::WRONG_PIN),
        ),
        (
            || ratv::Error::Hap(Hap::Device(DeviceError::Authentication)),
            K::AuthorizationError,
            Text::en(t::WRONG_PIN),
        ),
        (
            || ratv::Error::Hap(Hap::Device(DeviceError::MaxTries)),
            K::AuthorizationError,
            Text::en(t::PAIRING_FAILED),
        ),
        (
            || ratv::Error::Hap(Hap::Device(DeviceError::Busy)),
            K::AuthorizationError,
            Text::en(t::PAIRING_FAILED),
        ),
        (
            || ratv::Error::Hap(Hap::Decrypt),
            K::AuthorizationError,
            Text::en(t::PAIRING_FAILED),
        ),
        (
            || ratv::Error::Io(ErrorKind::ConnectionReset.into()),
            K::ConnectionRefused,
            Text::en(t::UNREACHABLE),
        ),
        (
            || ratv::Error::NoEndpoints,
            K::ConnectionRefused,
            Text::en(t::UNREACHABLE),
        ),
        (|| ratv::Error::Disconnected, K::Other, Text::en(t::ENDED)),
        (|| ratv::Error::Closed, K::Other, Text::en(t::ENDED)),
        (|| ratv::Error::Protocol("x"), K::Other, unexpected),
    ];
    for (make, kind, text) in cases {
        let step = ratv::Error::PairingStep {
            step: "pair-setup M2",
            skipped: Vec::new(),
            source: Box::new(make()),
        };
        for e in [make(), step] {
            let error = setup_error(&e);
            assert_eq!(kind, error.kind(), "{e}");
            assert_eq!(Some(&text), error.message(), "{e}");
        }
    }
}

#[test]
fn search_and_store_errors_have_kind_and_text() {
    use ucr_integration::setup::SetupErrorKind as K;
    let io = |kind: std::io::ErrorKind| ratv::Error::Io(kind.into());
    for (kind, e) in [
        (K::Timeout, ratv::Error::Timeout),
        (K::Timeout, ratv::Error::NoAnswer("scan")),
        // The kind comes from the cause of a wrapped error.
        (
            K::Timeout,
            ratv::Error::PairingStep {
                step: "pair-setup M2",
                skipped: Vec::new(),
                source: Box::new(ratv::Error::Timeout),
            },
        ),
        (
            K::ConnectionRefused,
            io(std::io::ErrorKind::NetworkUnreachable),
        ),
        (K::ConnectionRefused, ratv::Error::NoEndpoints),
        (K::Other, ratv::Error::Closed),
    ] {
        let error = discovery_failed(&e);
        assert_eq!(kind, error.kind(), "{e}");
        assert_eq!(
            Some(&Text::en(error_texts::SEARCH_FAILED)),
            error.message(),
            "{e}"
        );
    }

    let mut cfg = device();
    cfg.key = "other".into();
    let error = checked(cfg).expect_err("a key of another identifier");
    assert_eq!(K::Other, error.kind());
    let text = Catalog::library().text("setup.devices.error.not_stored");
    assert_ne!(Some("setup.devices.error.not_stored"), text.get("en"));
    assert_eq!(Some(&text), error.message());
}

#[test]
fn found_texts_pass_the_check_of_a_device() {
    let name = format!("Living\n Room\u{2028}{}", "\u{e5}".repeat(300));
    let cfg = DeviceConfig {
        name: clean_text(&name).into_owned(),
        ..device()
    };
    assert_eq!(255, cfg.name.chars().count());
    assert!(cfg.name.starts_with("Living Room\u{e5}"), "{}", cfg.name);
    assert!(checked(cfg).is_ok());
    assert_eq!("", clean_text("\r\n"));

    let limit = "x".repeat(255);
    for id in ["AA:BB", limit.as_str()] {
        assert!(usable_id(id), "{id}");
    }
    // An empty id is the "no change" item of the options page.
    let long = "x".repeat(256);
    for id in ["", "AA\nBB", "AA\u{2029}", long.as_str()] {
        assert!(!usable_id(id), "{id:?}");
    }
}

#[test]
fn found_parts_are_cleaned_and_bad_ids_left_out() {
    let ip = IpAddr::from([192, 0, 2, 8]);
    let at = [Address::from(ip)];
    let long = "x".repeat(256);
    let parts = |id: Option<&str>, name: &str, model: &str, ids: &[&str]| {
        let ids = ids.iter().copied();
        Found::from_parts(id, name, model, ids, &at, None, Endpoints::default)
    };

    // No main identifier, an empty one, and one that the check refuses.
    for id in [None, Some(""), Some("AA\nBB"), Some(long.as_str())] {
        assert!(parts(id, "Den", "", &["AA:BB"]).is_none(), "{id:?}");
    }

    let name = format!("Living\n Room\u{2028}{}", "\u{e5}".repeat(300));
    let model = format!("AppleTV\r14,1{}", "x".repeat(300));
    let ids = ["AA:BB", "", "CC\nDD", long.as_str(), "UUID-1"];
    let found = parts(Some("AA:BB"), &name, &model, &ids).expect("a usable id");
    assert_eq!("AA:BB", found.id);
    assert_eq!(vec!["AA:BB", "UUID-1"], found.known_ids);
    assert_eq!(255, found.name.chars().count());
    assert!(
        found.name.starts_with("Living Room\u{e5}"),
        "{}",
        found.name
    );
    assert_eq!(255, found.model.chars().count());
    assert!(found.model.starts_with("AppleTV14,1x"), "{}", found.model);
    assert_eq!((Some(ip), vec![ip]), (found.address, found.addresses));

    // Texts that need no change stay.
    let found = parts(Some("AA:BB"), "Den", "AppleTV14,1", &["AA:BB"]).expect("a usable id");
    assert_eq!(("Den", "AppleTV14,1"), (&*found.name, &*found.model));

    // A name that is empty after the cleaning is the cleaned model, else `Apple TV`.
    let cases = [
        ("", "AppleTV14,1", "AppleTV14,1"),
        ("", "", "Apple TV"),
        ("\r\n\u{2028}", "AppleTV\r14,1", "AppleTV14,1"),
        ("\u{1b}\0", "\n", "Apple TV"),
    ];
    for (name, model, expected) in cases {
        let found = parts(Some("AA:BB"), name, model, &["AA:BB"]).expect("a usable id");
        assert_eq!(expected, found.name, "{name:?} {model:?}");
    }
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

/// The one rule for the address and the manual address of a configured device.
#[test]
fn device_address_keeps_an_entered_address_only_on_its_apple_tv() {
    use AddressField::{Empty, Entered, Missing};

    let entered = IpAddr::from([192, 0, 2, 7]);
    let typed = IpAddr::from([192, 0, 2, 50]);
    let seen = IpAddr::from([192, 0, 2, 8]);
    let manual = DeviceConfig {
        address: Some(entered),
        manual_address: true,
        ..device()
    };
    let auto = DeviceConfig {
        manual_address: false,
        ..manual.clone()
    };
    let has = Found {
        address: Some(seen),
        addresses: vec![entered, seen],
        ..found_again()
    };
    let moved = found("moved", Some(seen), &["UUID-1"]);
    let other = found("other", Some(seen), &["OTHER-1"]);
    let bare = found("bare", None, &["BARE-1"]);
    // Device, field, Apple TV in the search, expected address and manual address.
    for (cfg, field, found, expected) in [
        // A shown field decides.
        (
            &manual,
            Entered(typed),
            Seen::Same(&moved),
            (Some(typed), true),
        ),
        (&auto, Entered(typed), Seen::Unknown, (Some(typed), true)),
        (&manual, Empty, Seen::Same(&has), (Some(entered), false)),
        // An empty field gives the same address as a missing one when the Apple TV moved.
        (&manual, Empty, Seen::Same(&moved), (Some(seen), false)),
        (&manual, Empty, Seen::Unknown, (Some(entered), false)),
        (&manual, Empty, Seen::Other(&other), (Some(seen), false)),
        (&manual, Empty, Seen::Other(&bare), (Some(entered), false)),
        (&auto, Empty, Seen::Same(&has), (Some(entered), false)),
        (&auto, Empty, Seen::Same(&moved), (Some(seen), false)),
        // Without the field: kept while its Apple TV has it, or is not found. The manual address
        // stays only then.
        (&manual, Missing, Seen::Same(&has), (Some(entered), true)),
        (&manual, Missing, Seen::Unknown, (Some(entered), true)),
        (&auto, Missing, Seen::Unknown, (Some(entered), false)),
        // Else the found address, and the manual address ends.
        (&manual, Missing, Seen::Same(&moved), (Some(seen), false)),
        (&manual, Missing, Seen::Other(&has), (Some(seen), false)),
        (&auto, Missing, Seen::Same(&has), (Some(entered), false)),
        (&auto, Missing, Seen::Same(&moved), (Some(seen), false)),
        (&manual, Missing, Seen::Other(&bare), (Some(entered), false)),
    ] {
        assert_eq!(
            expected,
            device_address(cfg.address, cfg.manual_address, field, found),
            "{} {field:?} {found:?}",
            cfg.manual_address
        );
    }
}

fn found(id: &str, address: Option<IpAddr>, known_ids: &[&str]) -> Found {
    Found {
        id: id.into(),
        name: id.into(),
        model: String::new(),
        address,
        addresses: address.into_iter().collect(),
        endpoints: Endpoints::default(),
        known_ids: known_ids.iter().map(|k| (*k).to_owned()).collect(),
    }
}

fn input(values: &[(&str, &str)]) -> InputValues {
    values.iter().copied().collect()
}

/// [`configure`] with `values` and the typed `address` of a page with the address field.
fn configure_with(
    cfg: &mut DeviceConfig,
    found: &[Found],
    address: Option<IpAddr>,
    values: &[(&str, &str)],
) {
    let address = address.map_or(AddressField::Empty, AddressField::Entered);
    configure(cfg, found, &input(values), address);
}

#[test]
fn configure_sets_the_address() {
    let base = device();
    let stored = base.address;
    let typed = IpAddr::from([192, 0, 2, 7]);
    let seen = IpAddr::from([192, 0, 2, 8]);
    // The Apple TV of the device still has the stored address.
    let same = Found {
        addresses: vec![seen, stored.expect("stored address")],
        ..found("same", Some(seen), &["UUID-1"])
    };
    let list = [
        same,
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
        configure_with(&mut cfg, &list, address, &[("device", device)]);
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

/// A page without the address field keeps the entered address while the Apple TV of the
/// device has it, or is not found. Else the found address replaces it.
#[test]
fn configure_without_the_address_field_keeps_the_address() {
    let typed = IpAddr::from([192, 0, 2, 7]);
    let start = DeviceConfig {
        address: Some(typed),
        manual_address: true,
        ..device()
    };
    let has = Found {
        addresses: vec![typed, IpAddr::from([192, 0, 2, 9])],
        ..found_again()
    };
    let values = input(&[("global_volume", "false")]);
    for (found, address, manual) in [
        (vec![has], Some(typed), true),
        (Vec::new(), Some(typed), true),
        (vec![found_again()], found_again().address, false),
    ] {
        let mut cfg = start.clone();
        configure(&mut cfg, &found, &values, AddressField::Missing);
        let expected = DeviceConfig {
            global_volume: false,
            address,
            manual_address: manual,
            ..start.clone()
        };
        assert_eq!(expected, cfg, "{found:?}");
    }
}

/// A link to another Apple TV from a page without the address field ends the manual address
/// and takes the address of that Apple TV.
#[test]
fn a_link_without_the_address_field_ends_the_manual_address() {
    let start = DeviceConfig {
        address: Some(IpAddr::from([192, 0, 2, 7])),
        manual_address: true,
        ..device()
    };
    let mut cfg = start.clone();
    let values = input(&[("device", "02:00:00:00:00:02")]);
    configure(&mut cfg, &[new_found()], &values, AddressField::Missing);
    let expected = DeviceConfig {
        known_ids: new_found().known_ids,
        address: new_found().address,
        manual_address: false,
        ..start
    };
    assert_eq!(expected, cfg);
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
        configure_with(&mut cfg, &list, None, &[("device", device)]);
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
        configure_with(&mut cfg, &list, None, &values);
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
        configure_with(&mut cfg, &list, None, &values);
        assert_eq!(expected, cfg.siri_mode, "{value:?}");
    }
}

/// The values that the running driver found stay where the setup did not change them. The
/// device before the setup tells a new pairing or link from a change of the running driver.
#[test]
fn merged_keeps_found_values_that_the_setup_did_not_change() {
    let base = device();
    let found_address = Some(IpAddr::from([192, 0, 2, 77]));
    let stored = DeviceConfig {
        name: "Renamed".into(),
        known_ids: vec!["UUID-1".into(), "NEW-ID".into()],
        address: found_address,
        ..base.clone()
    };
    let learned = |edited: &DeviceConfig| DeviceConfig {
        name: stored.name.clone(),
        known_ids: stored.known_ids.clone(),
        address: stored.address,
        ..edited.clone()
    };

    // Options only.
    let edited = DeviceConfig {
        global_volume: false,
        siri_mode: SiriMode::Mrp,
        ..base.clone()
    };
    assert_eq!(
        learned(&edited),
        merged(Some(&base), &stored, edited.clone())
    );

    // An entered address.
    let typed = Some(IpAddr::from([192, 0, 2, 50]));
    let edited = DeviceConfig {
        address: typed,
        manual_address: true,
        ..base.clone()
    };
    let expected = DeviceConfig {
        address: typed,
        ..learned(&edited)
    };
    assert_eq!(expected, merged(Some(&base), &stored, edited));

    // A link to another Apple TV.
    let edited = DeviceConfig {
        known_ids: new_found().known_ids,
        address: new_found().address,
        ..base.clone()
    };
    let expected = DeviceConfig {
        name: stored.name.clone(),
        ..edited.clone()
    };
    assert_eq!(expected, merged(Some(&base), &stored, edited));

    // The setup ended the manual address: its address stays.
    let stored_manual = DeviceConfig {
        manual_address: true,
        ..stored.clone()
    };
    let edited = DeviceConfig {
        address: Some(IpAddr::from([192, 0, 2, 9])),
        manual_address: false,
        ..base.clone()
    };
    let expected = DeviceConfig {
        address: edited.address,
        ..learned(&edited)
    };
    assert_eq!(expected, merged(Some(&base), &stored_manual, edited));

    // A new pairing.
    let edited = DeviceConfig {
        credentials: new_credentials(),
        known_ids: found_again().known_ids,
        address: found_again().address,
        ..base.clone()
    };
    let expected = DeviceConfig {
        name: stored.name.clone(),
        ..edited.clone()
    };
    assert_eq!(expected, merged(Some(&base), &stored, edited));

    // The running driver stored other identifiers that do not match those of the device
    // before: no link, the stored identifiers stay.
    let moved_ids = DeviceConfig {
        known_ids: vec!["TVOS-UPDATE".into()],
        ..stored.clone()
    };
    let edited = DeviceConfig {
        global_volume: false,
        ..base.clone()
    };
    let expected = DeviceConfig {
        name: moved_ids.name.clone(),
        known_ids: moved_ids.known_ids.clone(),
        address: moved_ids.address,
        ..edited.clone()
    };
    assert_eq!(expected, merged(Some(&base), &moved_ids, edited));

    // A device stored only after the setup took its copy: the setup gives all but the name,
    // also with the credentials and ids of the stored device.
    let edited = DeviceConfig {
        known_ids: stored.known_ids.clone(),
        address: Some(IpAddr::from([192, 0, 2, 51])),
        global_volume: false,
        ..base.clone()
    };
    let expected = DeviceConfig {
        name: stored.name.clone(),
        ..edited.clone()
    };
    assert_eq!(expected, merged(None, &stored, edited));

    // Another device.
    let edited = other();
    assert_eq!(edited, merged(Some(&base), &stored, edited.clone()));
}

/// A setup keeps the fields that this version does not know.
#[test]
fn merged_keeps_unknown_fields() {
    let base = with_unknown(device());
    let stored = DeviceConfig {
        name: "Renamed".into(),
        ..base.clone()
    };
    let edited = DeviceConfig {
        global_volume: false,
        ..base.clone()
    };
    assert_eq!(base.unknown, merged(Some(&base), &stored, edited).unknown);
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
        addresses: Vec::new(),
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
    // The Apple TV of the device still has the stored address.
    let again = Found {
        addresses: vec![cfg.address.expect("address"), IpAddr::from([192, 0, 2, 9])],
        ..found_again()
    };
    let found = [again, new_found()];
    for values in [
        &[("device", "UUID-1")][..],
        &[("device", "")],
        &[],
        &[("device", "unknown")],
    ] {
        let mut changed = cfg.clone();
        configure_with(&mut changed, &found, None, values);
        assert_eq!(cfg, changed, "{values:?}");
    }
    let other = [("device", "02:00:00:00:00:02")];
    let mut changed = cfg.clone();
    configure_with(&mut changed, &found, None, &other);
    assert_eq!(new_found().known_ids, changed.known_ids);
    assert_eq!(new_found().address, changed.address);
    // A typed address comes before the address of the Apple TV.
    let typed = Some(IpAddr::from([192, 0, 2, 50]));
    let mut changed = cfg;
    configure_with(&mut changed, &found, typed, &other);
    assert_eq!(new_found().known_ids, changed.known_ids);
    assert_eq!(typed, changed.address);
    assert!(changed.manual_address);
}

/// No field of the own pages has an id with the prefix of the library fields, so an own id never
/// clashes with one. The ids are read from the debug text of each form, which has no other
/// getter.
#[test]
fn own_field_ids_have_no_library_prefix() {
    use ucr_integration::setup::field_ids::PREFIX;
    let cfg = device();
    let forms = [
        pages::pin("Living Room"),
        pages::device(&cfg, true),
        pages::configure(&cfg, &[new_found()], true),
    ];
    let library = format!("id: \"{PREFIX}");
    for form in forms {
        let text = format!("{form:?}");
        // The debug text shows the field ids as `id: "<id>"`.
        assert!(text.contains("id: \""), "{text}");
        assert!(!text.contains(&library), "{text}");
    }
}

#[test]
fn only_the_exact_text_true_is_true() {
    assert!(parse_bool(Some("true"), false));
    assert!(parse_bool(None, true), "a missing value keeps the setting");
    for text in ["True", " true", "1", ""] {
        assert!(!parse_bool(Some(text), true), "{text:?}");
    }
}

// The `#[proptest]` macro writes full paths that the lint finds not needed.
#[allow(unused_qualifications)]
mod props {
    use super::super::{AddressField, Found, Seen, device_address, parse_address};
    use proptest::prelude::*;
    use ratv::Endpoints;
    use std::net::IpAddr;
    use test_strategy::proptest;

    /// A few addresses, so that found Apple TVs often have the address of the device.
    const ADDRESSES: [[u8; 4]; 4] = [
        [192, 0, 2, 1],
        [192, 0, 2, 2],
        [192, 0, 2, 3],
        [192, 0, 2, 4],
    ];

    fn address() -> impl Strategy<Value = IpAddr> {
        prop::sample::select(&ADDRESSES[..]).prop_map(IpAddr::from)
    }

    /// A found Apple TV with its address to store and all its addresses.
    fn apple_tv() -> impl Strategy<Value = Found> {
        (
            prop::option::of(address()),
            prop::collection::vec(address(), 0..4),
        )
            .prop_map(|(address, addresses)| Found {
                id: "TV".into(),
                name: "TV".into(),
                model: String::new(),
                address,
                addresses,
                endpoints: Endpoints::default(),
                known_ids: Vec::new(),
            })
    }

    /// The invariants of the address rule, for each address field and search result.
    #[proptest]
    fn device_address_rule(
        #[strategy(prop::option::of(address()))] stored: Option<IpAddr>,
        manual: bool,
        #[strategy(address())] entered: IpAddr,
        #[strategy(0..3_u8)] kind: u8,
        #[strategy(apple_tv())] tv: Found,
    ) {
        let seen = match kind {
            0 => Seen::Unknown,
            1 => Seen::Same(&tv),
            _ => Seen::Other(&tv),
        };
        let rule = |field| device_address(stored, manual, field, seen);
        prop_assert_eq!((Some(entered), true), rule(AddressField::Entered(entered)));
        let has_stored = stored.is_some_and(|a| tv.addresses.contains(&a));
        let missing = match kind {
            // Not found: unchanged.
            0 => (stored, manual),
            // Its own Apple TV still has the address: unchanged.
            1 if has_stored => (stored, manual),
            // Moved, or another Apple TV: the found address, the manual address ends.
            _ => (tv.address.or(stored), false),
        };
        prop_assert_eq!(missing, rule(AddressField::Missing));
        prop_assert_eq!((missing.0, false), rule(AddressField::Empty));
    }

    /// An address with white space around it is read.
    #[proptest]
    fn address_round_trip(ip: IpAddr, #[strategy("\\s{0,3}")] pad: String) {
        let text = format!("{pad}{ip}{pad}");
        prop_assert_eq!(Ok(Some(ip)), parse_address(Some(&text)));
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
    /// Fails with an error that is not transient: the Apple TV allows no more tries.
    MaxTries,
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
    /// With a flag, a search for a configured device does not end. The flag is set when the
    /// search is dropped.
    pending_find: Mutex<Option<Arc<AtomicBool>>>,
    pairing: Mutex<Pairing>,
    /// The number of started pairings.
    pairs: AtomicUsize,
    /// The PINs that were sent.
    pins: Mutex<Vec<String>>,
    /// Each end of a pairing fails.
    fail_finish: AtomicBool,
    /// The number of ends of a pairing that fail next with a wrong PIN.
    wrong_pins: AtomicUsize,
    /// The number of starts of a pairing that the Apple TV refuses next for a short time.
    refusals: AtomicUsize,
    /// A start of a pairing has a time limit of [`SHORT_PAIR_LIMIT`].
    short_pair_limit: AtomicBool,
}

/// A time limit to start a pairing for tests. Above the page delay of the library, so that the
/// page is shown first.
const SHORT_PAIR_LIMIT: Duration = Duration::from_secs(1);

/// A short wait between starts of a pairing, so that the tests run fast.
const SHORT_RETRY_STEP: Duration = Duration::from_millis(1);

/// How long the starts of a pairing are tried again after a wrong PIN, for tests.
const SHORT_RETRY_LIMIT: Duration = Duration::from_millis(300);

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

    async fn find(&self, _: &DeviceConfig) -> Result<Option<Found>, ratv::Error> {
        let pending = self.pending_find.lock().expect("lock").clone();
        if let Some(flag) = pending {
            let _flag = DropFlag(flag);
            return std::future::pending().await;
        }
        if self.fail_scan.load(Ordering::Relaxed) {
            Err(ratv::Error::Timeout)
        } else {
            Ok(self.again.lock().expect("lock").clone())
        }
    }

    async fn pair(&self, _: &Found) -> Result<(), ratv::Error> {
        let pairing = self.pairing.lock().expect("lock").clone();
        self.pairs.fetch_add(1, Ordering::Relaxed);
        if self
            .refusals
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1))
            .is_ok()
        {
            return Err(ratv::Error::Hap(ratv_hap::Error::Device(
                ratv_hap::DeviceError::Backoff(Some(1)),
            )));
        }
        match pairing {
            Pairing::Ok => Ok(()),
            Pairing::Pending(flag) => {
                let _flag = DropFlag(flag);
                std::future::pending().await
            }
            Pairing::Fail => Err(ratv::Error::Timeout),
            Pairing::MaxTries => Err(ratv::Error::Hap(ratv_hap::Error::Device(
                ratv_hap::DeviceError::MaxTries,
            ))),
        }
    }

    fn finish(
        &self,
        (): (),
        pin: &str,
    ) -> impl Future<Output = Result<Credentials, ratv::Error>> + Send {
        self.pins.lock().expect("lock").push(pin.to_owned());
        let wrong = self
            .wrong_pins
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1))
            .is_ok();
        std::future::ready(if wrong {
            Err(ratv::Error::Hap(ratv_hap::Error::Device(
                ratv_hap::DeviceError::Authentication,
            )))
        } else if self.fail_finish.load(Ordering::Relaxed) {
            Err(std::io::Error::from(std::io::ErrorKind::ConnectionReset).into())
        } else {
            Ok(new_credentials())
        })
    }

    fn pair_time_limit(&self) -> Duration {
        if self.short_pair_limit.load(Ordering::Relaxed) {
            SHORT_PAIR_LIMIT
        } else {
            PAIR_TIME_LIMIT
        }
    }

    fn pair_retry_step(&self) -> Duration {
        SHORT_RETRY_STEP
    }

    fn pair_retry_limit(&self) -> Duration {
        SHORT_RETRY_LIMIT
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

    async fn remote(&self) -> TestRemote {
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
        addresses: vec![IpAddr::from([192, 0, 2, 8])],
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
        addresses: vec![IpAddr::from([192, 0, 2, 9])],
        endpoints: Endpoints::default(),
        known_ids: vec!["UUID-1".into(), "NEW-ID".into()],
    }
}

/// Starts a setup. The library shows no first page.
async fn start(remote: &mut TestRemote, reconfigure: bool) -> SetupSession<'_> {
    remote
        .start_setup(reconfigure, json!({}))
        .await
        .expect("a setup")
}

/// Starts a setup with "Advanced setup" ticked on the intro page.
async fn start_expert(remote: &mut TestRemote, reconfigure: bool) -> SetupSession<'_> {
    remote
        .start_setup(reconfigure, json!({ "uc.expert": "true" }))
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

/// The next step, after the [`CONNECTING`] page if it shows. The library shows that page only
/// when a pairing start takes longer than its page delay, which depends on the load.
async fn after_connect(setup: &mut SetupSession<'_>) -> SetupStep {
    match setup.next().await.expect("a step") {
        SetupStep::Page(page) if page.title() == CONNECTING => setup.next().await.expect("a step"),
        step => step,
    }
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
    let choice = page(setup, CHOICE).await;
    assert!(choice.items("uc.choice").contains(&key), "{choice:?}");
    assert_eq!("Apple TV", field_label(&choice, "uc.choice"));
    answer(setup, json!({ "uc.choice": key }), PIN).await;
}

/// An advanced first setup up to the address page.
async fn to_address_page(setup: &mut SetupSession<'_>) -> SetupPage {
    let advanced = page(setup, ADVANCED).await;
    assert_eq!(
        vec!["search", "address", "restore"],
        advanced.items("uc.mode")
    );
    let address = answer(setup, json!({ "uc.mode": "address" }), ADDRESS).await;
    assert_eq!("IP address", field_label(&address, "uc.address"));
    assert_eq!(
        "Enter the IP address of the Apple TV, for example when it is on another network.",
        field_value(&address, "uc.info")["en"]
    );
    address
}

const ADVANCED: &str = "Advanced setup";
const ADDRESS: &str = "IP address of the Apple TV";
const ONLY_CONFIGURED: &str = "No new device found";
const CHOICE: &str = "Choose your Apple TV";
const PIN: &str = "Enter the PIN";
/// The page while the pairing with [`new_found`] starts.
const CONNECTING: &str = "Connecting to Bedroom";
/// The page while the setup searches for a configured device.
const SEARCHING: &str = "Searching for Apple TV devices";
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

#[tokio::test]
async fn invalid_input_shows_the_page_again() {
    local(async {
        let setup = Setup::start("invalid-input", &[], Vec::new()).await;
        let mut a = setup.remote().await;
        let mut session = start_expert(&mut a, false).await;
        to_address_page(&mut session).await;

        for text in ["no-ip", "also-no-ip"] {
            let again = answer(&mut session, json!({ "uc.address": text }), ADDRESS).await;
            assert_eq!(Some("INVALID_INPUT"), again.error(), "{again:?}");
            assert_eq!(Some("Invalid IP address"), again.error_message());
        }
        let again = answer(&mut session, json!({ "uc.address": "" }), ADDRESS).await;
        assert_eq!(
            Some("Enter the IP address of the Apple TV."),
            again.error_message()
        );
        // Nothing found: the address page again.
        let again = answer(&mut session, json!({ "uc.address": "192.0.2.8" }), ADDRESS).await;
        assert_eq!(Some("No device was found."), again.error_message());
    })
    .await;
}

/// A first setup pairs the chosen Apple TV, shows its options, and replaces the configured
/// devices.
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
        // Without the advanced setup: no address and no Siri protocol.
        assert_eq!(["global_volume"], options.field_ids().as_slice());
        assert_eq!(true, *field_value(&options, "global_volume"));
        let values = json!({ "global_volume": "false" });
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
            siri_mode: SiriMode::Auto,
            unknown: UnknownFields::default(),
        };
        assert_eq!(vec![expected], setup.stored());
        assert_eq!(
            ["0123"],
            setup.network.pins.lock().expect("lock").as_slice()
        );
        until_async(
            "the new device",
            async || setup.running.reader.devices().await.len(),
            |n| *n == 1,
        )
        .await;
        assert!(setup.running.device(&key).await.is_some());
    })
    .await;
}

/// With a typed address in the advanced setup, the one Apple TV there is paired without the
/// choice page. The address is the entered address of the device. The device page has the
/// address and the Siri protocol.
#[tokio::test]
async fn a_typed_address_is_entered_for_the_device() {
    local(async {
        let setup = Setup::start("typed", &[], vec![new_found()]).await;
        let mut remote = setup.remote().await;
        let mut session = start_expert(&mut remote, false).await;
        to_address_page(&mut session).await;
        answer(&mut session, json!({ "uc.address": " 192.0.2.8 " }), PIN).await;
        let options = answer(&mut session, json!({ "pin": "1234" }), DEVICE).await;
        assert_eq!(
            ["address", "global_volume", "siri_mode"],
            options.field_ids().as_slice()
        );
        assert_eq!("192.0.2.8", field_value(&options, "address"));
        assert_eq!(
            "IP address (leave empty to search the network)",
            field_label(&options, "address")
        );
        assert_eq!("auto", field_value(&options, "siri_mode"));
        // A bad address shows the page again.
        let again = answer(&mut session, json!({ "address": "x" }), DEVICE).await;
        assert_eq!(Some("Invalid IP address"), again.error_message());
        // Missing fields keep their values.
        assert_eq!(SetupResult::Completed, last(&mut session, json!({})).await);
        let stored = setup.stored();
        assert!(stored[0].manual_address && stored[0].global_volume);
        assert_eq!(SiriMode::Auto, stored[0].siri_mode);
        assert_eq!(new_found().address, stored[0].address);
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
            ["add", "remove", "reset", CONFIGURE_DEVICE],
            menu.items("uc.action").as_slice()
        );
        assert_eq!("add", field_value(&menu, "uc.action"));
        answer(&mut session, json!({ "uc.action": "reset" }), CHOICE).await;
        session.abort().await.expect("abort");

        // The advanced menu adds backup, restore and the advanced own actions.
        let mut session = start_expert(&mut remote, true).await;
        let menu = page(&mut session, MENU).await;
        assert_eq!(
            [
                "add",
                "remove",
                "reset",
                "backup",
                "restore",
                CONFIGURE_DEVICE,
                PAIR
            ],
            menu.items("uc.action").as_slice()
        );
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
        // The page has no Siri protocol: it stays.
        assert!(options.field("siri_mode").is_none(), "{options:?}");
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

/// A first setup and a reset of a configured Apple TV keep a name that the running driver
/// stores while the device page is shown. The pairing gives the identifiers and the address.
#[tokio::test]
async fn pairing_a_configured_apple_tv_again_keeps_a_found_name() {
    local(async {
        let cfg = device();
        for reset in [false, true] {
            let name = if reset {
                "reset-renamed"
            } else {
                "first-again-renamed"
            };
            let setup = Setup::start(name, &[&cfg], vec![found_again()]).await;
            let mut remote = setup.remote().await;
            let mut session = start(&mut remote, reset).await;
            if reset {
                page(&mut session, MENU).await;
                answer(&mut session, json!({ "uc.action": "reset" }), CHOICE).await;
                answer(&mut session, json!({ "uc.choice": cfg.key }), PIN).await;
            } else {
                to_pin_page(&mut session, &cfg.key).await;
            }
            answer(&mut session, json!({ "pin": "1234" }), DEVICE).await;
            setup
                .running
                .devices
                .update(&cfg.key, |c| {
                    c.name = "Renamed".into();
                    c.known_ids = vec!["TVOS-UPDATE".into()];
                    c.address = Some(IpAddr::from([192, 0, 2, 77]));
                })
                .await
                .expect("stored");
            let values = json!({ "global_volume": "false" });
            assert_eq!(SetupResult::Completed, last(&mut session, values).await);
            let expected = DeviceConfig {
                name: "Renamed".into(),
                known_ids: found_again().known_ids,
                address: found_again().address,
                credentials: new_credentials(),
                global_volume: false,
                ..cfg.clone()
            };
            assert_eq!(vec![expected], setup.stored(), "{name}");
        }
    })
    .await;
}

/// A first setup of a configured Apple TV with an entered address keeps it when the found Apple
/// TV still has it. Otherwise it takes the found address and ends the entered address.
#[tokio::test]
async fn a_first_setup_keeps_an_entered_address_of_the_device() {
    local(async {
        let entered = IpAddr::from([192, 0, 2, 7]);
        let cfg = DeviceConfig {
            address: Some(entered),
            manual_address: true,
            ..device()
        };
        let has = Found {
            addresses: vec![entered, IpAddr::from([192, 0, 2, 9])],
            ..found_again()
        };
        for (found, address, manual) in [
            (has, Some(entered), true),
            (found_again(), found_again().address, false),
        ] {
            let name = if manual {
                "first-entered-kept"
            } else {
                "first-entered-moved"
            };
            let setup = Setup::start(name, &[&cfg], vec![found]).await;
            let mut remote = setup.remote().await;
            let mut session = start(&mut remote, false).await;
            to_pin_page(&mut session, &cfg.key).await;
            answer(&mut session, json!({ "pin": "1234" }), DEVICE).await;
            assert_eq!(SetupResult::Completed, last(&mut session, json!({})).await);
            let stored = setup.running.devices.get(&cfg.key).expect("stored");
            assert_eq!(address, stored.address, "{manual}");
            assert_eq!(manual, stored.manual_address);
        }
    })
    .await;
}

/// The own action `pair` keeps a name that the device found during the PIN page. The new
/// pairing gives the identifiers and the address.
#[tokio::test]
async fn pairing_again_keeps_a_name_found_during_the_pin_page() {
    local(async {
        let cfg = device();
        let setup = Setup::start("pair-again-changed", &[&cfg], Vec::new()).await;
        *setup.network.again.lock().expect("lock") = Some(found_again());
        let mut remote = setup.remote().await;
        let mut session = start_expert(&mut remote, true).await;
        page(&mut session, MENU).await;
        answer(&mut session, json!({ "uc.action": PAIR }), PIN).await;
        setup
            .running
            .devices
            .update(&cfg.key, |c| {
                c.name = "Renamed".into();
                c.address = Some(IpAddr::from([192, 0, 2, 77]));
            })
            .await
            .expect("stored");
        let result = last(&mut session, json!({ "pin": "1234" })).await;
        assert_eq!(SetupResult::Completed, result);
        let stored = setup.running.devices.get(&cfg.key).expect("stored");
        assert_eq!("Renamed", stored.name);
        assert_eq!(found_again().address, stored.address);
        assert_eq!(found_again().known_ids, stored.known_ids);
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
        let mut session = start_expert(&mut remote, true).await;
        page(&mut session, MENU).await;
        // One device: no device page.
        let pin = answer(&mut session, json!({ "uc.action": PAIR }), PIN).await;
        let label = &pin.field("pin").expect("pin")["label"]["en"];
        assert_eq!("Enter the PIN shown on Living Room", label);
        assert_eq!(
            SetupResult::Completed,
            last(&mut session, json!({ "pin": "1234" })).await
        );
        // The Apple TV moved: the found address, and the manual address ends.
        let expected = DeviceConfig {
            known_ids: found_again().known_ids,
            address: found_again().address,
            manual_address: false,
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
        let mut session = start_expert(&mut remote, true).await;
        page(&mut session, MENU).await;
        let result = last(&mut session, json!({ "uc.action": PAIR })).await;
        assert_eq!(SetupResult::Failed("NOT_FOUND".into()), result);
    })
    .await;
}

/// A device without an actor starts again when its options are saved with the same values: the
/// store does not change.
#[tokio::test]
async fn configure_with_the_same_values_starts_a_device_without_an_actor() {
    local(async {
        let cfg = device();
        let setup = Setup::start("configure-start-again", &[&cfg], Vec::new()).await;
        past_the_limit(&setup.actors, &setup.running, 0).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, true).await;
        page(&mut session, MENU).await;
        let action = json!({ "uc.action": CONFIGURE_DEVICE });
        answer(&mut session, action, OPTIONS).await;
        assert_eq!(RESTARTS + 1, setup.actors.borrow().len(), "no start yet");
        assert_eq!(SetupResult::Completed, last(&mut session, json!({})).await);
        assert_eq!(vec![cfg.clone()], setup.stored());
        until("the started device", || {
            setup.actors.borrow().len() == RESTARTS + 2
        })
        .await;
        assert_eq!(cfg, setup.actors.borrow()[RESTARTS + 1].cfg);
        // The manager handles the request and a store change before this read.
        assert_eq!(vec![cfg], setup.running.reader.devices().await);
        assert_eq!(RESTARTS + 2, setup.actors.borrow().len(), "one start");
    })
    .await;
}

/// A device without an actor that is paired again starts once, and has the new credentials.
#[tokio::test]
async fn pairing_again_starts_a_device_without_an_actor_once() {
    local(async {
        let cfg = device();
        let setup = Setup::start("pair-start-again", &[&cfg], Vec::new()).await;
        *setup.network.again.lock().expect("lock") = Some(found_again());
        past_the_limit(&setup.actors, &setup.running, 0).await;
        let mut remote = setup.remote().await;
        let mut session = start_expert(&mut remote, true).await;
        page(&mut session, MENU).await;
        answer(&mut session, json!({ "uc.action": PAIR }), PIN).await;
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
        until_async(
            "the new configuration",
            async || setup.running.device(&cfg.key).await,
            |d| d.as_ref() == Some(&expected),
        )
        .await;
        assert_eq!(RESTARTS + 2, setup.actors.borrow().len(), "one start");
    })
    .await;
}

/// A first setup of a configured Apple TV starts a device without an actor after the pairing,
/// and again after the options page when the device lost its actor while the page was shown.
/// The setup stores the values that the device has, so only the start requests start it.
#[tokio::test]
async fn a_first_setup_starts_a_device_without_an_actor_at_each_step() {
    local(async {
        // The values that the pairing gives.
        let cfg = DeviceConfig {
            known_ids: found_again().known_ids,
            address: found_again().address,
            credentials: new_credentials(),
            ..device()
        };
        let setup = Setup::start("first-start-again", &[&cfg], vec![found_again()]).await;
        past_the_limit(&setup.actors, &setup.running, 0).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, false).await;
        to_pin_page(&mut session, &cfg.key).await;
        answer(&mut session, json!({ "pin": "1234" }), DEVICE).await;
        let first = RESTARTS + 1;
        until("the start after the pairing", || {
            setup.actors.borrow().len() == first + 1
        })
        .await;

        // The device loses its actor while the options page is shown.
        past_the_limit(&setup.actors, &setup.running, first).await;
        assert_eq!(SetupResult::Completed, last(&mut session, json!({})).await);
        assert_eq!(vec![cfg.clone()], setup.stored());
        let started = first + RESTARTS + 1;
        until("the start after the options page", || {
            setup.actors.borrow().len() == started + 1
        })
        .await;
        // The manager handles the request and a store change before this read.
        assert_eq!(vec![cfg.clone()], setup.running.reader.devices().await);
        assert_eq!(started + 1, setup.actors.borrow().len(), "one start");
        assert_eq!(
            new_credentials(),
            setup.actors.borrow()[started].cfg.credentials
        );
    })
    .await;
}

/// A failed search for the device to pair again ends the setup with the kind of the error.
#[tokio::test]
async fn pairing_again_with_a_failed_search_ends_the_setup() {
    local(async {
        let cfg = device();
        let setup = Setup::start("pair-again-failed", &[&cfg], Vec::new()).await;
        *setup.network.again.lock().expect("lock") = Some(found_again());
        setup.network.fail_scan.store(true, Ordering::Relaxed);
        let mut remote = setup.remote().await;
        let mut session = start_expert(&mut remote, true).await;
        page(&mut session, MENU).await;
        let result = last(&mut session, json!({ "uc.action": PAIR })).await;
        assert_eq!(SetupResult::Failed("TIMEOUT".into()), result);
        assert_eq!(0, setup.network.pairs.load(Ordering::Relaxed));
        assert_eq!(vec![cfg], setup.stored());
    })
    .await;
}

/// While the search for the device to pair again runs, the search page shows. An abort drops
/// the search.
#[tokio::test]
async fn pairing_again_shows_the_search_page() {
    local(async {
        let cfg = device();
        let setup = Setup::start("pair-again-page", &[&cfg], Vec::new()).await;
        let flag = Arc::new(AtomicBool::new(false));
        *setup.network.pending_find.lock().expect("lock") = Some(flag.clone());
        let mut remote = setup.remote().await;
        let mut session = start_expert(&mut remote, true).await;
        page(&mut session, MENU).await;
        let searching = answer(&mut session, json!({ "uc.action": PAIR }), SEARCHING).await;
        assert!(searching.is_confirmation(), "{searching:?}");
        session.abort().await.expect("abort");
        until("the end of the search", || flag.load(Ordering::Relaxed)).await;
        assert_eq!(vec![cfg], setup.stored());
    })
    .await;
}

/// An advanced first setup of a configured device with an entered address, at a typed address:
/// the typed address is the manual address.
#[tokio::test]
async fn a_typed_address_replaces_the_entered_address() {
    local(async {
        let cfg = DeviceConfig {
            address: Some(IpAddr::from([192, 0, 2, 7])),
            manual_address: true,
            ..device()
        };
        let setup = Setup::start("typed-configured", &[&cfg], vec![found_again()]).await;
        let mut remote = setup.remote().await;
        let mut session = start_expert(&mut remote, false).await;
        to_address_page(&mut session).await;
        answer(&mut session, json!({ "uc.address": "192.0.2.9" }), PIN).await;
        answer(&mut session, json!({ "pin": "1234" }), DEVICE).await;
        assert_eq!(SetupResult::Completed, last(&mut session, json!({})).await);
        let stored = setup.running.devices.get(&cfg.key).expect("stored");
        assert_eq!(Some(IpAddr::from([192, 0, 2, 9])), stored.address);
        assert!(stored.manual_address);
    })
    .await;
}

/// A scan at a typed address that finds two Apple TVs: the one without the typed address is
/// stored without a manual address. An Apple TV that stores another address than the typed one
/// gets no manual address either.
#[tokio::test]
async fn a_typed_address_is_entered_only_for_its_apple_tv() {
    local(async {
        // Has the typed IPv6 address but stores its IPv4 address.
        let unstored = Found {
            address: Some(IpAddr::from([192, 0, 2, 20])),
            addresses: vec![
                IpAddr::from([192, 0, 2, 20]),
                "2001:db8::8".parse().expect("ip"),
            ],
            ..new_found()
        };
        let other = Found {
            id: "02:00:00:00:00:03".into(),
            known_ids: vec!["02:00:00:00:00:03".into()],
            address: Some(IpAddr::from([192, 0, 2, 30])),
            addresses: vec![IpAddr::from([192, 0, 2, 30])],
            ..new_found()
        };
        // Name, typed address, found Apple TVs, chosen Apple TV, the page after the address
        // page.
        for (name, typed, found, chosen, next) in [
            (
                "typed-two",
                "192.0.2.8",
                vec![new_found(), other.clone()],
                other,
                CHOICE,
            ),
            (
                "typed-unstored",
                "2001:db8::8",
                vec![unstored.clone()],
                unstored,
                PIN,
            ),
        ] {
            let setup = Setup::start(name, &[], found.clone()).await;
            let mut remote = setup.remote().await;
            let mut session = start_expert(&mut remote, false).await;
            to_address_page(&mut session).await;
            let key = device_key(&chosen.id);
            answer(&mut session, json!({ "uc.address": typed }), next).await;
            if next == CHOICE {
                answer(&mut session, json!({ "uc.choice": key }), PIN).await;
            }
            answer(&mut session, json!({ "pin": "1234" }), DEVICE).await;
            assert_eq!(SetupResult::Completed, last(&mut session, json!({})).await);
            let stored = setup.running.devices.get(&key).expect("stored");
            assert_eq!(chosen.address, stored.address, "{name}");
            assert!(!stored.manual_address, "{name}");
        }
    })
    .await;
}

/// Pairing again keeps an entered address that the Apple TV still has.
#[tokio::test]
async fn pairing_again_keeps_an_entered_address_of_the_device() {
    local(async {
        let entered = IpAddr::from([192, 0, 2, 7]);
        let cfg = DeviceConfig {
            address: Some(entered),
            manual_address: true,
            ..device()
        };
        let setup = Setup::start("pair-again-entered", &[&cfg], Vec::new()).await;
        let has = Found {
            addresses: vec![entered, IpAddr::from([192, 0, 2, 9])],
            ..found_again()
        };
        *setup.network.again.lock().expect("lock") = Some(has);
        let mut remote = setup.remote().await;
        let mut session = start_expert(&mut remote, true).await;
        page(&mut session, MENU).await;
        answer(&mut session, json!({ "uc.action": PAIR }), PIN).await;
        let result = last(&mut session, json!({ "pin": "1234" })).await;
        assert_eq!(SetupResult::Completed, result);
        let stored = setup.running.devices.get(&cfg.key).expect("stored");
        assert_eq!(Some(entered), stored.address);
        assert!(stored.manual_address);
    })
    .await;
}

/// Without the advanced setup, a link to another Apple TV ends the entered address and takes
/// the address of that Apple TV.
#[tokio::test]
async fn configure_link_without_advanced_setup_ends_the_entered_address() {
    local(async {
        let cfg = DeviceConfig {
            address: Some(IpAddr::from([192, 0, 2, 7])),
            manual_address: true,
            ..device()
        };
        let setup = Setup::start("configure-link-normal", &[&cfg], vec![new_found()]).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, true).await;
        page(&mut session, MENU).await;
        let options = answer(
            &mut session,
            json!({ "uc.action": CONFIGURE_DEVICE }),
            OPTIONS,
        )
        .await;
        assert!(options.field("address").is_none(), "{options:?}");
        let values = json!({ "device": new_found().id });
        assert_eq!(SetupResult::Completed, last(&mut session, values).await);
        let stored = setup.running.devices.get(&cfg.key).expect("stored");
        assert_eq!(new_found().known_ids, stored.known_ids);
        assert_eq!(new_found().address, stored.address);
        assert!(!stored.manual_address);
    })
    .await;
}

/// An advanced first setup by search of a configured device with an entered address shows the
/// kept address on the device page. The field value decides.
#[tokio::test]
async fn an_advanced_search_shows_the_kept_address() {
    local(async {
        let entered = IpAddr::from([192, 0, 2, 7]);
        let cfg = DeviceConfig {
            address: Some(entered),
            manual_address: true,
            ..device()
        };
        let has = Found {
            addresses: vec![entered, IpAddr::from([192, 0, 2, 9])],
            ..found_again()
        };
        let setup = Setup::start("advanced-search-entered", &[&cfg], vec![has]).await;
        let mut remote = setup.remote().await;
        let mut session = start_expert(&mut remote, false).await;
        page(&mut session, ADVANCED).await;
        answer(&mut session, json!({ "uc.mode": "search" }), CHOICE).await;
        answer(&mut session, json!({ "uc.choice": cfg.key }), PIN).await;
        let options = answer(&mut session, json!({ "pin": "1234" }), DEVICE).await;
        assert_eq!("192.0.2.7", field_value(&options, "address"));
        let values = json!({ "address": "" });
        assert_eq!(SetupResult::Completed, last(&mut session, values).await);
        let stored = setup.running.devices.get(&cfg.key).expect("stored");
        assert_eq!(Some(entered), stored.address);
        assert!(!stored.manual_address);
    })
    .await;
}

/// A change of the stored device while the options page is shown stays: the page changes
/// only its options. The Apple TV of the device itself keeps the stored ids; the ids and the
/// address that the running driver stored stay (merge).
#[tokio::test]
async fn configure_keeps_device_changes_from_during_the_page() {
    local(async {
        let cfg = device();
        let setup = Setup::start("configure", &[&cfg], vec![found_again()]).await;
        let mut remote = setup.remote().await;
        let mut session = start_expert(&mut remote, true).await;
        page(&mut session, MENU).await;
        let options = answer(
            &mut session,
            json!({ "uc.action": CONFIGURE_DEVICE }),
            OPTIONS,
        )
        .await;
        // The device itself is found: no item that keeps the identifiers.
        assert_eq!(vec!["UUID-1"], options.items("device"));
        assert_eq!("UUID-1", field_value(&options, "device"));
        assert_eq!(
            "IP address (leave empty to search the network)",
            field_label(&options, "address")
        );
        let moved = Some(IpAddr::from([192, 0, 2, 77]));
        let learned_ids: Vec<String> = cfg
            .known_ids
            .iter()
            .cloned()
            .chain(["NEW-ID".to_owned()])
            .collect();
        setup
            .running
            .devices
            .update(&cfg.key, |c| {
                c.name = "Renamed".into();
                c.known_ids.clone_from(&learned_ids);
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
            known_ids: learned_ids,
            address: moved,
            global_volume: false,
            siri_mode: SiriMode::Mrp,
            ..cfg
        };
        assert_eq!(vec![expected], setup.stored());
    })
    .await;
}

/// Without the advanced setup, the options page has no address and no Siri protocol: they keep
/// their values, also a manual address.
#[tokio::test]
async fn configure_without_advanced_setup_keeps_the_address_and_siri_mode() {
    local(async {
        let cfg = DeviceConfig {
            manual_address: true,
            siri_mode: SiriMode::Mrp,
            ..device()
        };
        // The Apple TV still has the entered address.
        let has = Found {
            addresses: vec![IpAddr::from([192, 0, 2, 6]), IpAddr::from([192, 0, 2, 9])],
            ..found_again()
        };
        let setup = Setup::start("configure-normal", &[&cfg], vec![has]).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, true).await;
        page(&mut session, MENU).await;
        let options = answer(
            &mut session,
            json!({ "uc.action": CONFIGURE_DEVICE }),
            OPTIONS,
        )
        .await;
        assert_eq!(["device", "global_volume"], options.field_ids().as_slice());
        let values = json!({ "device": "UUID-1", "global_volume": "false" });
        assert_eq!(SetupResult::Completed, last(&mut session, values).await);
        let expected = DeviceConfig {
            global_volume: false,
            ..cfg
        };
        assert_eq!(vec![expected], setup.stored());
    })
    .await;
}

/// The options page offers the device itself and the Apple TVs that are not configured. A
/// chosen Apple TV links the device to its ids and address. A name that the running driver
/// stores during the page stays. The options change only that device.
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
        let mut session = start_expert(&mut remote, true).await;
        page(&mut session, MENU).await;
        let devices = answer(
            &mut session,
            json!({ "uc.action": CONFIGURE_DEVICE }),
            "Configure a device",
        )
        .await;
        assert_eq!(
            vec![cfg.key.as_str(), den.key.as_str()],
            devices.items("uc.device")
        );
        assert_eq!("Choose an Apple TV", field_label(&devices, "uc.device"));
        let options = answer(&mut session, json!({ "uc.device": cfg.key }), OPTIONS).await;
        assert_eq!(vec!["UUID-1", "02:00:00:00:00:02"], options.items("device"));
        setup
            .running
            .devices
            .update(&cfg.key, |c| {
                c.name = "Renamed".into();
                c.address = Some(IpAddr::from([192, 0, 2, 77]));
            })
            .await
            .expect("stored");
        let values = json!({ "device": "02:00:00:00:00:02", "address": "", "siri_mode": "mrp" });
        assert_eq!(SetupResult::Completed, last(&mut session, values).await);
        let stored = setup.running.devices.get(&cfg.key).expect("stored");
        assert_eq!("Renamed", stored.name);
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
        let options = answer(
            &mut session,
            json!({ "uc.action": CONFIGURE_DEVICE }),
            OPTIONS,
        )
        .await;
        assert_eq!(vec!["02:00:00:00:00:02", ""], options.items("device"));
        assert_eq!("", field_value(&options, "device"));
        assert_eq!("Apple TV on the network", field_label(&options, "device"));
        let items = &options.field("device").expect("the list")["field"]["dropdown"]["items"];
        assert_eq!("Not in the list: no change", items[1]["label"]["en"]);
        let values = json!({ "device": "", "global_volume": "false" });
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
        let mut session = start_expert(&mut remote, true).await;
        page(&mut session, MENU).await;
        let options = answer(
            &mut session,
            json!({ "uc.action": CONFIGURE_DEVICE }),
            OPTIONS,
        )
        .await;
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

/// After a failed search, the options page has no list of Apple TVs, and the setup saves the
/// options.
#[tokio::test]
async fn options_page_after_a_failed_search_has_no_list() {
    local(async {
        let cfg = device();
        let setup = Setup::start("options-failed", &[&cfg], vec![new_found()]).await;
        setup.network.fail_scan.store(true, Ordering::Relaxed);
        let mut remote = setup.remote().await;
        let mut session = start_expert(&mut remote, true).await;
        page(&mut session, MENU).await;
        let options = answer(
            &mut session,
            json!({ "uc.action": CONFIGURE_DEVICE }),
            OPTIONS,
        )
        .await;
        assert_eq!(
            ["address", "global_volume", "siri_mode"],
            options.field_ids().as_slice()
        );
        let values = json!({ "global_volume": "false", "siri_mode": "mrp" });
        assert_eq!(SetupResult::Completed, last(&mut session, values).await);
        let expected = DeviceConfig {
            global_volume: false,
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
            json!({ "uc.action": CONFIGURE_DEVICE }),
            "Configure a device",
        )
        .await;
        let options = answer(&mut session, json!({ "uc.device": cfg.key }), OPTIONS).await;
        assert_eq!(["global_volume"], options.field_ids().as_slice());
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
        page(&mut session, CHOICE).await;
        let key = device_key(&new_found().id);
        let connecting = answer(&mut session, json!({ "uc.choice": key }), CONNECTING).await;
        assert!(connecting.is_confirmation(), "{connecting:?}");
        assert_eq!(1, setup.network.pairs.load(Ordering::Relaxed));
        session.abort().await.expect("abort");
        until("the end of the pairing", || flag.load(Ordering::Relaxed)).await;
        assert_eq!(Vec::<DeviceConfig>::new(), setup.stored());
    })
    .await;
}

/// A pairing that does not start in time ends the setup with a timeout and is dropped.
#[tokio::test]
async fn a_pairing_that_does_not_start_in_time_ends_the_setup() {
    local(async {
        let setup = Setup::start("pairing-limit", &[], vec![new_found()]).await;
        let flag = Arc::new(AtomicBool::new(false));
        setup.set_pairing(Pairing::Pending(flag.clone()));
        setup
            .network
            .short_pair_limit
            .store(true, Ordering::Relaxed);
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, false).await;
        page(&mut session, CHOICE).await;
        let key = device_key(&new_found().id);
        answer(&mut session, json!({ "uc.choice": key }), CONNECTING).await;
        let result = session.expect_result().await.expect("a result");
        assert_eq!(SetupResult::Failed("TIMEOUT".into()), result);
        assert!(flag.load(Ordering::Relaxed));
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

/// A wrong PIN starts a new pairing and shows the PIN page again with an error. A new start that
/// the Apple TV refuses for a short time is tried again. The last of [`MAX_WRONG_PINS`] wrong
/// PINs ends the setup.
#[tokio::test]
async fn wrong_pin_pairs_again_up_to_the_limit() {
    local(async {
        let setup = Setup::start("wrong_pin", &[], vec![new_found()]).await;
        let mut remote = setup.remote().await;
        let key = device_key(&new_found().id);
        let pairs = || setup.network.pairs.load(Ordering::Relaxed);

        // The Apple TV refuses the first two new starts after the wrong PIN.
        setup.network.wrong_pins.store(1, Ordering::Relaxed);
        let mut session = start(&mut remote, false).await;
        to_pin_page(&mut session, &key).await;
        assert_eq!(1, pairs());
        setup.network.refusals.store(2, Ordering::Relaxed);
        session
            .answer(json!({ "pin": "1111" }))
            .await
            .expect("answered");
        let SetupStep::Page(again) = after_connect(&mut session).await else {
            panic!("no PIN page");
        };
        assert_eq!(PIN, again.title());
        assert_eq!(Some(error_texts::NEW_PIN), again.error_message());
        assert_eq!(4, pairs());
        answer(&mut session, json!({ "pin": "2222" }), DEVICE).await;
        assert_eq!(
            ["1111", "2222"],
            setup.network.pins.lock().expect("lock").as_slice()
        );
        session.abort().await.expect("abort");

        setup
            .network
            .wrong_pins
            .store(MAX_WRONG_PINS, Ordering::Relaxed);
        let mut session = start(&mut remote, false).await;
        to_pin_page(&mut session, &key).await;
        for _ in 1..MAX_WRONG_PINS {
            answer(&mut session, json!({ "pin": "1111" }), PIN).await;
        }
        let result = last(&mut session, json!({ "pin": "1111" })).await;
        assert_eq!(SetupResult::Failed("AUTHORIZATION_ERROR".into()), result);
        assert_eq!(4 + MAX_WRONG_PINS, pairs());
        assert_eq!(Vec::<DeviceConfig>::new(), setup.stored());

        // A refused first start ends the setup: only a start after a wrong PIN is tried again.
        setup.network.refusals.store(1, Ordering::Relaxed);
        let mut session = start(&mut remote, false).await;
        page(&mut session, CHOICE).await;
        let result = last(&mut session, json!({ "uc.choice": key })).await;
        assert_eq!(SetupResult::Failed("AUTHORIZATION_ERROR".into()), result);
        setup.network.refusals.store(0, Ordering::Relaxed);

        // Starts that the Apple TV refuses until the retry limit end the setup.
        setup.network.wrong_pins.store(1, Ordering::Relaxed);
        let mut session = start(&mut remote, false).await;
        to_pin_page(&mut session, &key).await;
        let before = pairs();
        setup.network.refusals.store(usize::MAX, Ordering::Relaxed);
        session
            .answer(json!({ "pin": "1111" }))
            .await
            .expect("answered");
        let result = after_connect(&mut session).await;
        assert_eq!(
            SetupStep::Done(SetupResult::Failed("AUTHORIZATION_ERROR".into())),
            result
        );
        let tries = pairs() - before;
        assert!(tries >= 2, "{tries} starts");
        setup.network.refusals.store(0, Ordering::Relaxed);

        // A start error that is not transient is not tried again.
        setup.network.wrong_pins.store(1, Ordering::Relaxed);
        let mut session = start(&mut remote, false).await;
        to_pin_page(&mut session, &key).await;
        let before = pairs();
        setup.set_pairing(Pairing::MaxTries);
        let result = last(&mut session, json!({ "pin": "1111" })).await;
        assert_eq!(SetupResult::Failed("AUTHORIZATION_ERROR".into()), result);
        assert_eq!(1, pairs() - before);
        setup.set_pairing(Pairing::Ok);

        // Another error after a wrong PIN ends the setup.
        setup.network.wrong_pins.store(1, Ordering::Relaxed);
        setup.network.fail_finish.store(true, Ordering::Relaxed);
        let mut session = start(&mut remote, false).await;
        to_pin_page(&mut session, &key).await;
        answer(&mut session, json!({ "pin": "1111" }), PIN).await;
        let result = last(&mut session, json!({ "pin": "2222" })).await;
        assert_eq!(SetupResult::Failed("CONNECTION_REFUSED".into()), result);
        setup.network.fail_finish.store(false, Ordering::Relaxed);

        // An abort on the second PIN page stores nothing.
        setup.network.wrong_pins.store(1, Ordering::Relaxed);
        let mut session = start(&mut remote, false).await;
        to_pin_page(&mut session, &key).await;
        answer(&mut session, json!({ "pin": "1111" }), PIN).await;
        session.abort().await.expect("abort");
        assert_eq!(Vec::<DeviceConfig>::new(), setup.stored());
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
        let choice = answer(&mut session, json!({ "uc.action": "add" }), CHOICE).await;
        assert_eq!(vec![device_key(&new_found().id)], choice.items("uc.choice"));
        session.abort().await.expect("abort");

        // Only the configured one.
        *setup.network.found.lock().expect("lock") = vec![found_again()];
        let mut session = start(&mut remote, true).await;
        page(&mut session, MENU).await;
        let again = answer(&mut session, json!({ "uc.action": "add" }), ONLY_CONFIGURED).await;
        assert_eq!(
            Some("Living Room is already set up."),
            again.error_message()
        );
        session.abort().await.expect("abort");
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
        // The fake scan fails with a timeout.
        let result = session.expect_result().await.expect("a result");
        assert_eq!(SetupResult::Failed("TIMEOUT".into()), result);
        setup.network.fail_scan.store(false, Ordering::Relaxed);

        setup.set_pairing(Pairing::Fail);
        let mut session = start(&mut remote, false).await;
        page(&mut session, CHOICE).await;
        let result = last(&mut session, json!({ "uc.choice": key })).await;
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

/// The backup page of the advanced setup has the stored devices with their Siri mode. It
/// changes nothing.
#[tokio::test]
async fn backup_page_has_the_devices() {
    local(async {
        let cfg = DeviceConfig {
            siri_mode: SiriMode::Mrp,
            ..device()
        };
        let setup = Setup::start("backup", &[&cfg], Vec::new()).await;
        let mut remote = setup.remote().await;
        let mut session = start_expert(&mut remote, true).await;
        page(&mut session, MENU).await;
        let backup = answer(&mut session, json!({ "uc.action": "backup" }), "Backup").await;
        assert_eq!(
            "To back up, copy the text in the field below and keep it safe: it holds the \
             pairing keys.",
            field_value(&backup, "uc.info")["en"]
        );
        assert_eq!("Backup", field_label(&backup, "uc.config"));
        let text = field_value(&backup, "uc.config")
            .as_str()
            .expect("text")
            .to_owned();
        let list: Value = serde_json::from_str(&text).expect("json");
        assert_eq!(cfg.key, list[0]["key"]);
        assert_eq!(cfg.pairing_id, list[0]["id"]);
        assert_eq!("mrp", list[0]["siri_mode"]);
        let result = last(&mut session, json!({ "uc.config": "x" })).await;
        assert_eq!(SetupResult::Completed, result);
        assert_eq!(vec![cfg], setup.stored());
    })
    .await;
}

/// A list on the restore page replaces the devices; a list that fails the check of a device is
/// refused on the same page. An unknown Siri mode is restored as Auto.
#[tokio::test]
async fn restore_page_restores_the_devices() {
    local(async {
        let cfg = DeviceConfig {
            siri_mode: SiriMode::Mrp,
            ..device()
        };
        let setup = Setup::start("restore", &[&cfg], Vec::new()).await;
        let list = serde_json::to_value([&cfg]).expect("json");
        let mut remote = setup.remote().await;
        let mut session = start_expert(&mut remote, true).await;
        page(&mut session, MENU).await;
        let title = "Restore a backup";
        let restore = answer(&mut session, json!({ "uc.action": "restore" }), title).await;
        assert_eq!(
            "Paste the text of a backup of this integration into the field below and continue. \
             It replaces all configured Apple TVs.",
            field_value(&restore, "uc.info")["en"]
        );
        assert_eq!("Backup", field_label(&restore, "uc.config"));
        assert_eq!("", field_value(&restore, "uc.config"));

        let again = answer(&mut session, json!({ "uc.config": "x" }), title).await;
        assert_eq!(
            Some("This is not a backup of this integration (line 1, column 1)."),
            again.error_message()
        );
        let mut bad = list.clone();
        bad[0]["key"] = "000000000000".into();
        let again = answer(&mut session, json!({ "uc.config": bad.to_string() }), title).await;
        assert!(again.error_message().is_some(), "{again:?}");
        // An unknown Siri mode is restored as Auto.
        let mut renamed = list;
        renamed[0]["name"] = "Bedroom".into();
        renamed[0]["siri_mode"] = "fast".into();
        let result = last(&mut session, json!({ "uc.config": renamed.to_string() })).await;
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

/// A restore that adds a device starts a device without an actor again, also when the backup
/// does not change that device.
#[tokio::test]
async fn a_restore_starts_a_device_without_an_actor() {
    local(async {
        let (cfg, den) = (device(), other());
        let setup = Setup::start("restore-start-again", &[&cfg], Vec::new()).await;
        past_the_limit(&setup.actors, &setup.running, 0).await;
        let list = serde_json::to_value([&cfg, &den]).expect("json");
        let mut remote = setup.remote().await;
        let mut session = start_expert(&mut remote, true).await;
        page(&mut session, MENU).await;
        answer(
            &mut session,
            json!({ "uc.action": "restore" }),
            "Restore a backup",
        )
        .await;
        let result = last(&mut session, json!({ "uc.config": list.to_string() })).await;
        assert_eq!(SetupResult::Completed, result);
        // One start for each device.
        until("the started devices", || {
            setup.actors.borrow().len() == RESTARTS + 3
        })
        .await;
        // The manager handles the request and the store change before this read.
        setup.running.reader.devices().await;
        let actors = setup.actors.borrow();
        assert_eq!(RESTARTS + 3, actors.len(), "one start each");
        let started = |cfg: &DeviceConfig| actors[RESTARTS + 1..].iter().any(|a| a.cfg == *cfg);
        assert!(started(&cfg), "the device without an actor");
        assert!(started(&den), "the added device");
    })
    .await;
}

/// An advanced first setup restores a backup when the advanced page chose it.
#[tokio::test]
async fn a_first_setup_restores_a_backup() {
    local(async {
        let setup = Setup::start("first-restore", &[], Vec::new()).await;
        let mut remote = setup.remote().await;
        let mut session = start_expert(&mut remote, false).await;
        page(&mut session, ADVANCED).await;
        answer(
            &mut session,
            json!({ "uc.mode": "restore" }),
            "Restore a backup",
        )
        .await;
        let list = serde_json::to_string(&[device()]).expect("json");
        let result = last(&mut session, json!({ "uc.config": list })).await;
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
        // The device page also with one device.
        let devices = answer(
            &mut session,
            json!({ "uc.action": "remove" }),
            "Remove a device",
        )
        .await;
        assert_eq!(vec![cfg.key.as_str()], devices.items("uc.device"));
        let result = last(&mut session, json!({ "uc.device": cfg.key })).await;
        assert_eq!(SetupResult::Completed, result);
        assert_eq!(Vec::<String>::new(), setup.keys());
        until("the stop of the actor", || {
            setup.actors.borrow_mut()[0].messages() == ["Stop(true)"]
        })
        .await;
    })
    .await;
}

/// The label of the item `id` of the dropdown `field`.
fn item_label<'a>(page: &'a SetupPage, field: &str, id: &str) -> &'a Value {
    let items = &page.field(field).expect("the field")["field"]["dropdown"]["items"];
    let items = items.as_array().expect("items");
    let item = items.iter().find(|item| item["id"] == id).expect("item");
    &item["label"]["en"]
}

/// The hook marks only a device that rejected the credentials: not a device that is fine, a
/// device without a link, or a removed device.
#[tokio::test]
async fn attention_marks_only_a_lost_pairing() {
    let dir = test_dir("setup-attention-hook");
    let lost = LostPairings::default();
    let setup = AppleTvSetup {
        network: Arc::<FakeNetwork>::default(),
        store: open_devices(&dir).await.expect("open"),
        lost: lost.clone(),
        host: crate::driver::host::host().0,
    };
    let (cfg, den) = (device(), other());
    let mut living_room = lost.mark(cfg.key.as_str().into());
    let mut mark = lost.mark(den.key.as_str().into());

    mark.set(true);
    living_room.set(false);
    assert_eq!(Some(Text::from("Pair again")), setup.attention(&den));
    assert_eq!(None, setup.attention(&cfg));
    // No link has the key.
    let unknown = DeviceConfig {
        key: "UNKNOWN".into(),
        ..device()
    };
    assert_eq!(None, setup.attention(&unknown));

    // The pairing works again.
    mark.set(false);
    assert_eq!(None, setup.attention(&den));

    // The device manager removed the device.
    mark.set(true);
    lost.remove(&den.key);
    assert_eq!(None, setup.attention(&den));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The page with the configured devices marks a device after its actor reported that the
/// device rejected the credentials, and an own action has it selected. A device where another
/// device answers at the address is not marked. The mark ends with the next other status, and
/// when the device is removed.
#[tokio::test]
async fn a_lost_pairing_is_marked_on_the_device_page() {
    local(async {
        let (cfg, den) = (device(), other());
        let setup = Setup::start("attention", &[&cfg, &den], Vec::new()).await;
        let lost = &setup.running.lost;
        // A status of the actor of the device with `key`.
        let status = |key: &str, status, rejected| {
            let actors = setup.actors.borrow();
            let actor = actors.iter().find(|a| *a.key == *key);
            actor.expect("the actor").status(status, rejected);
        };
        // Another device answers at the address of `cfg`.
        status(&cfg.key, DeviceStatus::AuthError, false);
        let keys = vec![cfg.key.as_str(), den.key.as_str()];
        let plain = format!("Living Room ({})", cfg.key);
        let mut remote = setup.remote().await;

        status(&den.key, DeviceStatus::AuthError, true);
        until("the mark", || lost.contains(&den.key)).await;
        assert!(!lost.contains(&cfg.key));
        // Only an own action has the marked device selected.
        for (action, title, selected) in [
            (PAIR, "Pair a device again", &den.key),
            (CONFIGURE_DEVICE, "Configure a device", &den.key),
            ("remove", "Remove a device", &cfg.key),
        ] {
            let mut session = start_expert(&mut remote, true).await;
            page(&mut session, MENU).await;
            let devices = answer(&mut session, json!({ "uc.action": action }), title).await;
            assert_eq!(keys, devices.items("uc.device"), "{action}");
            assert_eq!(plain, *item_label(&devices, "uc.device", &cfg.key));
            assert_eq!(
                format!("! Den ({}): Pair again", den.key),
                *item_label(&devices, "uc.device", &den.key)
            );
            assert_eq!(selected, field_value(&devices, "uc.device"), "{action}");
            session.abort().await.expect("abort");
        }

        // The actor tries the pairing again: no mark.
        status(&den.key, DeviceStatus::Disconnected, false);
        until("no mark", || !lost.contains(&den.key)).await;
        let mut session = start_expert(&mut remote, true).await;
        page(&mut session, MENU).await;
        let devices = answer(
            &mut session,
            json!({ "uc.action": PAIR }),
            "Pair a device again",
        )
        .await;
        assert_eq!(
            format!("Den ({})", den.key),
            *item_label(&devices, "uc.device", &den.key)
        );
        assert_eq!(&cfg.key, field_value(&devices, "uc.device"));
        session.abort().await.expect("abort");

        // A removed device has no mark.
        status(&den.key, DeviceStatus::AuthError, true);
        until("the mark", || lost.contains(&den.key)).await;
        let mut session = start(&mut remote, true).await;
        page(&mut session, MENU).await;
        let title = "Remove a device";
        answer(&mut session, json!({ "uc.action": "remove" }), title).await;
        let result = last(&mut session, json!({ "uc.device": den.key })).await;
        assert_eq!(SetupResult::Completed, result);
        until("the removed mark", || !lost.contains(&den.key)).await;
    })
    .await;
}

/// Fails when a setup event comes within `time`. Other messages, for example the entities of a
/// new device, are skipped.
async fn no_setup_event(remote: &mut TestRemote, time: Duration) {
    // Own limit: the caller sets the wait time.
    let end = tokio::time::Instant::now() + time;
    while let Ok(message) = tokio::time::timeout_at(end, remote.next_message()).await {
        let message = message.expect("a message");
        assert_ne!("driver_setup_change", message["msg"], "{message}");
    }
}
