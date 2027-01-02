// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::config_store::UnknownFields;
use crate::config_store::open_devices;
use crate::config_store::tests::{device, password, test_dir, user_token, with_unknown};
use crate::device::{DeviceEvent, DeviceStatus, local};
use crate::driver::manager::tests::{Actors, Running, fake_actors, other, past_the_limit};
use crate::panics::RESTARTS;
use crate::test_support::{keep_logs, take_logs, until, until_async};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use ucr_integration::i18n::Args;
use ucr_integration_testing::{SetupPage, SetupResult, SetupSession, SetupStep, TestRemote};

mod music_tests;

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
            let error = setup_error(&e, Secret::Pin);
            assert_eq!(kind, error.kind(), "{e}");
            assert_eq!(Some(&text), error.message(), "{e}");
            // Only the text of a secret that was not accepted depends on the secret.
            let error = setup_error(&e, Secret::Password);
            assert_eq!(kind, error.kind(), "{e}");
            let text = if e.is_auth() {
                Text::en(t::WRONG_PASSWORD)
            } else {
                text.clone()
            };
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
fn stored_address_is_the_typed_address_of_the_device() {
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
        // A typed IPv6 address of the device is stored, also when the device has IPv4.
        (&mixed[..], Some(v6), Some(v6)),
        // A link-local address is not stored, also when it is typed.
        (&mixed[..], Some(local), Some(second)),
        (&mixed[..2], None, Some(v6)),
        (&mixed[..2], Some(local), Some(v6)),
        (&link_local[..], None, None),
        (&link_local[..], Some(local), None),
        (&link_local[..], Some(first), None),
        (&all[..], None, Some(first)),
        (&all[..], Some(first), Some(first)),
        (&all[..], Some(second), Some(second)),
        (&all[..], Some(v6), Some(v6)),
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
        password_required: false,
        home_only: false,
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

    // A missing value keeps the play/pause option.
    for (start, value, expected) in [
        (true, None, true),
        (false, None, false),
        (true, Some("false"), false),
        (false, Some("true"), true),
    ] {
        let mut cfg = DeviceConfig {
            play_pause_key: start,
            ..base.clone()
        };
        let values = value.map_or_default(|v| vec![("play_pause_key", v)]);
        configure_with(&mut cfg, &list, None, &values);
        assert_eq!(expected, cfg.play_pause_key, "{start} {value:?}");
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
        play_pause_key: false,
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

/// The Music User Token comes from the device that the setup returns: a sign-in sets it, a
/// sign-out removes it, and a setup that did not change it keeps it.
#[test]
fn merged_takes_the_user_token_of_the_setup() {
    let base = device();
    let signed_in = DeviceConfig {
        apple_music_user_token: user_token("user-token"),
        ..base.clone()
    };
    let stored = DeviceConfig {
        name: "Renamed".into(),
        ..base.clone()
    };
    let merged_in = merged(Some(&base), &stored, signed_in.clone());
    assert_eq!(user_token("user-token"), merged_in.apple_music_user_token);
    let stored_in = DeviceConfig {
        name: "Renamed".into(),
        ..signed_in.clone()
    };
    let merged_out = merged(Some(&signed_in), &stored_in, base);
    assert_eq!(None, merged_out.apple_music_user_token);
    let options = DeviceConfig {
        global_volume: false,
        ..signed_in.clone()
    };
    let merged_options = merged(Some(&signed_in), &stored_in, options);
    assert_eq!(
        user_token("user-token"),
        merged_options.apple_music_user_token
    );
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
        password_required: false,
        home_only: false,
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
        pages::password("Living Room"),
        pages::device(&cfg, true),
        pages::configure(&cfg, &[new_found()], true, true, false),
        pages::configure(&cfg, &[new_found()], true, false, true),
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

#[allow(
    unused_qualifications,
    reason = "the `#[proptest]` macro writes full paths that the lint finds not needed"
)]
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
                password_required: false,
                home_only: false,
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
    /// Fails with the error of an Apple TV that allows only people of its home.
    HomeOnly,
    /// Starts when the test notifies.
    Gate(Arc<tokio::sync::Notify>),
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
    /// The number of scans.
    scans: AtomicUsize,
    /// The number of searches for a configured device.
    finds: AtomicUsize,
    /// The number of started pairings.
    pairs: AtomicUsize,
    /// The PINs that were sent.
    pins: Mutex<Vec<String>>,
    /// The AirPlay passwords that were sent in place of a PIN.
    passwords: Mutex<Vec<AirplayPassword>>,
    /// Each end of a pairing fails.
    fail_finish: AtomicBool,
    /// The number of ends of a pairing that fail next with a wrong PIN or a wrong AirPlay
    /// password.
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
        self.scans.fetch_add(1, Ordering::Relaxed);
        std::future::ready(if self.fail_scan.load(Ordering::Relaxed) {
            Err(ratv::Error::Timeout)
        } else {
            Ok(self.found.lock().expect("lock").clone())
        })
    }

    async fn find(&self, _: &DeviceConfig) -> Result<Option<Found>, ratv::Error> {
        self.finds.fetch_add(1, Ordering::Relaxed);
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
            Pairing::HomeOnly => Err(home_only_error()),
            Pairing::Gate(gate) => {
                gate.notified().await;
                Ok(())
            }
        }
    }

    fn finish(
        &self,
        (): (),
        pin: &str,
    ) -> impl Future<Output = Result<Credentials, ratv::Error>> + Send {
        self.pins.lock().expect("lock").push(pin.to_owned());
        std::future::ready(self.finished())
    }

    fn finish_with_password(
        &self,
        (): (),
        password: &AirplayPassword,
    ) -> impl Future<Output = Result<Credentials, ratv::Error>> + Send {
        self.passwords.lock().expect("lock").push(password.clone());
        std::future::ready(self.finished())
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

impl FakeNetwork {
    /// The result of the end of a pairing, with a PIN or with an AirPlay password. A wrong
    /// secret is the pairing error of ratv for a wrong PIN.
    fn finished(&self) -> Result<Credentials, ratv::Error> {
        let wrong = self
            .wrong_pins
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1))
            .is_ok();
        if wrong {
            Err(ratv::Error::Hap(ratv_hap::Error::Device(
                ratv_hap::DeviceError::Authentication,
            )))
        } else if self.fail_finish.load(Ordering::Relaxed) {
            Err(std::io::Error::from(std::io::ErrorKind::ConnectionReset).into())
        } else {
            Ok(new_credentials())
        }
    }

    /// The AirPlay passwords that were sent in place of a PIN.
    fn sent_passwords(&self) -> Vec<AirplayPassword> {
        self.passwords.lock().expect("lock").clone()
    }

    /// The number of ends of a pairing, with a PIN or with an AirPlay password.
    fn finishes(&self) -> usize {
        self.pins.lock().expect("lock").len() + self.passwords.lock().expect("lock").len()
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

#[allow(clippy::future_not_send, reason = "the fake actors are in an `Rc`")]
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
        password_required: false,
        home_only: false,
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
        password_required: false,
        home_only: false,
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
        // Without the advanced setup: no address and no play/pause option.
        assert_eq!(["global_volume"], options.field_ids().as_slice());
        assert_eq!(true, *field_value(&options, "global_volume"));
        // A `siri_mode` in the answer is accepted and not stored.
        let values = json!({ "global_volume": "false", "siri_mode": "mrp" });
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
            play_pause_key: true,
            airplay_password: None,
            apple_music_user_token: None,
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
/// address and the play/pause option, and no `siri_mode`.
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
            ["address", "global_volume", "play_pause_key"],
            options.field_ids().as_slice()
        );
        assert_eq!("192.0.2.8", field_value(&options, "address"));
        assert_eq!(
            "IP address (leave empty to search the network)",
            field_label(&options, "address")
        );
        // A bad address shows the page again.
        let again = answer(&mut session, json!({ "address": "x" }), DEVICE).await;
        assert_eq!(Some("Invalid IP address"), again.error_message());
        // Missing fields keep their values.
        assert_eq!(SetupResult::Completed, last(&mut session, json!({})).await);
        let stored = setup.stored();
        assert!(stored[0].manual_address && stored[0].global_volume);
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

