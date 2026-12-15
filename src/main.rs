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
use crate::setup::{AppleTvFlow, Ratv};
use log::{error, info, warn};
use startup::{APP_VERSION, built_info};
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::AtomicU8;
use tokio::sync::oneshot;
use ucr_integration::Integration;

#[tokio::main(flavor = "current_thread")]
async fn main() -> io::Result<()> {
    // The device actors and the device manager are local tasks.
    tokio::task::LocalSet::new().run_until(run()).await
}

// Holds the manager, which is not `Send`.
#[allow(clippy::future_not_send)]
async fn run() -> io::Result<()> {
    let settings = Settings::from_env();
    let loaded = config_store::load_settings(&settings.config_home).await;
    let driver_settings = loaded.as_ref().copied().unwrap_or_default();
    logging::init(driver_settings.debug_log);
    info!("Starting {} {APP_VERSION}", built_info::PKG_NAME);
    if let Err(e) = &loaded {
        error!("{e}. Using the default settings");
    }
    if settings.client_name_changed {
        warn!(
            "{} is not usable as it is. Using the name {:?}",
            configuration::ENV_CLIENT_NAME,
            settings.client_name
        );
    }
    if driver_settings.debug_log && !logging::rust_log_sets_filter() {
        info!("Debug log is on");
    }
    if cfg!(not(feature = "mdns")) && !settings.mdns_disabled {
        warn!("No mDNS library support included: service will not be published!");
    }
    let artwork_port = configuration::artwork_port().inspect_err(|e| error!("{e}"))?;
    let metadata = configuration::driver_metadata()
        .inspect_err(|e| error!("Cannot read the driver metadata: {e}"))
        .map_err(io::Error::other)?;
    let mut signals =
        StopSignals::new().inspect_err(|e| error!("Cannot listen for stop signals: {e}"))?;

    let devices = config_store::open_devices(&settings.config_home)
        .await
        .inspect_err(|e| error!("Cannot read the configured devices: {e}"))
        .map_err(io::Error::other)?;
    let store = FileStore::new(settings.config_home.clone());
    let artwork = ArtworkStore::new(settings.config_home.join("artwork"));

    let (host, requests) = manager::host(driver_settings);
    let network = Ratv {
        client_name: settings.client_name.clone(),
    };
    let flow = AppleTvFlow::new(host, network, devices.clone())
        .inspect_err(|e| error!("Cannot read the setup texts: {e}"))
        .map_err(io::Error::other)?;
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
        siri_mode: AtomicU8::new(driver_settings.siri_mode as u8),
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
    tokio::task::spawn_local(manager.run(requests));

    // The first signal stops the driver: it closes each Remote connection with the close code
    // 1001 and waits up to 5 s for them. A second signal ends the wait at once.
    let (first, first_rx) = oneshot::channel::<()>();
    let (second, second_rx) = oneshot::channel();
    tokio::task::spawn_local(async move {
        let signal = signals.recv().await;
        info!("{signal} received, stopping");
        let _ = first.send(());
        let _ = second.send(signals.recv().await);
    });
    let stop = async {
        let _ = first_rx.await;
    };
    let result = tokio::select! {
        result = integration.run_until(stop) => result
            .inspect_err(|e| error!("Server error: {e}"))
            .map_err(io::Error::other),
        Ok(signal) = second_rx => {
            warn!("{signal} received again, stopping at once");
            Ok(())
        }
    };
    // The settings and caches that are queued.
    store.flush().await;
    info!("Stopped");
    result
}

/// The signals that stop the driver: SIGTERM, SIGINT and SIGQUIT on Unix, Ctrl-C on other
/// systems.
struct StopSignals {
    #[cfg(unix)]
    terminate: tokio::signal::unix::Signal,
    #[cfg(unix)]
    interrupt: tokio::signal::unix::Signal,
    #[cfg(unix)]
    quit: tokio::signal::unix::Signal,
}

impl StopSignals {
    #[cfg(unix)]
    fn new() -> io::Result<Self> {
        use tokio::signal::unix::{SignalKind, signal};
        Ok(Self {
            terminate: signal(SignalKind::terminate())?,
            interrupt: signal(SignalKind::interrupt())?,
            quit: signal(SignalKind::quit())?,
        })
    }

    #[cfg(not(unix))]
    #[allow(clippy::unnecessary_wraps)]
    const fn new() -> io::Result<Self> {
        Ok(Self {})
    }

    /// Wait for the next signal. Returns its name.
    #[cfg(unix)]
    async fn recv(&mut self) -> &'static str {
        tokio::select! {
            _ = self.terminate.recv() => "SIGTERM",
            _ = self.interrupt.recv() => "SIGINT",
            _ = self.quit.recv() => "SIGQUIT",
        }
    }

    /// Wait for the next signal. Returns its name.
    #[cfg(not(unix))]
    #[allow(clippy::unused_self, clippy::needless_pass_by_ref_mut)]
    async fn recv(&mut self) -> &'static str {
        if let Err(e) = tokio::signal::ctrl_c().await {
            error!("Cannot listen for Ctrl-C: {e}");
            std::future::pending::<()>().await;
        }
        "Ctrl-C"
    }
}
