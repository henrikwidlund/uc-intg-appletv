// Copyright (c) 2022 Unfolded Circle ApS, Markus Zehnder <markus.z@unfoldedcircle.com>
// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Driver settings from environment variables, the compiled-in driver metadata and the builder
//! of the driver.
//!
//! `ucr-integration` reads the variables of the Integration API itself: the IP address and port
//! to listen on, message tracing, mDNS, the setup timeout and the artwork settings.

use crate::{APP_VERSION, built_info};
use log::warn;
use std::env::{self, VarError};
use std::path::PathBuf;
use std::time::Duration;
use ucr_integration::{DriverMetadata, Integration, IntegrationBuilder};

/// Environment variable for the client name shown on the Apple TV.
pub const ENV_CLIENT_NAME: &str = "UC_CLIENT_NAME";

/// Environment variable that turns on press-and-hold for the remote entity and the media player:
/// a held button comes as one hold and one release. For tests: the Remote sends a tap at the press
/// of a physical button, before the hold.
pub const ENV_PRESS_AND_HOLD: &str = "UC_PRESS_AND_HOLD";

/// Compiled-in driver metadata in JSON format.
const DRIVER_METADATA: &str = include_str!("../resources/driver.json");

/// Driver settings.
#[derive(Debug, Clone)]
pub struct Settings {
    /// Directory for the configuration files: `UC_CONFIG_HOME` when set and not empty, or else the
    /// working directory. The Remote sets the variable.
    pub config_home: PathBuf,
    /// Directory for the cache files: `UC_DATA_HOME` when set and not empty, or else
    /// [`Self::config_home`]. The Remote sets the variable.
    pub data_home: PathBuf,
    /// Name shown on the Apple TV for pairing and connections.
    pub client_name: String,
    /// Control characters were removed from `UC_CLIENT_NAME`. White space at the ends does not
    /// count.
    pub client_name_changed: bool,
    /// The remote entity and the media player have the press-and-hold feature:
    /// `UC_PRESS_AND_HOLD` is `1` or `true`.
    /// See [`read_press_and_hold`] for the other values.
    pub press_and_hold: bool,
}

impl Settings {
    /// Read the settings from the environment. Logs a warning for a value of `UC_PRESS_AND_HOLD`
    /// that is not known, so call it after the logger is set up.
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
            data_home: ucr_integration::config::data_dir(),
            client_name,
            client_name_changed,
            press_and_hold: read_press_and_hold(),
        }
    }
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

/// The value of [`ENV_PRESS_AND_HOLD`]: `1` or `true` is on. Each value that [`env_switch`] does
/// not know is off and logs a warning.
fn read_press_and_hold() -> bool {
    let value = env::var(ENV_PRESS_AND_HOLD);
    env_switch(&value).unwrap_or_else(|| {
        warn!("{}", unknown_switch(ENV_PRESS_AND_HOLD, &value));
        false
    })
}

/// `true` for `1` and `true`, `false` for no value, an empty one, `0` and `false`. `None` for
/// another value, also one that is not valid Unicode.
fn env_switch(value: &Result<String, VarError>) -> Option<bool> {
    match value {
        Ok(text) => match text.as_str() {
            "1" | "true" => Some(true),
            "" | "0" | "false" => Some(false),
            _ => None,
        },
        Err(VarError::NotPresent) => Some(false),
        Err(VarError::NotUnicode(_)) => None,
    }
}

/// The warning for the value `value` of the variable `name` that [`env_switch`] does not know.
fn unknown_switch(name: &str, value: &Result<String, VarError>) -> String {
    const OFF: &str = "it stays off. Use 1 or true for on, 0 or false for off";
    match value {
        Ok(text) => format!("{name}={text:?} is not known: {OFF}"),
        Err(e) => format!("{name}: {e}: {OFF}"),
    }
}

/// The builder of the driver with the settings that the driver and its tests share.
///
/// The connect wait of the library is off. The device actor answers a command at once and holds
/// it while it connects, see `CONNECT_WAIT` in `device/actor/mod.rs`. A wait in the library would
/// delay the answer until the link shows `Connected`, which can come up to `CONNECTED_HOLD` after
/// the connect.
pub fn builder(metadata: DriverMetadata) -> IntegrationBuilder {
    Integration::builder(metadata).connect_wait(Duration::ZERO)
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
    use ucr_integration::setup::field_ids;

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
    fn env_switch_is_on_for_1_and_true_only() {
        for (value, on) in [
            ("", Some(false)),
            ("0", Some(false)),
            ("false", Some(false)),
            ("1", Some(true)),
            ("true", Some(true)),
            // Not known: a warning, and off.
            ("TRUE", None),
            ("yes", None),
            (" 1", None),
            ("on", None),
        ] {
            assert_eq!(on, env_switch(&Ok(value.into())), "{value:?}");
        }
        assert_eq!(Some(false), env_switch(&Err(VarError::NotPresent)));
        // Not valid Unicode: a warning, and off.
        let not_unicode = VarError::NotUnicode(std::ffi::OsString::new());
        assert_eq!(None, env_switch(&Err(not_unicode)));
    }

    /// The warning names the variable, the value in quotes and the values that are known.
    #[test]
    fn the_warning_for_an_unknown_switch_value_names_it() {
        assert_eq!(
            "UC_PRESS_AND_HOLD=\"yes\\n\" is not known: it stays off. Use 1 or true for on, 0 or \
             false for off",
            unknown_switch(ENV_PRESS_AND_HOLD, &Ok("yes\n".into()))
        );
        let not_unicode = VarError::NotUnicode(std::ffi::OsString::from("x"));
        let text = unknown_switch(ENV_PRESS_AND_HOLD, &Err(not_unicode));
        assert!(text.starts_with("UC_PRESS_AND_HOLD: "), "{text}");
        assert!(text.ends_with("0 or false for off"), "{text}");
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
            .find(|s| s["id"] == field_ids::EXPERT)
            .expect("the advanced setup");
        assert_eq!(false, expert["field"]["checkbox"]["value"]);
        let label = Catalog::library().text("setup.devices.advanced.label");
        assert_eq!(label.get("en"), expert["label"]["en"].as_str());
        assert_eq!(1, expert["label"].as_object().expect("label").len());
        // The other fields of the page are own: their ids have no library prefix.
        assert!(
            settings
                .iter()
                .filter(|s| s["id"] != field_ids::EXPERT)
                .all(|s| !s["id"].as_str().expect("id").starts_with(field_ids::PREFIX))
        );
        // A release build sets the date of `UC_RELEASE_DATE`.
        if let Some(date) = built_info::RELEASE_DATE {
            let driver = serde_json::to_value(&driver).expect("json");
            assert_eq!(date, driver["release_date"]);
        }
    }
}