/// A first setup of a configured Apple TV keeps its key, name, volume option and play/pause
/// option.
#[tokio::test]
async fn a_first_setup_of_a_configured_apple_tv_keeps_its_key() {
    local(async {
        let cfg = DeviceConfig {
            global_volume: false,
            play_pause_key: false,
            ..device()
        };
        let setup = Setup::start("first-again", &[&cfg], vec![found_again()]).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, false).await;
        to_pin_page(&mut session, &cfg.key).await;
        let options = answer(&mut session, json!({ "pin": "1234" }), DEVICE).await;
        assert_eq!(false, *field_value(&options, "global_volume"));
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
            play_pause_key: false,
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
        // Has the typed link-local IPv6 address but stores its IPv4 address.
        let unstored = Found {
            address: Some(IpAddr::from([192, 0, 2, 20])),
            addresses: vec![
                IpAddr::from([192, 0, 2, 20]),
                "fe80::8".parse().expect("ip"),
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
                "fe80::8",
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
        let values = json!({
            "device": "UUID-1",
            "address": "",
            "global_volume": "false",
        });
        assert_eq!(SetupResult::Completed, last(&mut session, values).await);
        let expected = DeviceConfig {
            name: "Renamed".into(),
            known_ids: learned_ids,
            address: moved,
            global_volume: false,
            ..cfg
        };
        assert_eq!(vec![expected], setup.stored());
    })
    .await;
}

/// Without the advanced setup, the options page has no address and no play/pause option: they
/// keep their values, also a manual address.
#[tokio::test]
async fn configure_without_advanced_setup_keeps_the_address_and_play_pause_key() {
    local(async {
        let cfg = DeviceConfig {
            manual_address: true,
            play_pause_key: false,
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
        let values =
            json!({ "device": "02:00:00:00:00:02", "address": "", "global_volume": "false" });
        assert_eq!(SetupResult::Completed, last(&mut session, values).await);
        let stored = setup.running.devices.get(&cfg.key).expect("stored");
        assert_eq!("Renamed", stored.name);
        assert_eq!(new_found().known_ids, stored.known_ids);
        assert_eq!(new_found().address, stored.address);
        assert!(!stored.global_volume);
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
            ["address", "global_volume", "play_pause_key"],
            options.field_ids().as_slice()
        );
        assert_eq!(true, *field_value(&options, "play_pause_key"));
        let values = json!({
            "address": "192.0.2.50",
            "play_pause_key": "false",
        });
        assert_eq!(SetupResult::Completed, last(&mut session, values).await);
        let expected = DeviceConfig {
            address: Some(IpAddr::from([192, 0, 2, 50])),
            manual_address: true,
            play_pause_key: false,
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
            ["address", "global_volume", "play_pause_key"],
            options.field_ids().as_slice()
        );
        // A `siri_mode` in the answer is accepted and not stored.
        let values = json!({ "global_volume": "false", "siri_mode": "mrp" });
        assert_eq!(SetupResult::Completed, last(&mut session, values).await);
        let expected = DeviceConfig {
            global_volume: false,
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
        let values = json!({ "address": "x", "global_volume": "false" });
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

/// The backup page of the advanced setup has the stored devices with their play/pause option and no
/// `siri_mode`. It changes nothing.
#[tokio::test]
async fn backup_page_has_the_devices() {
    local(async {
        let cfg = DeviceConfig {
            play_pause_key: false,
            ..device()
        };
        let setup = Setup::start("backup", &[&cfg], Vec::new()).await;
        let mut remote = setup.remote().await;
        let mut session = start_expert(&mut remote, true).await;
        page(&mut session, MENU).await;
        let backup = answer(&mut session, json!({ "uc.action": "backup" }), "Backup").await;
        assert_eq!(
            "To back up, copy the text in the field below and keep it safe: it holds the \
             pairing keys, the AirPlay passwords and the Apple Music user tokens.",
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
        assert!(list[0].get("siri_mode").is_none(), "{text}");
        assert_eq!(false, list[0]["play_pause_key"]);
        let result = last(&mut session, json!({ "uc.config": "x" })).await;
        assert_eq!(SetupResult::Completed, result);
        assert_eq!(vec![cfg], setup.stored());
    })
    .await;
}

/// A list on the restore page replaces the devices; a list that fails the check of a device is
/// refused on the same page. A `siri_mode` of a device in the list is not stored.
#[tokio::test]
async fn restore_page_restores_the_devices() {
    local(async {
        let cfg = DeviceConfig {
            play_pause_key: false,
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
        // A `siri_mode` of the device is not stored.
        let mut renamed = list;
        renamed[0]["name"] = "Bedroom".into();
        renamed[0]["siri_mode"] = "mrp".into();
        let result = last(&mut session, json!({ "uc.config": renamed.to_string() })).await;
        assert_eq!(SetupResult::Completed, result);
        let expected = DeviceConfig {
            name: "Bedroom".into(),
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
        passwords: PasswordMarks::default(),
        access: AccessMarks::default(),
        host: crate::driver::host::host().0,
        music: MusicSetup::new(None, dir.clone(), tokio::sync::watch::channel(None).0),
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

/// The page that asks for the AirPlay password in place of the PIN.
const PASSWORD_PAGE: &str = "AirPlay password";
/// The text for a password that the Apple TV did not accept.
const NOT_ACCEPTED: &str = "The Apple TV did not accept the AirPlay password.";
/// The text for a password of more than 255 characters.
const TOO_LONG: &str = "The AirPlay password is too long (255 characters at most).";
/// A password with letters outside ASCII, special characters and a space at the end.
const ENTERED: &str = "Blåbär & grädde 100% ";

/// [`new_found`] that announces that it requires an AirPlay password.
fn new_found_with_flag() -> Found {
    Found {
        password_required: true,
        ..new_found()
    }
}

/// [`found_again`] that announces that it requires an AirPlay password.
fn found_again_with_flag() -> Found {
    Found {
        password_required: true,
        ..found_again()
    }
}

/// `text` as an AirPlay password.
fn secret(text: &str) -> AirplayPassword {
    AirplayPassword::from(text.to_owned())
}

/// [`device`] with the stored AirPlay password `text`.
fn device_with_password(text: &str) -> DeviceConfig {
    DeviceConfig {
        airplay_password: password(text),
        ..device()
    }
}

/// A first setup up to the password page of the found Apple TV with the key `key`.
async fn to_password_page(setup: &mut SetupSession<'_>, key: &str) -> SetupPage {
    page(setup, CHOICE).await;
    answer(setup, json!({ "uc.choice": key }), PASSWORD_PAGE).await
}

/// Chooses `action` in the menu and returns the next page, which must have the title.
async fn menu_action(setup: &mut SetupSession<'_>, action: &str, title: &str) -> SetupPage {
    page(setup, MENU).await;
    answer(setup, json!({ "uc.action": action }), title).await
}

/// Answers the password page and returns the password page that shows again, after the
/// [`CONNECTING`] page if it shows.
async fn password_again(setup: &mut SetupSession<'_>, text: &str) -> SetupPage {
    setup
        .answer(json!({ "airplay_password": text }))
        .await
        .expect("answered");
    match after_connect(setup).await {
        SetupStep::Page(page) if page.title() == PASSWORD_PAGE => page,
        step => panic!("no password page: {step:?}"),
    }
}

/// Checks that the page has the AirPlay password field with the label: a password field without
/// a pattern and without a value.
fn assert_password_field(page: &SetupPage, label: &str) {
    assert_eq!(label, field_label(page, "airplay_password"), "{page:?}");
    let field = &page.field("airplay_password").expect("the field")["field"];
    let password = &field["password"];
    assert!(password.is_object(), "{field}");
    assert_eq!(Value::Null, password["value"], "{field}");
    assert_eq!(Value::Null, password["regex"], "{field}");
}

/// Marks the device with `key` as one that needs an AirPlay password, as its actor does.
#[allow(clippy::future_not_send, reason = "the fake actors are in an `Rc`")]
async fn mark_password(setup: &Setup, key: &str) {
    {
        let actors = setup.actors.borrow();
        let actor = actors.iter().find(|a| *a.key == *key);
        let actor = actor.expect("the actor");
        actor.sink.send_event(DeviceEvent::PasswordNeeded(true));
    }
    until("the password mark", || {
        setup.running.passwords.contains(key)
    })
    .await;
}

/// The messages that the actor of the first device got, after the manager handled the requests
/// and the store changes of the setup.
#[allow(clippy::future_not_send, reason = "the fake actors are in an `Rc`")]
async fn actor_messages(setup: &Setup) -> Vec<String> {
    // The manager handles a store change and a request before this read.
    setup.running.reader.devices().await;
    setup.actors.borrow_mut()[0].messages()
}

/// The options page of the one configured device `cfg`, in a new driver for the test `name`
/// whose scan finds `found`. With `marked`, the device needs an AirPlay password.
#[allow(clippy::future_not_send, reason = "the fake actors are in an `Rc`")]
async fn configure_page(
    name: &str,
    cfg: &DeviceConfig,
    found: Vec<Found>,
    marked: bool,
) -> SetupPage {
    let setup = Setup::start(name, &[cfg], found).await;
    if marked {
        mark_password(&setup, &cfg.key).await;
    }
    let mut remote = setup.remote().await;
    let mut session = start(&mut remote, true).await;
    let options = menu_action(&mut session, CONFIGURE_DEVICE, OPTIONS).await;
    session.abort().await.expect("abort");
    options
}

/// Restores the backup `text` in an advanced setup, which must complete.
async fn restore(remote: &mut TestRemote, text: &str) {
    let mut session = start_expert(remote, true).await;
    menu_action(&mut session, "restore", "Restore a backup").await;
    let result = last(&mut session, json!({ "uc.config": text })).await;
    assert_eq!(SetupResult::Completed, result);
}

/// A new Apple TV that announces that it requires an AirPlay password gets the password page
/// after the page of the pairing start, and no PIN page. The pairing ends with the password, and
/// the device is stored with it.
#[tokio::test]
async fn a_new_device_with_the_flag_gets_the_password_page() {
    local(async {
        let setup = Setup::start("password-new", &[], vec![new_found_with_flag()]).await;
        // The pairing start waits, so that its page shows.
        let gate = Arc::new(tokio::sync::Notify::new());
        setup.set_pairing(Pairing::Gate(gate.clone()));
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, false).await;
        page(&mut session, CHOICE).await;
        let key = device_key(&new_found().id);
        let connecting = answer(&mut session, json!({ "uc.choice": key }), CONNECTING).await;
        assert!(connecting.is_confirmation(), "{connecting:?}");
        gate.notify_one();
        let asked = page(&mut session, PASSWORD_PAGE).await;
        assert_eq!(["airplay_password"], asked.field_ids().as_slice());
        assert_password_field(&asked, "Enter the AirPlay password of Bedroom");
        answer(&mut session, json!({ "airplay_password": "tv-1" }), DEVICE).await;
        assert_eq!(SetupResult::Completed, last(&mut session, json!({})).await);

        assert_eq!(1, setup.network.pairs.load(Ordering::Relaxed));
        assert_eq!(vec![secret("tv-1")], setup.network.sent_passwords());
        assert_eq!(1, setup.network.finishes(), "no end with a PIN");
        let stored = setup.stored();
        assert_eq!(vec![key], setup.keys());
        assert_eq!(password("tv-1"), stored[0].airplay_password);
        assert_eq!(new_credentials(), stored[0].credentials);
    })
    .await;
}

/// A new Apple TV that does not announce it gets the PIN page and is stored without a password.
#[tokio::test]
async fn a_new_device_without_the_flag_gets_the_pin_page() {
    local(async {
        let setup = Setup::start("password-no-flag", &[], vec![new_found()]).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, false).await;
        // The page after the choice is the PIN page.
        to_pin_page(&mut session, &device_key(&new_found().id)).await;
        answer(&mut session, json!({ "pin": "1234" }), DEVICE).await;
        assert_eq!(SetupResult::Completed, last(&mut session, json!({})).await);
        assert_eq!(
            Vec::<AirplayPassword>::new(),
            setup.network.sent_passwords()
        );
        assert_eq!(1, setup.network.finishes());
        assert_eq!(None, setup.stored()[0].airplay_password);
    })
    .await;
}

/// An empty or missing password shows the password page again. The pairing stays, and nothing
/// is sent.
#[tokio::test]
async fn an_empty_or_missing_password_is_asked_again() {
    local(async {
        let setup = Setup::start("password-empty", &[], vec![new_found_with_flag()]).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, false).await;
        to_password_page(&mut session, &device_key(&new_found().id)).await;
        for values in [json!({ "airplay_password": "" }), json!({})] {
            let again = answer(&mut session, values.clone(), PASSWORD_PAGE).await;
            assert_eq!(Some("INVALID_INPUT"), again.error(), "{values}");
            assert_eq!(
                Some("Enter the AirPlay password."),
                again.error_message(),
                "{values}"
            );
        }
        assert_eq!(1, setup.network.pairs.load(Ordering::Relaxed));
        assert_eq!(0, setup.network.finishes());
        session.abort().await.expect("abort");
        assert_eq!(Vec::<DeviceConfig>::new(), setup.stored());
    })
    .await;
}

/// The password is sent and stored as the user entered it, with letters outside ASCII, special
/// characters and spaces at both ends.
#[tokio::test]
async fn a_password_is_used_as_entered() {
    local(async {
        let setup = Setup::start("password-as-entered", &[], vec![new_found_with_flag()]).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, false).await;
        to_password_page(&mut session, &device_key(&new_found().id)).await;
        let entered = format!(" {ENTERED}");
        answer(&mut session, json!({ "airplay_password": entered }), DEVICE).await;
        assert_eq!(vec![secret(&entered)], setup.network.sent_passwords());
        assert_eq!(SetupResult::Completed, last(&mut session, json!({})).await);
        assert_eq!(password(&entered), setup.stored()[0].airplay_password);
    })
    .await;
}

/// A password of 256 characters shows the page again, on the password page and on the options
/// page, and nothing is sent. A password of 255 characters outside ASCII is accepted.
#[tokio::test]
async fn a_password_of_256_characters_is_asked_again() {
    local(async {
        let (long, fits) = ("å".repeat(256), "å".repeat(255));

        let setup = Setup::start("password-long", &[], vec![new_found_with_flag()]).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, false).await;
        to_password_page(&mut session, &device_key(&new_found().id)).await;
        let values = json!({ "airplay_password": long });
        let again = answer(&mut session, values, PASSWORD_PAGE).await;
        assert_eq!(Some("INVALID_INPUT"), again.error());
        assert_eq!(Some(TOO_LONG), again.error_message());
        assert_eq!(1, setup.network.pairs.load(Ordering::Relaxed));
        assert_eq!(0, setup.network.finishes());
        answer(&mut session, json!({ "airplay_password": fits }), DEVICE).await;
        assert_eq!(vec![secret(&fits)], setup.network.sent_passwords());
        session.abort().await.expect("abort");

        let cfg = device_with_password("old");
        let setup = Setup::start("password-long-configure", &[&cfg], Vec::new()).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, true).await;
        menu_action(&mut session, CONFIGURE_DEVICE, OPTIONS).await;
        let values = json!({ "airplay_password": long });
        let again = answer(&mut session, values, OPTIONS).await;
        assert_eq!(Some("INVALID_INPUT"), again.error());
        assert_eq!(Some(TOO_LONG), again.error_message());
        assert_eq!(vec![cfg.clone()], setup.stored());
        let values = json!({ "airplay_password": fits });
        assert_eq!(SetupResult::Completed, last(&mut session, values).await);
        assert_eq!(password(&fits), setup.stored()[0].airplay_password);
        assert_eq!(0, setup.network.pairs.load(Ordering::Relaxed));
        assert_eq!(0, setup.network.finishes());
    })
    .await;
}

/// A password that the Apple TV does not accept starts a new pairing and shows the password
/// page again with the text. The setup goes on with the next password.
#[tokio::test]
async fn a_wrong_password_asks_again_with_a_new_pairing() {
    local(async {
        let setup = Setup::start("password-wrong", &[], vec![new_found_with_flag()]).await;
        setup.network.wrong_pins.store(1, Ordering::Relaxed);
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, false).await;
        to_password_page(&mut session, &device_key(&new_found().id)).await;
        assert_eq!(1, setup.network.pairs.load(Ordering::Relaxed));
        let again = password_again(&mut session, "wrong").await;
        assert_eq!(Some(NOT_ACCEPTED), again.error_message());
        assert_eq!(2, setup.network.pairs.load(Ordering::Relaxed));
        answer(&mut session, json!({ "airplay_password": "right" }), DEVICE).await;
        assert_eq!(
            vec![secret("wrong"), secret("right")],
            setup.network.sent_passwords()
        );
        assert_eq!(SetupResult::Completed, last(&mut session, json!({})).await);
        assert_eq!(password("right"), setup.stored()[0].airplay_password);
    })
    .await;
}

/// A password that the user enters is in no log line at info level and above: one that the
/// Apple TV does not accept, one that is too long, and one that is stored.
#[tokio::test]
async fn an_entered_password_is_not_logged() {
    const MARKER: &str = "Zq7-marker-pw";
    keep_logs();
    local(async {
        let setup = Setup::start("password-not-logged", &[], vec![new_found_with_flag()]).await;
        setup.network.wrong_pins.store(1, Ordering::Relaxed);
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, false).await;
        to_password_page(&mut session, &device_key(&new_found().id)).await;
        take_logs();
        let again = password_again(&mut session, MARKER).await;
        assert_eq!(Some(NOT_ACCEPTED), again.error_message());
        let long = format!("{MARKER}{}", "å".repeat(256));
        let values = json!({ "airplay_password": long });
        let again = answer(&mut session, values, PASSWORD_PAGE).await;
        assert_eq!(Some(TOO_LONG), again.error_message());
        answer(&mut session, json!({ "airplay_password": MARKER }), DEVICE).await;
        assert_eq!(SetupResult::Completed, last(&mut session, json!({})).await);
        assert_eq!(password(MARKER), setup.stored()[0].airplay_password);

        let lines = take_logs();
        // The wrong password and the password that is too long each log a line.
        for start in ["wrong AirPlay password 1 of ", "invalid setup input: "] {
            let logged = lines.iter().any(|(_, l)| l.starts_with(start));
            assert!(logged, "{start}: {lines:?}");
        }
        let with_marker: Vec<_> = lines.iter().filter(|(_, l)| l.contains(MARKER)).collect();
        assert!(with_marker.is_empty(), "{with_marker:?}");
    })
    .await;
}

/// A start of the new pairing that the Apple TV refuses for a short time after a wrong password
/// is tried again, as after a wrong PIN.
#[tokio::test]
async fn a_start_after_a_wrong_password_is_tried_again() {
    local(async {
        let setup = Setup::start("password-retry", &[], vec![new_found_with_flag()]).await;
        setup.network.wrong_pins.store(1, Ordering::Relaxed);
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, false).await;
        to_password_page(&mut session, &device_key(&new_found().id)).await;
        // The Apple TV refuses the first two new starts.
        setup.network.refusals.store(2, Ordering::Relaxed);
        let again = password_again(&mut session, "wrong").await;
        assert_eq!(Some(NOT_ACCEPTED), again.error_message());
        assert_eq!(4, setup.network.pairs.load(Ordering::Relaxed));
        answer(&mut session, json!({ "airplay_password": "right" }), DEVICE).await;
        session.abort().await.expect("abort");
    })
    .await;
}

/// Another error than a wrong password ends the setup, also after a wrong password.
#[tokio::test]
async fn another_error_after_a_wrong_password_ends_the_setup() {
    local(async {
        let setup = Setup::start("password-other-error", &[], vec![new_found_with_flag()]).await;
        setup.network.wrong_pins.store(1, Ordering::Relaxed);
        setup.network.fail_finish.store(true, Ordering::Relaxed);
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, false).await;
        to_password_page(&mut session, &device_key(&new_found().id)).await;
        password_again(&mut session, "wrong").await;
        let result = last(&mut session, json!({ "airplay_password": "next" })).await;
        assert_eq!(SetupResult::Failed("CONNECTION_REFUSED".into()), result);
        assert_eq!(2, setup.network.finishes());
        assert_eq!(Vec::<DeviceConfig>::new(), setup.stored());
    })
    .await;
}

/// The last of [`MAX_WRONG_PINS`] wrong passwords ends the setup with the text of a password
/// that the Apple TV did not accept. Nothing is stored.
#[tokio::test]
async fn the_third_wrong_password_ends_the_setup() {
    use ucr_integration::setup::SetupErrorKind as K;
    local(async {
        assert_eq!(3, MAX_WRONG_PINS);
        let setup = Setup::start("password-third", &[], vec![new_found_with_flag()]).await;
        setup
            .network
            .wrong_pins
            .store(usize::MAX, Ordering::Relaxed);
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, false).await;
        to_password_page(&mut session, &device_key(&new_found().id)).await;
        for _ in 1..MAX_WRONG_PINS {
            let again = password_again(&mut session, "wrong").await;
            assert_eq!(Some(NOT_ACCEPTED), again.error_message());
        }
        let result = last(&mut session, json!({ "airplay_password": "wrong" })).await;
        assert_eq!(SetupResult::Failed("AUTHORIZATION_ERROR".into()), result);
        assert_eq!(MAX_WRONG_PINS, setup.network.finishes());
        assert_eq!(MAX_WRONG_PINS, setup.network.sent_passwords().len());
        assert_eq!(MAX_WRONG_PINS, setup.network.pairs.load(Ordering::Relaxed));
        assert_eq!(Vec::<DeviceConfig>::new(), setup.stored());
    })
    .await;

    // The text of the error that ends the setup.
    let wrong = ratv::Error::Hap(ratv_hap::Error::Device(
        ratv_hap::DeviceError::Authentication,
    ));
    let error = setup_error(&wrong, Secret::Password);
    assert_eq!(K::AuthorizationError, error.kind());
    assert_eq!(Some(&Text::en(NOT_ACCEPTED)), error.message());
}

