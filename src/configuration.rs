// Copyright (c) 2022 Unfolded Circle ApS, Markus Zehnder <markus.z@unfoldedcircle.com>
// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Driver settings from environment variables and the compiled-in driver metadata.
//!
//! `ucr-integration` reads the variables of the Integration API itself: the IP address and port
//! to listen on, message tracing, mDNS, the setup timeout and the artwork settings.

use crate::{APP_VERSION, built_info};
use std::env;
use std::path::PathBuf;
use ucr_integration::DriverMetadata;

/// Environment variable for the client name shown on the Apple TV.
pub const ENV_CLIENT_NAME: &str = "UC_CLIENT_NAME";

/// Environment variable that turns on press-and-hold for the remote entity: a held button comes
/// as one hold and one release. For tests: the Remote sends a tap at the press of a physical
/// button, before the hold.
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
    /// The remote entity has the press-and-hold feature: `UC_PRESS_AND_HOLD` is `1` or `true`.
    pub press_and_hold: bool,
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
            data_home: ucr_integration::config::data_dir(),
            client_name,
            client_name_changed,
            press_and_hold: env_switch(env::var(ENV_PRESS_AND_HOLD).ok().as_deref()),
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

/// `true` for the values `1` and `true` of a variable that turns a feature on. Each other
/// value, and a variable that is not set, is `false`.
fn env_switch(value: Option<&str>) -> bool {
    matches!(value, Some("1" | "true"))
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
            (None, false),
            (Some(""), false),
            (Some("0"), false),
            (Some("false"), false),
            (Some("1"), true),
            (Some("true"), true),
            (Some("TRUE"), false),
            (Some("yes"), false),
            (Some(" 1"), false),
            (Some("on"), false),
        ] {
            assert_eq!(on, env_switch(value), "{value:?}");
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
