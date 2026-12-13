// Copyright (c) 2022 Unfolded Circle ApS, Markus Zehnder <markus.z@unfoldedcircle.com>
// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Driver settings from environment variables and the compiled-in driver metadata.
//!
//! `ucr-integration` reads the variables of the Integration API itself: the interface and port to
//! listen on, message tracing, mDNS and the setup timeout.

use crate::{APP_VERSION, built_info};
use std::env;
use std::io;
use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use ucr_integration::DriverMetadata;

/// Environment variable for the configuration directory. The Remote sets it.
const ENV_CONFIG_HOME: &str = "UC_CONFIG_HOME";
/// Environment variable for the network interface to listen on. `ucr-integration` reads it too.
const ENV_INTERFACE: &str = "UC_INTEGRATION_INTERFACE";
/// Environment variable for the port of the artwork listener. Without it, the system picks a free
/// port.
pub const ENV_ARTWORK_PORT: &str = "UC_ARTWORK_PORT";
/// Environment variable for the client name shown on the Apple TV.
pub const ENV_CLIENT_NAME: &str = "UC_CLIENT_NAME";
/// Environment variable that turns off the mDNS advertisement. `ucr-integration` reads it.
const ENV_DISABLE_MDNS: &str = "UC_DISABLE_MDNS_PUBLISH";

/// Compiled-in driver metadata in JSON format.
const DRIVER_METADATA: &str = include_str!("../resources/driver.json");

/// Driver settings.
#[derive(Debug, Clone)]
pub struct Settings {
    /// Interface address to listen on, from `UC_INTEGRATION_INTERFACE`. Empty when not set.
    pub interface: String,
    /// Directory for the configuration files.
    pub config_home: PathBuf,
    /// Name shown on the Apple TV for pairing and connections.
    pub client_name: String,
    /// Control characters were removed from `UC_CLIENT_NAME`. White space at the ends does not
    /// count.
    pub client_name_changed: bool,
    /// `UC_DISABLE_MDNS_PUBLISH` turns off the mDNS advertisement.
    pub mdns_disabled: bool,
}

impl Settings {
    /// Read the settings from the environment.
    pub fn from_env() -> Self {
        let env_name = env::var(ENV_CLIENT_NAME).ok();
        let (client_name, client_name_changed) = env_client_name(env_name.as_deref());
        let client_name = client_name
            .or_else(|| {
                hostname::get()
                    .ok()
                    .and_then(|n| clean_name(&n.to_string_lossy()))
            })
            .unwrap_or_else(|| "Remote".into());

        Self {
            interface: env::var(ENV_INTERFACE).unwrap_or_default(),
            config_home: env::var_os(ENV_CONFIG_HOME)
                .map_or_else(|| PathBuf::from("."), PathBuf::from),
            client_name,
            client_name_changed,
            mdns_disabled: mdns_disabled(env::var(ENV_DISABLE_MDNS).ok().as_deref()),
        }
    }

    /// [`Self::interface`] as an IP address, see [`parse_interface`].
    pub fn interface_ip(&self) -> io::Result<IpAddr> {
        parse_interface(&self.interface)
    }
}

/// `interface` as an IP address, with the rule of `ucr-integration`: empty gives all IPv4
/// addresses, a value that is not an IP address is an error.
fn parse_interface(interface: &str) -> io::Result<IpAddr> {
    if interface.is_empty() {
        return Ok(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    }
    interface.parse().map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Invalid {ENV_INTERFACE} value {interface:?}: {e}"),
        )
    })
}

/// `true` or `1` turns off the mDNS advertisement, with the rule of `ucr-integration`.
fn mdns_disabled(value: Option<&str>) -> bool {
    matches!(value, Some("true" | "1"))
}

/// The port of the artwork listener from `UC_ARTWORK_PORT`. Not set or empty gives `0`: the
/// system picks a free port. A value that is not a port number is an error.
pub fn artwork_port() -> io::Result<u16> {
    artwork_port_from(env::var(ENV_ARTWORK_PORT).ok().as_deref())
}

/// [`artwork_port`] of an environment value.
fn artwork_port_from(value: Option<&str>) -> io::Result<u16> {
    let Some(value) = value.filter(|v| !v.is_empty()) else {
        return Ok(0);
    };
    value.parse().map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("Invalid {ENV_ARTWORK_PORT} value {value:?}: {e}"),
        )
    })
}

/// `name` without control characters and without spaces at the ends. `None` if nothing is left.
/// ratv does not pair with a name that has a control character.
fn clean_name(name: &str) -> Option<String> {
    let name: String = name.chars().filter(|c| !c.is_control()).collect();
    let trimmed = name.trim();
    if trimmed.is_empty() {
        None
    } else if trimmed.len() == name.len() {
        Some(name)
    } else {
        Some(trimmed.into())
    }
}

/// The clean name from the value of `UC_CLIENT_NAME`, and `true` if cleaning removed control
/// characters that are not white space at the ends. An empty value gives `None` and `false`.
fn env_client_name(value: Option<&str>) -> (Option<String>, bool) {
    let name = value.and_then(clean_name);
    let given = value.map(str::trim).filter(|v| !v.is_empty());
    let changed = name.as_deref() != given;
    (name, changed)
}