/// The password page has no value when it shows again, after a wrong password and after an
/// empty one.
#[tokio::test]
async fn a_password_page_that_shows_again_has_no_value() {
    local(async {
        let setup = Setup::start("password-no-value", &[], vec![new_found_with_flag()]).await;
        setup.network.wrong_pins.store(1, Ordering::Relaxed);
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, false).await;
        to_password_page(&mut session, &device_key(&new_found().id)).await;
        let label = "Enter the AirPlay password of Bedroom";
        let again = password_again(&mut session, "wrong").await;
        assert_password_field(&again, label);
        let values = json!({ "airplay_password": "" });
        let again = answer(&mut session, values, PASSWORD_PAGE).await;
        assert_password_field(&again, label);
        session.abort().await.expect("abort");
    })
    .await;
}

/// `Pair a device again` of an Apple TV that announces that it requires an AirPlay password
/// asks for the password, with and without a stored one. The stored password is never sent,
/// and the entered one is stored.
#[tokio::test]
async fn pair_again_with_the_flag_asks_for_the_password() {
    local(async {
        for (index, stored) in [None, password("old")].into_iter().enumerate() {
            let cfg = DeviceConfig {
                airplay_password: stored,
                ..device()
            };
            let name = format!("password-pair-again-{index}");
            let setup = Setup::start(&name, &[&cfg], Vec::new()).await;
            *setup.network.again.lock().expect("lock") = Some(found_again_with_flag());
            let mut remote = setup.remote().await;
            let mut session = start_expert(&mut remote, true).await;
            let asked = menu_action(&mut session, PAIR, PASSWORD_PAGE).await;
            assert_password_field(&asked, "Enter the AirPlay password of Living Room");
            assert_eq!(0, setup.network.finishes(), "{index}");
            let values = json!({ "airplay_password": "new" });
            assert_eq!(SetupResult::Completed, last(&mut session, values).await);
            assert_eq!(vec![secret("new")], setup.network.sent_passwords());
            assert_eq!(1, setup.network.finishes(), "{index}");
            let expected = DeviceConfig {
                known_ids: found_again().known_ids,
                address: found_again().address,
                credentials: new_credentials(),
                airplay_password: password("new"),
                ..cfg
            };
            assert_eq!(vec![expected], setup.stored(), "{index}");
        }
    })
    .await;
}

