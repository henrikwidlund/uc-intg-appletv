// Copyright (c) 2026 Henrik Widlund
// Copyright (c) 2023 Unfolded Circle ApS, Markus Zehnder <markus.z@unfoldedcircle.com>
// SPDX-License-Identifier: MPL-2.0

//! The pages of the setup flow. The field ids are what the flow reads from the answers.

use super::{ConfigAction, Found};
use crate::config_store::{DeviceConfig, DriverSettings, SiriMode};
use std::fmt::Write as _;
use strum::VariantArray;
use ucr_integration::setup::{Field, Form};

/// The first page of a first setup: restore a backup or continue with the discovery.
pub fn restore_choice(settings: DriverSettings, configured: usize) -> Form {
    Form::new("Restore")
        .field(Field::label(
            "info",
            "Backup",
            restore_choice_text(configured),
        ))
        .field(Field::checkbox(
            "restore_from_backup",
            "Restore from backup",
            false,
        ))
        .field(debug_log(settings.debug_log))
        .field(siri_mode(settings.siri_mode))
}

/// The text of [`restore_choice`]. With `configured` devices, it says that the setup replaces
/// them.
pub fn restore_choice_text(configured: usize) -> String {
    let mut text = String::from(
        "Do you have a configuration backup? Restore it now. Otherwise, continue to add a new device.",
    );
    if configured > 0 {
        let devices = if configured == 1 { "device" } else { "devices" };
        // A write to a `String` gives no error.
        let _ = write!(
            text,
            "\n\n**Attention:** this setup replaces the {configured} configured {devices} when it pairs an Apple TV or restores a backup."
        );
    }
    text.push_str(
        "\n\nYou can make a backup later: run the setup again and choose _Backup configuration_.",
    );
    text
}

/// The backup text to restore. A password field, so the Remote does not show the text.
pub fn restore() -> Form {
    Form::new("Restore configuration")
        .field(Field::label(
            "info",
            "Restore configuration",
            "Paste the backup below. It replaces all configured devices.",
        ))
        .field(Field::password("restore_data", "Backup data"))
}

/// The backup text of the devices. The user only reads the page.
pub fn backup(text: &str) -> Form {
    Form::new("Backup configuration")
        .field(Field::label(
            "info",
            "Backup",
            "Copy the data below and keep it in a safe place. It contains the pairing credentials of your Apple TV devices. Do not share it.",
        ))
        .field(Field::textarea("backup_data", "Backup data").value(text))
}

/// An optional IP address for the discovery.
pub fn discover() -> Form {
    Form::new("Setup mode")
        .field(Field::label(
            "info",
            "Discover or connect to Apple TV device",
            "Leave blank to use auto-discovery and click _Next_.\n\nAuto-discovery finds devices on the same network as this integration (the Remote, or the computer it runs on), or through an mDNS reflector. Enter the IP address for a device on another network.",
        ))
        .field(Field::text("address", "IP address (optional)"))
}

/// The configured devices, the action, and the driver settings. `devices` are in list order.
pub fn config_mode(devices: &[DeviceConfig], settings: DriverSettings) -> Form {
    let mut actions = vec![ConfigAction::Add];
    let choice = if devices.is_empty() {
        Field::dropdown("choice", "Configured devices", [("", "---")]).selected("")
    } else {
        actions.extend([
            ConfigAction::Remove,
            ConfigAction::Configure,
            ConfigAction::Pair,
            ConfigAction::Reset,
            ConfigAction::Backup,
        ]);
        let items = devices
            .iter()
            .map(|c| (c.key.as_str(), format!("{} ({})", c.name, c.id)));
        Field::dropdown("choice", "Configured devices", items).selected(devices[0].key.as_str())
    };
    actions.extend([ConfigAction::Restore, ConfigAction::Settings]);
    let actions = actions.into_iter().map(|a| (<&str>::from(a), a.label()));
    Form::new("Configuration mode")
        .field(choice)
        .field(
            Field::dropdown("action", "Action", actions).selected(<&str>::from(ConfigAction::Add)),
        )
        .field(debug_log(settings.debug_log))
        .field(siri_mode(settings.siri_mode))
}

/// The found Apple TVs to pair.
pub fn choose_device(found: &[Found]) -> Form {
    let items = found.iter().map(|f| (f.id.as_str(), device_label(f)));
    let mut choice = Field::dropdown("choice", "Choose your Apple TV", items);
    if let Some(first) = found.first() {
        choice = choice.selected(first.id.as_str());
    }
    Form::new("Please choose your Apple TV")
        .field(choice)
        .field(global_volume(true))
}

/// The PIN that the Apple TV `name` shows. A text field keeps a leading zero.
pub fn pin(name: &str) -> Form {
    Form::new("Enter the PIN")
        .field(Field::text("pin", format!("Enter the PIN shown on {name}")).pattern("^[0-9]{4}$"))
}

/// The options of a configured device, and the Apple TVs on the network it can be linked to.
pub fn configure(cfg: &DeviceConfig, found: &[Found]) -> Form {
    let address = match cfg.address {
        Some(a) if cfg.manual_address => a.to_string(),
        _ => String::new(),
    };
    let current = found
        .iter()
        .find(|f| cfg.matches(f.ids()))
        .map_or("", |f| f.id.as_str());
    let items = found
        .iter()
        .map(|f| (f.id.as_str(), format!("{} ({})", device_label(f), f.id)))
        .chain([("", "Not found: keep the current identifiers".to_owned())]);
    Form::new("Configure your Apple TV")
        .field(Field::dropdown("device", "Apple TV on the network", items).selected(current))
        .field(Field::text("address", "IP address (optional)").value(address))
        .field(global_volume(cfg.global_volume))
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

fn device_label(f: &Found) -> String {
    f.address
        .map_or_else(|| f.name.clone(), |a| format!("{} ({a})", f.name))
}
