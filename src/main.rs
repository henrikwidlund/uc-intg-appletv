// Copyright (c) 2022 Unfolded Circle ApS, Markus Zehnder <markus.z@unfoldedcircle.com>
// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Apple TV integration for the Unfolded Circle Remote.
//!
//! `ucr-integration` serves the Integration-API. The Apple TV devices are controlled with the
//! `ratv` library.

mod config_store;
mod configuration;
mod device;
mod driver;
mod entities;
mod errors;
mod logging;
mod panics;
#[cfg(test)]
mod send_checks;
mod setup;
mod startup;
#[cfg(test)]
mod test_support;
mod util;
#[cfg(test)]
mod wait_limit_tests;

use crate::config_store::FileStore;
use crate::configuration::Settings;
use crate::device::DeviceContext;
use crate::driver::lost_pairing::LostPairings;
use crate::driver::manager::{self, Manager};
use crate::setup::Ratv;
use log::{error, info, warn};
use startup::{APP_VERSION, built_info};
use std::io;
use std::sync::Arc;
use std::time::Duration;
use ucr_integration::artwork::ArtworkConfig;
use ucr_integration::{Integration, ShutdownSignal};

/// Size limit of the image cache on disk, in units of 1,000,000 bytes.
/// `UC_ARTWORK_CACHE_SIZE_MB` overrides it.
const ARTWORK_CACHE_MB: u32 = 16;

#[tokio::main(flavor = "current_thread")]
async fn main() -> io::Result<()> {
    // The device actors and the device manager are local tasks.
    tokio::task::LocalSet::new().run_until(run()).await
}

// Holds the manager, which is not `Send`.
#[allow(clippy::future_not_send)]
async fn run() -> io::Result<()> {
    // The log level page of the setup offers debug and trace for these targets only. A name
    // matches each target that starts with it, so `ratv` also covers the other ratv crates.
    let log = ucr_integration::logging::init().with_driver_targets([
        env!("CARGO_CRATE_NAME"),
        "ratv",
        "ucr_integration",
    ]);
    // On Unix, catches Ctrl-C and SIGTERM from here on, also while the driver starts; elsewhere
    // Ctrl-C is caught once the driver waits for it. After the logger, so that a failure to listen
    // for a signal is logged.
    let signal = ShutdownSignal::new();
    let settings = Settings::from_env();
    info!("Starting {} {APP_VERSION}", env!("CARGO_PKG_NAME"));
    if settings.client_name_changed {
        warn!(
            "{} is not usable as it is. Using the name {:?}",
            configuration::ENV_CLIENT_NAME,
            settings.client_name
        );
    }
    if settings.press_and_hold {
        info!(
            "Press-and-hold of the remote entity is on ({})",
            configuration::ENV_PRESS_AND_HOLD
        );
    }
    let metadata = configuration::driver_metadata()
        .inspect_err(|e| error!("Cannot read the driver metadata: {e}"))
        .map_err(io::Error::other)?;

    let devices = config_store::open_devices(&settings.config_home)
        .await
        .inspect_err(|e| error!("Cannot read the configured devices: {e}"))
        .map_err(io::Error::other)?;
    config_store::move_caches(&settings.config_home, &settings.data_home);
    let store = FileStore::new(settings.data_home);

    let network = Ratv {
        client_name: settings.client_name.clone(),
    };
    // The links of the device manager set it, and the setup flow reads it.
    let lost_pairings = LostPairings::default();
    // The menu of the advanced setup offers the log level.
    let flow = setup::apple_tv_flow(network, devices.clone(), lost_pairings.clone())
        .inspect_err(|e| error!("Cannot read the setup texts: {e}"))
        .map_err(io::Error::other)?
        .with_log_level(log);
    let integration = Integration::builder(metadata)
        .setup(flow)
        // The device actor answers a command at once and holds it while it connects, see
        // `CONNECT_WAIT` in `device/actor/mod.rs`. A wait in the library would delay the answer
        // until the link shows `Connected`, which can come up to `CONNECTED_HOLD` after the
        // connect.
        .connect_wait(Duration::ZERO)
        .artwork(ArtworkConfig::new().cache_size_mb(ARTWORK_CACHE_MB))
        .bind()
        .await
        .inspect_err(|e| error!("Cannot start the driver: {e}"))
        .map_err(io::Error::other)?;
    info!("Listening on: {}", integration.local_addr());

    let ctx = Arc::new(DeviceContext {
        client_name: settings.client_name,
        store: store.clone(),
        artwork: integration.handle().artwork(),
        press_and_hold: settings.press_and_hold,
    });
    let manager = Manager::new(
        integration.handle(),
        ctx,
        devices,
        Box::new(manager::make_apple_tv),
        lost_pairings,
    )
    .await
    .inspect_err(|e| error!("Cannot add the devices: {e}"))
    .map_err(io::Error::other)?;
    let manager = manager.spawn();

    // Ctrl-C or SIGTERM stops the driver: the library closes each Remote connection with the
    // close code 1001 and waits up to 5 s for them. A second Ctrl-C or SIGTERM ends the process
    // at once, also during the stop of the devices and the flush below.
    let result = integration
        .run_until(signal)
        .await
        .inspect_err(|e| error!("Server error: {e}"))
        .map_err(io::Error::other);
    // After the release of the held buttons by the library: each actor ends what a hold left
    // running on the Apple TV. Waits up to `manager::STOP_WAIT`. Before the flush, so that the
    // last cache saves of the actors are written.
    manager.stop().await;
    // The caches that are queued.
    store.flush().await;
    info!("Stopped");
    result
}