/// A first setup that pairs the Apple TV of a configured device with a stored password asks
/// for the password and stores the entered one.
#[tokio::test]
async fn a_new_pairing_of_a_configured_apple_tv_asks_for_the_password() {
    local(async {
        let cfg = device_with_password("old");
        let found = vec![found_again_with_flag()];
        let setup = Setup::start("password-first-again", &[&cfg], found).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, false).await;
        let asked = to_password_page(&mut session, &cfg.key).await;
        assert_password_field(&asked, "Enter the AirPlay password of Living Room");
        answer(&mut session, json!({ "airplay_password": "new" }), DEVICE).await;
        assert_eq!(SetupResult::Completed, last(&mut session, json!({})).await);
        assert_eq!(vec![secret("new")], setup.network.sent_passwords());
        assert_eq!(1, setup.network.finishes());
        let stored = setup.stored();
        assert_eq!(vec![cfg.key], setup.keys());
        assert_eq!(password("new"), stored[0].airplay_password);
    })
    .await;
}

/// A pairing of an Apple TV that does not announce it shows the PIN page, and the device keeps
/// its stored password.
#[tokio::test]
async fn a_pairing_without_the_flag_keeps_the_stored_password() {
    local(async {
        let cfg = device_with_password("old");
        let setup = Setup::start("password-kept", &[&cfg], Vec::new()).await;
        *setup.network.again.lock().expect("lock") = Some(found_again());
        let mut remote = setup.remote().await;
        let mut session = start_expert(&mut remote, true).await;
        menu_action(&mut session, PAIR, PIN).await;
        let result = last(&mut session, json!({ "pin": "1234" })).await;
        assert_eq!(SetupResult::Completed, result);
        assert_eq!(
            Vec::<AirplayPassword>::new(),
            setup.network.sent_passwords()
        );
        let stored = setup.stored();
        assert_eq!(new_credentials(), stored[0].credentials);
        assert_eq!(password("old"), stored[0].airplay_password);
    })
    .await;
}

