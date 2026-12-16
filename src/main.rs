// Copyright (c) 2022 Unfolded Circle ApS, Markus Zehnder <markus.z@unfoldedcircle.com>
// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Apple TV integration for the Unfolded Circle Remote.
//!
//! `ucr-integration` serves the Integration-API. The Apple TV devices are controlled with the
//! `ratv` library.

mod artwork;
mod config_store;
mod configuration;
mod device;
mod driver;
mod entities;
mod errors;
mod logging;
#[cfg(test)]
mod send_checks;
mod setup;
mod startup;
#[cfg(test)]
mod test_support;
mod util;
#[cfg(test)]
mod wait_limit_tests;

use crate::artwork::ArtworkStore;
use crate::config_store::FileStore;
use crate::configuration::Settings;
use crate::device::DeviceContext;
use crate::driver::manager::{self, Manager};
use crate::setup::Ratv;
use log::{error, info, warn};
use startup::{APP_VERSION, built_info};
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use ucr_integration::{Integration, ShutdownSignal};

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
    // Catches Ctrl-C and SIGTERM from here on, also while the driver starts. After the logger, so
    // that a failure to listen for a signal is logged.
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
    let artwork_port = configuration::artwork_port().inspect_err(|e| error!("{e}"))?;
    let metadata = configuration::driver_metadata()
        .inspect_err(|e| error!("Cannot read the driver metadata: {e}"))
        .map_err(io::Error::other)?;

    let devices = config_store::open_devices(&settings.config_home)
        .await
        .inspect_err(|e| error!("Cannot read the configured devices: {e}"))
        .map_err(io::Error::other)?;
    let store = FileStore::new(settings.config_home.clone());
    let artwork = ArtworkStore::new(settings.config_home.join("artwork"));

    let network = Ratv {
        client_name: settings.client_name.clone(),
    };
    // The menu of the advanced setup offers the log level.
    let flow = setup::apple_tv_flow(network, devices.clone())
        .inspect_err(|e| error!("Cannot read the setup texts: {e}"))
        .map_err(io::Error::other)?
        .with_log_level(log);
    let integration = Integration::builder(metadata)
        .setup(flow)
        .bind()
        .await
        .inspect_err(|e| error!("Cannot start the driver: {e}"))
        .map_err(io::Error::other)?;
    info!("Listening on: {}", integration.local_addr());

    // The address of the Integration API: a specific address, or all IPv4 addresses. `::` also
    // takes IPv6.
    let artwork_address = SocketAddr::new(integration.local_addr().ip(), artwork_port);
    let artwork_listener = tokio::net::TcpListener::bind(artwork_address)
        .await
        .inspect_err(|e| error!("Cannot listen for artwork on {artwork_address}: {e}"))?;
    let artwork_address = artwork_listener
        .local_addr()
        .inspect_err(|e| error!("Cannot read the artwork address: {e}"))?;
    info!("Artwork on port: {}", artwork_address.port());
    tokio::spawn(artwork::serve(artwork_listener, artwork.clone()));

    let ctx = Arc::new(DeviceContext {
        client_name: settings.client_name,
        artwork_listen: artwork_address,
        store: store.clone(),
        artwork,
    });
    let manager = Manager::new(
        integration.handle(),
        ctx,
        devices,
        Box::new(manager::start_apple_tv),
    )
    .await
    .inspect_err(|e| error!("Cannot add the devices: {e}"))
    .map_err(io::Error::other)?;
    tokio::task::spawn_local(manager.run());

    // Ctrl-C or SIGTERM stops the driver: the library closes each Remote connection with the
    // close code 1001 and waits up to 5 s for them. A second Ctrl-C or SIGTERM ends the process
    // at once, also during the flush below.
    let result = integration
        .run_until(signal)
        .await
        .inspect_err(|e| error!("Server error: {e}"))
        .map_err(io::Error::other);
    // The caches that are queued.
    store.flush().await;
    info!("Stopped");
    result
}
