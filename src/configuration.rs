// Copyright (c) 2022 Unfolded Circle ApS, Markus Zehnder <markus.z@unfoldedcircle.com>
// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Driver settings from environment variables and the compiled-in driver metadata.

use crate::{APP_VERSION, built_info};
use serde::de::value::{self, StrDeserializer};
use std::collections::HashMap;
use std::env;
use std::io;
use std::path::PathBuf;
use std::time::Duration;
use uc_api::intg::IntegrationDriverUpdate;

/// Environment variable for the driver setup flow timeout in seconds. `0` disables the timeout.
pub const ENV_SETUP_TIMEOUT: &str = "UC_SETUP_TIMEOUT";
/// Default driver setup flow timeout in seconds. The Remote aborts a setup itself, so this is
/// only a fallback.
pub const DEF_SETUP_TIMEOUT_SEC: u64 = 3600;
/// Environment variable for the configuration directory. The Remote sets it.
const ENV_CONFIG_HOME: &str = "UC_CONFIG_HOME";
/// Environment variable for the network interface to listen on.
const ENV_INTERFACE: &str = "UC_INTEGRATION_INTERFACE";
/// Environment variable for the HTTP port to listen on.
pub const ENV_HTTP_PORT: &str = "UC_INTEGRATION_HTTP_PORT";
/// Environment variable to disable mDNS service publishing. Not needed on the Remote.
pub const ENV_DISABLE_MDNS_PUBLISH: &str = "UC_DISABLE_MDNS_PUBLISH";
/// Environment variable for Integration-API tracing of text messages: `all`, `in` or `out`.
///
/// **Attention:** only for debugging. Messages can contain personal data. PINs and backups are
/// hidden.
pub const ENV_API_MSG_TRACING: &str = "UC_API_MSG_TRACING";
/// Environment variable for the client name shown on the Apple TV.
pub const ENV_CLIENT_NAME: &str = "UC_CLIENT_NAME";

const DEF_INTERFACE: &str = "0.0.0.0";
pub const DEF_HTTP_PORT: u16 = 9090;
const DEF_DRIVER_ID: &str = "appletv_rs";
const DEF_DRIVER_NAME: &str = "Apple TV (Rust)";

/// Compiled-in driver metadata in JSON format.
const DRIVER_METADATA: &str = include_str!("../resources/driver.json");

/// Driver settings.
#[derive(Debug, Clone)]
pub struct Settings {
    /// Interface address to listen on.
    pub interface: String,
    /// HTTP port for the WebSocket server and the artwork route.
    pub http_port: u16,
    /// `UC_INTEGRATION_HTTP_PORT` is not a port number, so the default port is used.
    pub http_port_invalid: bool,
    /// Directory for the configuration files.
    pub config_home: PathBuf,
    /// Name shown on the Apple TV for pairing and connections.
    pub client_name: String,
    /// Control characters were removed from `UC_CLIENT_NAME`. White space at the ends does not
    /// count.
    pub client_name_changed: bool,
    /// WebSocket heartbeat settings.
    pub heartbeat: HeartbeatSettings,
}

/// WebSocket heartbeat settings for sending ping frames.
#[derive(Debug, Clone, Copy)]
pub struct HeartbeatSettings {
    /// How often ping frames are sent.
    pub interval: Duration,
    /// Time without client activity before the connection is closed.
    pub timeout: Duration,
}

impl Default for HeartbeatSettings {
    fn default() -> Self {
        Self {
            interval: Duration::from_secs(20),
            timeout: Duration::from_secs(40),
        }
    }
}

impl Settings {
    /// Read the settings from the environment.
    pub fn from_env() -> Self {
        let env_port = env::var(ENV_HTTP_PORT).ok();
        let (http_port, http_port_invalid) = env_http_port(env_port.as_deref());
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
            interface: env::var(ENV_INTERFACE).unwrap_or_else(|_| DEF_INTERFACE.into()),
            http_port,
            http_port_invalid,
            config_home: env::var_os(ENV_CONFIG_HOME)
                .map_or_else(|| PathBuf::from("."), PathBuf::from),
            client_name,
            client_name_changed,
            heartbeat: HeartbeatSettings::default(),
        }
    }
}

/// The port from the value of `UC_INTEGRATION_HTTP_PORT`, and `true` if the value is not a port
/// number. Then the port is [`DEF_HTTP_PORT`]. White space at the ends does not count. No value
/// or an empty value gives the default port and `false`. Port `0` is kept: the system then
/// chooses a free port.
fn env_http_port(value: Option<&str>) -> (u16, bool) {
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return (DEF_HTTP_PORT, false);
    };
    value
        .parse()
        .map_or((DEF_HTTP_PORT, true), |port| (port, false))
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

/// Get the driver metadata from the compiled-in `driver.json`.
pub fn get_driver_metadata() -> Result<IntegrationDriverUpdate, io::Error> {
    let mut driver: IntegrationDriverUpdate =
        serde_json::from_str(DRIVER_METADATA).map_err(|e| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("Invalid driver.json: {e}"),
            )
        })?;

    if driver.driver_id.is_none() {
        driver.driver_id = Some(DEF_DRIVER_ID.into());
    }
    if driver.name.as_ref().is_none_or(HashMap::is_empty) {
        driver.name = Some(HashMap::from([("en".into(), DEF_DRIVER_NAME.into())]));
    }
    driver.token = None;
    driver.version = Some(APP_VERSION.to_string());
    // Set by the release build.
    if let Some(date) = built_info::RELEASE_DATE {
        // Parsed by the date type of `uc_api`, so the driver does not name it.
        let date = serde::Deserialize::deserialize(StrDeserializer::<value::Error>::new(date))
            .map_err(|e| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("Invalid UC_RELEASE_DATE {date}: {e}"),
                )
            })?;
        driver.release_date = Some(date);
    }

    Ok(driver)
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
    fn env_http_port_flags_invalid_values() {
        for (value, port, invalid) in [
            (None, DEF_HTTP_PORT, false),
            (Some(""), DEF_HTTP_PORT, false),
            (Some("  "), DEF_HTTP_PORT, false),
            (Some("8080"), 8080, false),
            (Some(" 8080\n"), 8080, false),
            (Some("0"), 0, false),
            (Some("65535"), 65535, false),
            (Some("65536"), DEF_HTTP_PORT, true),
            (Some("-1"), DEF_HTTP_PORT, true),
            (Some("80 80"), DEF_HTTP_PORT, true),
            (Some("http"), DEF_HTTP_PORT, true),
        ] {
            assert_eq!((port, invalid), env_http_port(value), "{value:?}");
        }
    }

    #[test]
    fn driver_metadata_is_valid() {
        let driver = get_driver_metadata().expect("valid driver.json");
        assert_eq!(Some(DEF_DRIVER_ID), driver.driver_id.as_deref());
        assert!(driver.setup_data_schema.is_some());
        if let Some(date) = built_info::RELEASE_DATE {
            let set = driver.release_date.map(|d| d.to_string());
            assert_eq!(Some(date), set.as_deref());
        }
    }
}