/// `Pair a device again` keeps the Music User Token of the device.
#[tokio::test]
async fn a_pairing_keeps_the_user_token() {
    local(async {
        let cfg = DeviceConfig {
            apple_music_user_token: user_token("user-token"),
            ..device()
        };
        let setup = Setup::start("user-token-pair", &[&cfg], Vec::new()).await;
        *setup.network.again.lock().expect("lock") = Some(found_again());
        let mut remote = setup.remote().await;
        let mut session = start_expert(&mut remote, true).await;
        menu_action(&mut session, PAIR, PIN).await;
        let result = last(&mut session, json!({ "pin": "1234" })).await;
        assert_eq!(SetupResult::Completed, result);
        let stored = setup.stored();
        assert_eq!(new_credentials(), stored[0].credentials);
        assert_eq!(user_token("user-token"), stored[0].apple_music_user_token);
    })
    .await;
}

/// A change of the options keeps the Music User Token of the device.
#[tokio::test]
async fn options_keep_the_user_token() {
    local(async {
        let cfg = DeviceConfig {
            apple_music_user_token: user_token("user-token"),
            ..device()
        };
        let setup = Setup::start("user-token-options", &[&cfg], vec![found_again()]).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, true).await;
        page(&mut session, MENU).await;
        answer(
            &mut session,
            json!({ "uc.action": CONFIGURE_DEVICE }),
            OPTIONS,
        )
        .await;
        let values = json!({ "device": "UUID-1", "global_volume": "false" });
        assert_eq!(SetupResult::Completed, last(&mut session, values).await);
        let stored = setup.stored();
        assert!(!stored[0].global_volume);
        assert_eq!(user_token("user-token"), stored[0].apple_music_user_token);
    })
    .await;
}

/// The PIN page has the text for an Apple TV that shows no PIN.
#[tokio::test]
async fn the_pin_page_has_the_text_for_no_pin() {
    local(async {
        let setup = Setup::start("pin-text", &[], vec![new_found()]).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, false).await;
        page(&mut session, CHOICE).await;
        let key = device_key(&new_found().id);
        let pin = answer(&mut session, json!({ "uc.choice": key }), PIN).await;
        assert_eq!(["pin", "info"], pin.field_ids().as_slice());
        assert_eq!(
            "If the Apple TV shows no PIN, \"Require Password\" is on in its AirPlay settings. \
             Start the setup again, or turn the setting off for the pairing.",
            field_value(&pin, "info")["en"]
        );
        session.abort().await.expect("abort");
    })
    .await;
}

/// The options page has the password field when the found Apple TV of the device announces
/// that it requires a password, when the device is marked, and when it has a stored password.
/// The field never has a value.
#[tokio::test]
async fn configure_shows_the_field_for_each_reason() {
    local(async {
        let label = "AirPlay password";
        let found = vec![found_again_with_flag()];
        let announced = configure_page("password-field-flag", &device(), found, false).await;
        assert_eq!(
            ["device", "airplay_password", "global_volume"],
            announced.field_ids().as_slice()
        );
        assert_password_field(&announced, label);

        let marked = configure_page("password-field-mark", &device(), Vec::new(), true).await;
        assert!(marked.field("device").is_none(), "{marked:?}");
        assert_password_field(&marked, label);

        let cfg = device_with_password("old");
        let stored = configure_page("password-field-stored", &cfg, Vec::new(), false).await;
        assert_eq!(
            ["airplay_password", "global_volume"],
            stored.field_ids().as_slice()
        );
        assert_password_field(&stored, label);
    })
    .await;
}

/// Without a reason, the options page has no password field: the Apple TV does not announce
/// it or is not found, and the device has no mark and no stored password. Another Apple TV that
/// announces it is no reason.
#[tokio::test]
async fn configure_without_a_reason_has_no_field() {
    local(async {
        let found = vec![found_again()];
        let options = configure_page("password-no-field", &device(), found, false).await;
        assert_eq!(["device", "global_volume"], options.field_ids().as_slice());

        let options = configure_page("password-no-field-2", &device(), Vec::new(), false).await;
        assert_eq!(["global_volume"], options.field_ids().as_slice());

        let found = vec![new_found_with_flag()];
        let options = configure_page("password-no-field-3", &device(), found, false).await;
        assert_eq!(["device", "global_volume"], options.field_ids().as_slice());
    })
    .await;
}

/// The options page of a marked device says above the password field that the Apple TV asks
/// for an AirPlay password. A device without the mark has no such text.
#[tokio::test]
async fn configure_shows_the_text_for_a_marked_device() {
    local(async {
        let marked = configure_page("password-text", &device(), Vec::new(), true).await;
        assert_eq!(
            ["info", "airplay_password", "global_volume"],
            marked.field_ids().as_slice()
        );
        assert_eq!(
            "The Apple TV asks for an AirPlay password.",
            field_value(&marked, "info")["en"]
        );

        let cfg = device_with_password("old");
        let plain = configure_page("password-no-text", &cfg, Vec::new(), false).await;
        assert!(plain.field("info").is_none(), "{plain:?}");
    })
    .await;
}

/// An empty or missing password field on the options page keeps the stored password, and the
/// other options are stored.
#[tokio::test]
async fn an_empty_configure_field_keeps_the_password() {
    local(async {
        let cfg = device_with_password("old");
        let setup = Setup::start("password-kept-configure", &[&cfg], Vec::new()).await;
        let mut remote = setup.remote().await;
        for (values, volume) in [
            (
                json!({ "airplay_password": "", "global_volume": "false" }),
                false,
            ),
            (json!({ "global_volume": "true" }), true),
        ] {
            let mut session = start(&mut remote, true).await;
            menu_action(&mut session, CONFIGURE_DEVICE, OPTIONS).await;
            assert_eq!(SetupResult::Completed, last(&mut session, values).await);
            let expected = DeviceConfig {
                global_volume: volume,
                ..cfg.clone()
            };
            assert_eq!(vec![expected], setup.stored());
        }
    })
    .await;
}

