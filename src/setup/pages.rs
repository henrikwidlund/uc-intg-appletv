// Copyright (c) 2026 Henrik Widlund
// Copyright (c) 2023 Unfolded Circle ApS, Markus Zehnder <markus.z@unfoldedcircle.com>
// SPDX-License-Identifier: MPL-2.0

//! The own pages of the setup flow. The field ids are what the flow reads from the answers.

use super::Found;
use crate::config_store::{DeviceConfig, DriverSettings, SiriMode};
use strum::VariantArray;
use ucr_integration::setup::{Field, Form};

/// The PIN that the Apple TV `name` shows. A text field keeps a leading zero.
pub fn pin(name: &str) -> Form {
    Form::new("Enter the PIN")
        .field(Field::text("pin", format!("Enter the PIN shown on {name}")).pattern("^[0-9]{4}$"))
}

/// The options of a new Apple TV after the pairing, and the driver settings.
pub fn device(cfg: &DeviceConfig, settings: DriverSettings) -> Form {
    Form::new("Apple TV settings")
        .field(address(cfg))
        .field(global_volume(cfg.global_volume))
        .field(debug_log(settings.debug_log))
        .field(siri_mode(settings.siri_mode))
}

/// The driver settings.
pub fn settings(settings: DriverSettings) -> Form {
    Form::new("Driver settings")
        .field(debug_log(settings.debug_log))
        .field(siri_mode(settings.siri_mode))
}

/// The options of a configured device, and the Apple TVs on the network it can be linked to.
pub fn configure(cfg: &DeviceConfig, found: &[Found]) -> Form {
    let current = found
        .iter()
        .find(|f| cfg.matches_any(f.ids()))
        .map_or("", |f| f.id.as_str());
    let items = found
        .iter()
        .map(|f| (f.id.as_str(), format!("{} ({})", device_label(f), f.id)))
        .chain([("", "Not found: keep the current identifiers".to_owned())]);
    Form::new("Configure your Apple TV")
        .field(Field::dropdown("device", "Apple TV on the network", items).selected(current))
        .field(address(cfg))
        .field(global_volume(cfg.global_volume))
}

/// The address field with the address that the user entered for the device.
fn address(cfg: &DeviceConfig) -> Field {
    let address = match cfg.address {
        Some(a) if cfg.manual_address => a.to_string(),
        _ => String::new(),
    };
    Field::text("address", "IP address (optional)")
        .value(address)
        .into()
}

fn debug_log(value: bool) -> Field {
    Field::checkbox(
        "debug_log",
        "Debug log (for error reports, more log lines)",
        value,
    )
}

fn siri_mode(value: SiriMode) -> Field {
    let items = SiriMode::VARIANTS
        .iter()
        .map(|&m| (<&str>::from(m), m.label()));
    Field::dropdown(
        "siri_mode",
        "Siri protocol (change only to find errors)",
        items,
    )
    .selected(<&str>::from(value))
    .into()
}

fn global_volume(value: bool) -> Field {
    Field::checkbox(
        "global_volume",
        "Change volume on all connected devices",
        value,
    )
}

/// The name of a found Apple TV with its address, as the choice page shows it.
pub fn device_label(f: &Found) -> String {
    f.address
        .map_or_else(|| f.name.clone(), |a| format!("{} ({a})", f.name))
}
