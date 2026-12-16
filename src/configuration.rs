// Copyright (c) 2022 Unfolded Circle ApS, Markus Zehnder <markus.z@unfoldedcircle.com>
// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Driver settings from environment variables and the compiled-in driver metadata.
//!
//! `ucr-integration` reads the variables of the Integration API itself: the IP address and port
//! to listen on, message tracing, mDNS and the setup timeout.

use crate::{APP_VERSION, built_info};
use std::env;
use std::io;
use std::path::PathBuf;
use ucr_integration::DriverMetadata;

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
    /// Directory for the configuration files: `UC_CONFIG_HOME` when set and not empty, or else the
    /// working directory. The Remote sets the variable.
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
            config_home: ucr_integration::config::config_dir(),
            client_name,
            client_name_changed,
            mdns_disabled: mdns_disabled(env::var(ENV_DISABLE_MDNS).ok().as_deref()),
        }
    }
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
/// release date of a release build. The library checks both when the driver starts.
pub fn driver_metadata() -> Result<DriverMetadata, ucr_integration::Error> {
    let metadata = DriverMetadata::from_json(DRIVER_METADATA)?.with_version(APP_VERSION);
    // Set by the release build.
    Ok(match built_info::RELEASE_DATE {
        Some(date) => metadata.with_release_date(date),
        None => metadata,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ucr_integration::i18n::Catalog;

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

    /// The library takes `driver.json`. `TestDriver` binds with this metadata, so each protocol
    /// test checks that the library accepts it.
    #[test]
    fn driver_metadata_is_valid() {
        let driver = driver_metadata().expect("valid driver.json");
        assert_eq!("appletv_rs", driver.driver_id());
        assert_eq!(APP_VERSION, driver.version());
        let json: serde_json::Value = serde_json::from_str(DRIVER_METADATA).expect("json");
        assert_eq!("Apple TV (Rust)", json["name"]["en"]);
        // The library keeps it without a check. The Remote shows it as the first setup page.
        assert!(json["setup_data_schema"].is_object());
        // The checkbox of the advanced setup, which the setup flow of the library reads, with
        // the English label of the library.
        let settings = json["setup_data_schema"]["settings"]
            .as_array()
            .expect("list");
        let expert = settings
            .iter()
            .find(|s| s["id"] == "expert")
            .expect("the advanced setup");
        assert_eq!(false, expert["field"]["checkbox"]["value"]);
        let label = Catalog::library().text("setup.devices.advanced.label");
        assert_eq!(label.get("en"), expert["label"]["en"].as_str());
        assert_eq!(1, expert["label"].as_object().expect("label").len());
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
}