/// An empty password field is accepted when the Apple TV announces that it requires a password
/// and none is stored: the other options are stored, and the device stays without a password.
#[tokio::test]
async fn an_empty_configure_field_is_accepted_when_announced_and_not_stored() {
    local(async {
        let cfg = device();
        let found = vec![found_again_with_flag()];
        let setup = Setup::start("password-not-required", &[&cfg], found).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, true).await;
        let options = menu_action(&mut session, CONFIGURE_DEVICE, OPTIONS).await;
        assert!(options.field("airplay_password").is_some(), "{options:?}");
        let values = json!({
            "device": "UUID-1",
            "airplay_password": "",
            "global_volume": "false",
        });
        assert_eq!(SetupResult::Completed, last(&mut session, values).await);
        let stored = setup.stored();
        assert!(!stored[0].global_volume);
        assert_eq!(None, stored[0].airplay_password);
    })
    .await;
}

/// A marked device without a stored password that is not found accepts an empty password field:
/// the other options are stored, the mark stays, and nothing is sent to the actor for the
/// password.
#[tokio::test]
async fn a_marked_device_that_is_not_found_accepts_an_empty_field() {
    local(async {
        let cfg = device();
        let setup = Setup::start("password-marked-empty", &[&cfg], Vec::new()).await;
        mark_password(&setup, &cfg.key).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, true).await;
        let options = menu_action(&mut session, CONFIGURE_DEVICE, OPTIONS).await;
        assert!(options.field("airplay_password").is_some(), "{options:?}");
        let values = json!({ "airplay_password": "", "global_volume": "false" });
        assert_eq!(SetupResult::Completed, last(&mut session, values).await);
        let stored = setup.stored();
        assert!(!stored[0].global_volume);
        assert_eq!(None, stored[0].airplay_password);
        let messages = actor_messages(&setup).await;
        assert!(
            !messages.iter().any(|m| m == "PasswordStored"),
            "{messages:?}"
        );
        assert!(setup.running.passwords.contains(&cfg.key));
    })
    .await;
}

/// A password of the options page is stored as the user entered it.
#[tokio::test]
async fn a_configure_password_is_stored_as_entered() {
    local(async {
        let cfg = device();
        let found = vec![found_again_with_flag()];
        let setup = Setup::start("password-configure-entered", &[&cfg], found).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, true).await;
        menu_action(&mut session, CONFIGURE_DEVICE, OPTIONS).await;
        let entered = format!(" {ENTERED}");
        let values = json!({ "device": "UUID-1", "airplay_password": entered });
        assert_eq!(SetupResult::Completed, last(&mut session, values).await);
        assert_eq!(password(&entered), setup.stored()[0].airplay_password);
    })
    .await;
}

/// A password of the options page is stored without a pairing and without a connect: the
/// network gets only the scan.
#[tokio::test]
async fn configure_starts_no_pairing() {
    local(async {
        let cfg = device();
        let found = vec![found_again_with_flag()];
        let setup = Setup::start("password-configure-no-pairing", &[&cfg], found).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, true).await;
        menu_action(&mut session, CONFIGURE_DEVICE, OPTIONS).await;
        let values = json!({ "device": "UUID-1", "airplay_password": "new" });
        assert_eq!(SetupResult::Completed, last(&mut session, values).await);
        assert_eq!(password("new"), setup.stored()[0].airplay_password);
        let network = &setup.network;
        assert_eq!(1, network.scans.load(Ordering::Relaxed));
        assert_eq!(0, network.finds.load(Ordering::Relaxed));
        assert_eq!(0, network.pairs.load(Ordering::Relaxed));
        assert_eq!(0, network.finishes());
    })
    .await;
}

/// The stored password, entered again on the options page, changes nothing in the store. The
/// setup tells the device manager, and the actor of the device gets `PasswordStored`.
#[tokio::test]
async fn the_stored_password_entered_again_sends_the_request() {
    local(async {
        let cfg = device_with_password(ENTERED);
        let setup = Setup::start("password-again-request", &[&cfg], Vec::new()).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, true).await;
        menu_action(&mut session, CONFIGURE_DEVICE, OPTIONS).await;
        let values = json!({ "airplay_password": ENTERED });
        assert_eq!(SetupResult::Completed, last(&mut session, values).await);
        assert_eq!(vec![cfg], setup.stored());
        assert_eq!(vec!["PasswordStored"], actor_messages(&setup).await);
    })
    .await;
}

/// A device that fails the store check ends the setup before the password request: the actor of
/// the device gets no `PasswordStored`.
#[tokio::test]
async fn a_device_that_cannot_be_stored_sends_no_password_request() {
    local(async {
        let cfg = device_with_password(ENTERED);
        // The check refuses an identifier with a line break.
        let other = found("OTHER-1", None, &["OTHER-1", "bad\nid"]);
        let setup = Setup::start("password-not-stored", &[&cfg], vec![other]).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, true).await;
        menu_action(&mut session, CONFIGURE_DEVICE, OPTIONS).await;
        let values = json!({ "device": "OTHER-1", "airplay_password": ENTERED });
        let result = last(&mut session, values).await;
        assert_eq!(SetupResult::Failed("OTHER".into()), result);
        assert_eq!(vec![cfg], setup.stored());
        assert_eq!(Vec::<String>::new(), actor_messages(&setup).await);
    })
    .await;
}

/// Another password than the stored one reaches the actor only as a changed configuration, and
/// an empty or missing field sends nothing: the setup sends no password request for them.
#[tokio::test]
async fn another_or_an_empty_configure_password_sends_no_password_request() {
    local(async {
        let cfg = device_with_password("old");
        let setup = Setup::start("password-no-request", &[&cfg], Vec::new()).await;
        let mut remote = setup.remote().await;
        let changed = vec!["UpdateConfig(Living Room)"];
        for (values, stored, expected) in [
            (json!({ "airplay_password": "other" }), "other", &changed),
            (json!({ "airplay_password": "" }), "other", &Vec::new()),
            (json!({}), "other", &Vec::new()),
            // The stored password with spaces around it is another password.
            (
                json!({ "airplay_password": " other " }),
                " other ",
                &changed,
            ),
        ] {
            let mut session = start(&mut remote, true).await;
            menu_action(&mut session, CONFIGURE_DEVICE, OPTIONS).await;
            let result = last(&mut session, values.clone()).await;
            assert_eq!(SetupResult::Completed, result, "{values}");
            assert_eq!(password(stored), setup.stored()[0].airplay_password);
            // The manager has the stored device: it handled the store change.
            until_async(
                "the stored device",
                async || setup.running.device(&cfg.key).await,
                |d| {
                    d.as_ref()
                        .is_some_and(|d| d.airplay_password == password(stored))
                },
            )
            .await;
            assert_eq!(*expected, actor_messages(&setup).await, "{values}");
        }
    })
    .await;
}

/// The labels of the devices with `keys` in the device list of the menu action `action`, whose
/// page has the title, and the selected device.
async fn device_list(
    remote: &mut TestRemote,
    action: &str,
    title: &str,
    keys: [&str; 2],
) -> ([Value; 2], Value) {
    let mut session = start_expert(remote, true).await;
    let devices = menu_action(&mut session, action, title).await;
    session.abort().await.expect("abort");
    let labels = keys.map(|key| item_label(&devices, "uc.device", key).clone());
    (labels, field_value(&devices, "uc.device").clone())
}