/// The driver metadata from the compiled-in `driver.json`, with the version of this build and the
/// release date of a release build.
pub fn driver_metadata() -> Result<DriverMetadata, ucr_integration::Error> {
    let metadata = DriverMetadata::from_json(DRIVER_METADATA)?.with_version(APP_VERSION);
    // Set by the release build.
    let Some(date) = built_info::RELEASE_DATE else {
        return Ok(metadata);
    };
    release_date(date).map(|date| metadata.with_release_date(date))
}

/// `date` if it is a date of the form `YYYY-MM-DD`.
fn release_date(date: &str) -> Result<&str, ucr_integration::Error> {
    match date.parse::<jiff::civil::Date>() {
        Ok(_) if date.len() == "YYYY-MM-DD".len() => Ok(date),
        _ => Err(ucr_integration::Error::InvalidMetadata(format!(
            "Invalid UC_RELEASE_DATE {date:?}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_name_drops_control_characters() {
        for (name, clean) in [
            ("Living Room", Some("Living Room")),
            ("  Remote \t", Some("Remote")),
            ("a\r\nb", Some("ab")),
            ("a\0b\u{7f}c\u{85}", Some("abc")),
            ("\u{1f4fa} TV", Some("\u{1f4fa} TV")),
            ("", None),
            (" \t\n", None),
        ] {
            assert_eq!(clean, clean_name(name).as_deref(), "{name:?}");
        }
    }

    #[test]
    fn env_client_name_flags_removed_control_characters() {
        for (value, name, changed) in [
            (None, None, false),
            (Some(""), None, false),
            (Some("  "), None, false),
            (Some("\n"), None, false),
            (Some("\u{1}"), None, true),
            (Some("a\tb"), Some("ab"), true),
            (Some(" a "), Some("a"), false),
            (Some("a\n"), Some("a"), false),
            (Some("a \u{1}"), Some("a"), true),
            (Some("Living Room"), Some("Living Room"), false),
        ] {
            let (got, got_changed) = env_client_name(value);
            assert_eq!(name, got.as_deref(), "{value:?}");
            assert_eq!(changed, got_changed, "{value:?}");
        }
    }

    #[test]
    fn artwork_port_from_the_environment() {
        for (value, port) in [
            (None, 0),
            (Some(""), 0),
            (Some("0"), 0),
            (Some("9091"), 9091),
            (Some("65535"), 65535),
        ] {
            assert_eq!(port, artwork_port_from(value).expect("valid"), "{value:?}");
        }
        for value in ["65536", "-1", "http", " 9091", "9091\n", "90 91"] {
            let e = artwork_port_from(Some(value)).expect_err(value);
            assert_eq!(io::ErrorKind::InvalidInput, e.kind());
            assert!(e.to_string().contains(ENV_ARTWORK_PORT), "{e}");
        }
    }

    #[test]
    fn parse_interface_reads_addresses() {
        let ip = |value| parse_interface(value).ok();
        assert_eq!(Some(IpAddr::from([0, 0, 0, 0])), ip(""));
        assert_eq!(Some(IpAddr::from([0, 0, 0, 0])), ip("0.0.0.0"));
        assert_eq!(Some(IpAddr::from([192, 0, 2, 9])), ip("192.0.2.9"));
        assert_eq!("::1".parse().ok(), ip("::1"));
        assert_eq!(None, ip("[::]"));
        let e = parse_interface("eth0").expect_err("not an address");
        assert_eq!(io::ErrorKind::InvalidInput, e.kind());
        assert!(e.to_string().contains("UC_INTEGRATION_INTERFACE"), "{e}");
    }

    /// The library takes `driver.json`. `TestDriver` binds with this metadata, so each protocol
    /// test checks that the library accepts it.
    #[test]
    fn driver_metadata_is_valid() {
        let driver = driver_metadata().expect("valid driver.json");
        assert_eq!("appletv_rs", driver.driver_id());
        assert_eq!(APP_VERSION, driver.version());
        // The library keeps it without a check. The Remote shows it as the first setup page.
        let json: serde_json::Value = serde_json::from_str(DRIVER_METADATA).expect("json");
        assert!(json["setup_data_schema"].is_object());
        // A release build sets the date of `UC_RELEASE_DATE`.
        if let Some(date) = built_info::RELEASE_DATE {
            let driver = serde_json::to_value(&driver).expect("json");
            assert_eq!(date, driver["release_date"]);
        }
    }

    #[test]
    fn mdns_is_disabled_by_true_or_1() {
        assert!(mdns_disabled(Some("true")));
        assert!(mdns_disabled(Some("1")));
        for value in [
            None,
            Some(""),
            Some("false"),
            Some("0"),
            Some("TRUE"),
            Some(" 1"),
        ] {
            assert!(!mdns_disabled(value), "{value:?}");
        }
    }

    #[test]
    fn release_date_must_be_a_date() {
        assert_eq!("2026-12-13", release_date("2026-12-13").expect("valid"));
        for date in [
            "",
            "2026-13-01",
            "2026-12-1",
            "20261213",
            "2026-12-13 ",
            "13.12.2026",
        ] {
            assert!(release_date(date).is_err(), "{date:?}");
        }
    }
}