/// The list of configured devices marks a device that needs an AirPlay password, and an own
/// action has it selected. A device that also rejected the pairing key shows the mark of the
/// pairing.
#[tokio::test]
async fn the_password_mark_shows_and_the_pairing_mark_wins() {
    local(async {
        let (cfg, den) = (device(), other());
        let setup = Setup::start("password-mark", &[&cfg, &den], Vec::new()).await;
        mark_password(&setup, &den.key).await;
        let mut remote = setup.remote().await;
        let keys = [cfg.key.as_str(), den.key.as_str()];

        let needed = format!("! Den ({}): AirPlay password needed", den.key);
        let plain = format!("Living Room ({})", cfg.key);
        for (action, title) in [
            (CONFIGURE_DEVICE, "Configure a device"),
            (PAIR, "Pair a device again"),
        ] {
            let ([living_room, marked], selected) =
                device_list(&mut remote, action, title, keys).await;
            assert_eq!(plain, living_room, "{action}");
            assert_eq!(needed, marked, "{action}");
            assert_eq!(den.key, selected, "{action}");
        }

        // The device also rejected the pairing key.
        {
            let actors = setup.actors.borrow();
            let actor = actors.iter().find(|a| *a.key == *den.key);
            let actor = actor.expect("the actor");
            actor.status(DeviceStatus::AuthError, true);
        }
        until("the pairing mark", || setup.running.lost.contains(&den.key)).await;
        assert!(setup.running.passwords.contains(&den.key));
        let ([_, marked], selected) =
            device_list(&mut remote, CONFIGURE_DEVICE, "Configure a device", keys).await;
        assert_eq!(format!("! Den ({}): Pair again", den.key), marked);
        assert_eq!(den.key, selected);
    })
    .await;
}

/// The merge of a setup with the stored device keeps the password of the setup: only the setup
/// changes it.
#[test]
fn merged_keeps_the_password_of_the_editor() {
    let before = device_with_password("old");
    // The running driver found another address while the page was shown.
    let stored = DeviceConfig {
        address: Some(IpAddr::from([192, 0, 2, 77])),
        ..before.clone()
    };
    for entered in [password("new"), password("old"), None] {
        let edited = DeviceConfig {
            airplay_password: entered.clone(),
            ..before.clone()
        };
        let result = merged(Some(&before), &stored, edited.clone());
        assert_eq!(entered, result.airplay_password);
        assert_eq!(stored.address, result.address);
        // The device was stored only after the setup took its copy.
        assert_eq!(entered, merged(None, &stored, edited).airplay_password);
    }
    // A new pairing with the password page.
    let paired = DeviceConfig {
        credentials: new_credentials(),
        airplay_password: password("new"),
        ..before.clone()
    };
    let result = merged(Some(&before), &stored, paired);
    assert_eq!(password("new"), result.airplay_password);
}

/// The backup has the AirPlay password of a device, and a restore of that text stores it
/// again. A password in a backup that is not a text, is empty or is too long is dropped by the
/// rule for a stored device: the device is restored without a password.
#[tokio::test]
async fn the_backup_has_the_password_and_a_restore_stores_it() {
    local(async {
        let cfg = device_with_password(ENTERED);
        let without = device();
        let setup = Setup::start("password-backup", &[&cfg], Vec::new()).await;
        let mut remote = setup.remote().await;
        let mut session = start_expert(&mut remote, true).await;
        let backup = menu_action(&mut session, "backup", "Backup").await;
        let text = field_value(&backup, "uc.config")
            .as_str()
            .expect("text")
            .to_owned();
        let list: Value = serde_json::from_str(&text).expect("json");
        assert_eq!(ENTERED, list[0]["airplay_password"]);
        let result = last(&mut session, json!({ "uc.config": "x" })).await;
        assert_eq!(SetupResult::Completed, result);

        // The device loses the password, and the restore stores it again.
        setup
            .running
            .devices
            .update(&cfg.key, |c| c.airplay_password = None)
            .await
            .expect("stored");
        assert_eq!(vec![without.clone()], setup.stored());
        restore(&mut remote, &text).await;
        assert_eq!(vec![cfg.clone()], setup.stored());

        for bad in [json!(12), json!(""), json!("å".repeat(256))] {
            let mut list = list.clone();
            list[0]["airplay_password"] = bad.clone();
            restore(&mut remote, &list.to_string()).await;
            assert_eq!(vec![without.clone()], setup.stored(), "{bad}");
            restore(&mut remote, &text).await;
            assert_eq!(vec![cfg.clone()], setup.stored(), "{bad}");
        }
    })
    .await;
}

/// The text of a setup that ends because the Apple TV allows only people of its home.
const HOME_ONLY_TEXT: &str = "The Apple TV allows only people of its home. Change \"Allow \
                              Access\" in its AirPlay settings and try again.";

/// The error of a pairing start with an Apple TV that allows only people of its home.
fn home_only_error() -> ratv::Error {
    ratv::Error::Airplay(ratv_airplay::Error::AccessDenied)
}

/// `found` that announces that it allows only people of its home.
fn home_only(found: Found) -> Found {
    Found {
        home_only: true,
        ..found
    }
}

/// The warnings that the test thread logged since the last call, see [`keep_logs`].
fn warnings() -> Vec<String> {
    take_logs()
        .into_iter()
        .filter(|(level, _)| *level == log::Level::Warn)
        .map(|(_, line)| line)
        .collect()
}

/// Marks the device with `key` as one whose Apple TV allows only people of its home, as its
/// actor does.
#[allow(clippy::future_not_send, reason = "the fake actors are in an `Rc`")]
async fn mark_access(setup: &Setup, key: &str) {
    {
        let actors = setup.actors.borrow();
        let actor = actors.iter().find(|a| *a.key == *key);
        let actor = actor.expect("the actor");
        actor.sink.send_event(DeviceEvent::AccessDenied(true));
    }
    until("the access mark", || setup.running.access.contains(key)).await;
}

/// A new Apple TV that announces that it allows only people of its home is not paired: the
/// setup ends with an authorization error and the warning, without a start of a pairing and
/// without a page, and nothing is stored.
#[tokio::test]
async fn an_apple_tv_that_allows_only_its_home_is_not_paired() {
    keep_logs();
    local(async {
        let found = vec![home_only(new_found())];
        let setup = Setup::start("home-only-new", &[], found).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, false).await;
        page(&mut session, CHOICE).await;
        let key = device_key(&new_found().id);
        warnings();
        // A page in place of the result fails here.
        let result = last(&mut session, json!({ "uc.choice": key })).await;
        assert_eq!(SetupResult::Failed("AUTHORIZATION_ERROR".into()), result);
        assert_eq!(0, setup.network.pairs.load(Ordering::Relaxed));
        assert_eq!(Vec::<DeviceConfig>::new(), setup.stored());
        assert_eq!(
            vec!["pairing not started: \"Bedroom\" allows only people of its home"],
            warnings()
        );
    })
    .await;
    assert_eq!(HOME_ONLY_TEXT, error_texts::HOME_ONLY);
}

/// `Pair a device again` of an Apple TV that announces that it allows only people of its home
/// ends the same way, and the stored device is unchanged.
#[tokio::test]
async fn pair_again_stops_for_home_only_access() {
    keep_logs();
    local(async {
        let cfg = device();
        let setup = Setup::start("home-only-pair-again", &[&cfg], Vec::new()).await;
        *setup.network.again.lock().expect("lock") = Some(home_only(found_again()));
        let mut remote = setup.remote().await;
        let mut session = start_expert(&mut remote, true).await;
        page(&mut session, MENU).await;
        warnings();
        // One device: no device page. A page in place of the result fails here.
        let result = last(&mut session, json!({ "uc.action": PAIR })).await;
        assert_eq!(SetupResult::Failed("AUTHORIZATION_ERROR".into()), result);
        assert_eq!(1, setup.network.finds.load(Ordering::Relaxed));
        assert_eq!(0, setup.network.pairs.load(Ordering::Relaxed));
        assert_eq!(vec![cfg], setup.stored());
        assert_eq!(
            vec!["pairing not started: \"Living Room\" allows only people of its home"],
            warnings()
        );
    })
    .await;
}

/// A pairing start that the Apple TV refuses because it allows only people of its home, for an
/// Apple TV that did not announce the setting, ends the setup with an authorization error and
/// the text of the setting. Nothing is stored.
#[tokio::test]
async fn a_refused_pairing_start_names_the_setting() {
    use ucr_integration::setup::SetupErrorKind as K;
    keep_logs();
    local(async {
        let setup = Setup::start("home-only-refused", &[], vec![new_found()]).await;
        setup.set_pairing(Pairing::HomeOnly);
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, false).await;
        page(&mut session, CHOICE).await;
        let key = device_key(&new_found().id);
        warnings();
        let result = last(&mut session, json!({ "uc.choice": key })).await;
        assert_eq!(SetupResult::Failed("AUTHORIZATION_ERROR".into()), result);
        assert_eq!(1, setup.network.pairs.load(Ordering::Relaxed));
        assert_eq!(Vec::<DeviceConfig>::new(), setup.stored());
        let failed = format!("pairing failed: {}", home_only_error());
        assert_eq!(vec![failed], warnings());
    })
    .await;

    // The text of the error that ends the setup: the error as it is, and as the cause of a
    // pairing step. The secret of the pairing does not change it.
    let step = ratv::Error::PairingStep {
        step: "pair-setup M1",
        skipped: Vec::new(),
        source: Box::new(home_only_error()),
    };
    for e in [home_only_error(), step] {
        for secret in [Secret::Pin, Secret::Password] {
            let error = setup_error(&e, secret);
            assert_eq!(K::AuthorizationError, error.kind(), "{e}");
            assert_eq!(Some(&Text::en(HOME_ONLY_TEXT)), error.message(), "{e}");
        }
    }
}

/// After a wrong PIN, a start of the next pairing that the Apple TV refuses because it allows
/// only people of its home ends the setup at once: the start is not tried again.
#[tokio::test]
async fn a_refused_start_after_a_wrong_pin_is_not_tried_again() {
    local(async {
        let setup = Setup::start("home-only-after-wrong-pin", &[], vec![new_found()]).await;
        setup.network.wrong_pins.store(1, Ordering::Relaxed);
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, false).await;
        to_pin_page(&mut session, &device_key(&new_found().id)).await;
        let before = setup.network.pairs.load(Ordering::Relaxed);
        setup.set_pairing(Pairing::HomeOnly);
        let result = last(&mut session, json!({ "pin": "1111" })).await;
        assert_eq!(SetupResult::Failed("AUTHORIZATION_ERROR".into()), result);
        assert_eq!(1, setup.network.pairs.load(Ordering::Relaxed) - before);
        assert_eq!(Vec::<DeviceConfig>::new(), setup.stored());
    })
    .await;
}

/// An Apple TV whose access setting the search does not tell counts as one that allows the
/// driver: the pairing starts, and the PIN page shows.
#[tokio::test]
async fn an_unknown_search_value_starts_the_pairing() {
    // The values of a found Apple TV before the search values are read.
    let id = "02:00:00:00:00:02";
    let found = Found::from_parts(
        Some(id),
        "Bedroom",
        "",
        std::iter::once(id),
        &[],
        None,
        Endpoints::default,
    )
    .expect("a usable id");
    assert!(!found.home_only);
    local(async {
        let setup = Setup::start("home-only-unknown", &[], vec![found]).await;
        let mut remote = setup.remote().await;
        let mut session = start(&mut remote, false).await;
        to_pin_page(&mut session, &device_key(id)).await;
        assert_eq!(1, setup.network.pairs.load(Ordering::Relaxed));
        session.abort().await.expect("abort");
    })
    .await;
}

/// The mark for home-only access shows only for a device without the other two marks: the
/// mark of the rejected credentials comes first, then the mark of a needed AirPlay password.
/// The list of configured devices shows the mark, and an own action has the device selected.
#[tokio::test]
async fn the_access_mark_shows_after_the_other_marks() {
    let dir = test_dir("setup-access-mark-hook");
    let (lost, passwords, access) = (
        LostPairings::default(),
        PasswordMarks::default(),
        AccessMarks::default(),
    );
    let setup = AppleTvSetup {
        network: Arc::<FakeNetwork>::default(),
        store: open_devices(&dir).await.expect("open"),
        lost: lost.clone(),
        passwords: passwords.clone(),
        access: access.clone(),
        host: crate::driver::host::host().0,
        music: MusicSetup::new(None, dir.clone(), tokio::sync::watch::channel(None).0),
    };
    let cfg = device();
    let key: Arc<str> = cfg.key.as_str().into();
    let (mut pairing, mut password, mut home) = (
        lost.mark(key.clone()),
        passwords.mark(key.clone()),
        access.mark(key),
    );
    // Each set of marks, with the mark that shows.
    for (is_lost, needs_password, denied, shown) in [
        (false, false, false, None),
        (false, false, true, Some(CHANGE_ACCESS)),
        (false, true, false, Some(PASSWORD_NEEDED)),
        (false, true, true, Some(PASSWORD_NEEDED)),
        (true, false, false, Some(PAIR_AGAIN)),
        (true, false, true, Some(PAIR_AGAIN)),
        (true, true, false, Some(PAIR_AGAIN)),
        (true, true, true, Some(PAIR_AGAIN)),
    ] {
        pairing.set(is_lost);
        password.set(needs_password);
        home.set(denied);
        assert_eq!(
            shown.map(Text::from),
            setup.attention(&cfg),
            "{is_lost} {needs_password} {denied}"
        );
    }
    assert_eq!("Change Allow Access on the Apple TV", CHANGE_ACCESS);
    let _ = std::fs::remove_dir_all(&dir);

    local(async {
        let (cfg, den) = (device(), other());
        let setup = Setup::start("access-mark", &[&cfg, &den], Vec::new()).await;
        mark_access(&setup, &den.key).await;
        let mut remote = setup.remote().await;
        let keys = [cfg.key.as_str(), den.key.as_str()];
        let change = format!("! Den ({}): Change Allow Access on the Apple TV", den.key);
        let plain = format!("Living Room ({})", cfg.key);
        let ([living_room, marked], selected) =
            device_list(&mut remote, CONFIGURE_DEVICE, "Configure a device", keys).await;
        assert_eq!(plain, living_room);
        assert_eq!(change, marked);
        assert_eq!(den.key, selected);

        // The device also needs an AirPlay password.
        mark_password(&setup, &den.key).await;
        assert!(setup.running.access.contains(&den.key));
        let ([_, marked], selected) =
            device_list(&mut remote, CONFIGURE_DEVICE, "Configure a device", keys).await;
        let needed = format!("! Den ({}): AirPlay password needed", den.key);
        assert_eq!(needed, marked);
        assert_eq!(den.key, selected);
    })
    .await;
}

/// The options page of the one configured device [`device`], in a new driver for the test
/// `name` whose scan finds the Apple TV of the device. With `access`, the device has the mark
/// for home-only access, and with `password` the mark of a needed AirPlay password.
#[allow(clippy::future_not_send, reason = "the fake actors are in an `Rc`")]
async fn marked_configure_page(name: &str, access: bool, password: bool) -> SetupPage {
    let cfg = device();
    let setup = Setup::start(name, &[&cfg], vec![found_again()]).await;
    if access {
        mark_access(&setup, &cfg.key).await;
    }
    if password {
        mark_password(&setup, &cfg.key).await;
    }
    let mut remote = setup.remote().await;
    let mut session = start(&mut remote, true).await;
    let options = menu_action(&mut session, CONFIGURE_DEVICE, OPTIONS).await;
    session.abort().await.expect("abort");
    options
}

/// The options page of a device with the mark for home-only access names the setting in its
/// first field. A device without the mark has no such text, and a device that also needs an
/// AirPlay password has only the text of the password.
#[tokio::test]
async fn the_configure_page_names_allow_access_for_a_marked_device() {
    local(async {
        let marked = marked_configure_page("access-text", true, false).await;
        assert_eq!(
            ["info", "device", "global_volume"],
            marked.field_ids().as_slice()
        );
        assert_eq!(
            "The Apple TV allows only people of its home. Change \"Allow Access\" in its \
             AirPlay settings to get media info, volume and outputs.",
            field_value(&marked, "info")["en"]
        );

        let plain = marked_configure_page("access-no-text", false, false).await;
        assert_eq!(["device", "global_volume"], plain.field_ids().as_slice());

        let both = marked_configure_page("access-and-password-text", true, true).await;
        assert_eq!(
            ["device", "info", "airplay_password", "global_volume"],
            both.field_ids().as_slice()
        );
        assert_eq!(
            "The Apple TV asks for an AirPlay password.",
            field_value(&both, "info")["en"]
        );
    })
    .await;
}
