// Copyright (c) 2022 Unfolded Circle ApS, Markus Zehnder <markus.z@unfoldedcircle.com>
// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Apple TV integration for the Unfolded Circle Remote.
//!
//! Implements the Integration-API as a WebSocket server. The Apple TV devices are controlled
//! with the `ratv` library.

mod artwork;
mod config_store;
mod configuration;
mod controller;
mod device;
mod driver;
mod entities;
mod errors;
mod logging;
#[cfg(test)]
mod send_checks;
mod server;
mod setup;
mod startup;
#[cfg(test)]
mod test_support;
mod util;
#[cfg(test)]
mod wait_limit_tests;

use crate::artwork::ArtworkStore;
use crate::configuration::{ENV_DISABLE_MDNS_PUBLISH, Settings};
use crate::controller::Controller;
use crate::server::{Shutdown, publish_service};
use crate::util::bool_from_env;
use actix::Actor;
use actix_web::dev::Server;
use actix_web::{App, HttpServer, web};
use log::{error, info, warn};
use startup::{APP_VERSION, built_info};
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
use std::time::Duration;
use uc_api::intg::IntegrationDriverUpdate;
use uc_api::util::text_from_language_map;

#[actix_web::main]
async fn main() -> io::Result<()> {
    let settings = Settings::from_env();
    let loaded = config_store::load_settings(&settings.config_home);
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
    if settings.http_port_invalid {
        warn!(
            "Invalid {} value, using the default {}",
            configuration::ENV_HTTP_PORT,
            configuration::DEF_HTTP_PORT
        );
    }
    if driver_settings.debug_log && !logging::rust_log_sets_filter() {
        info!("Debug log is on");
    }
    let artwork_port = configuration::artwork_port().inspect_err(|e| error!("{e}"))?;
    let driver_metadata = configuration::get_driver_metadata()
        .inspect_err(|e| error!("Cannot read the driver metadata: {e}"))?;
    let signals =
        StopSignals::new().inspect_err(|e| error!("Cannot listen for stop signals: {e}"))?;
    let address = format!("{}:{}", settings.interface, settings.http_port);
    let listener =
        TcpListener::bind(&address).inspect_err(|e| error!("Cannot listen on {address}: {e}"))?;
    info!("Listening on: {address}");

    let artwork = ArtworkStore::new(settings.config_home.join("artwork"));
    // A specific address, or all IPv4 addresses. `::` also takes IPv6.
    let artwork_ip = settings
        .interface_ip()
        .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    let artwork_address = SocketAddr::new(artwork_ip, artwork_port);
    let artwork_listener = tokio::net::TcpListener::bind(artwork_address)
        .await
        .inspect_err(|e| error!("Cannot listen for artwork on {artwork_address}: {e}"))?;
    let artwork_address = artwork_listener
        .local_addr()
        .inspect_err(|e| error!("Cannot read the artwork address: {e}"))?;
    info!("Artwork on port: {}", artwork_address.port());
    tokio::spawn(artwork::serve(artwork_listener, artwork.clone()));
    let heartbeat = web::Data::new(settings.heartbeat);
    let authentication = web::Data::new(server::Authentication::new(&driver_metadata));
    let api_port = settings.http_port;
    let controller = web::Data::new(
        Controller::new(
            settings,
            driver_settings,
            driver_metadata.clone(),
            artwork,
            artwork_address,
        )
        .start(),
    );
    let shutdown = Shutdown::default();
    let connections = web::Data::new(shutdown.clone());

    let http_server = HttpServer::new(move || {
        App::new()
            .app_data(heartbeat.clone())
            .app_data(authentication.clone())
            .app_data(controller.clone())
            .app_data(connections.clone())
            .service(server::ws_index)
    })
    .workers(1)
    // `run_until_signal` stops the server.
    .disable_signals()
    .shutdown_timeout(SERVER_STOP_TIMEOUT.as_secs())
    .listen(listener)
    .inspect_err(|e| error!("Cannot start the server on {address}: {e}"))?;

    if !bool_from_env(ENV_DISABLE_MDNS_PUBLISH) {
        publish_mdns(api_port, driver_metadata);
    }

    let result = run_until_signal(http_server.run(), signals, shutdown)
        .await
        .inspect_err(|e| error!("Server error: {e}"));
    info!("Stopped");
    result
}

/// Longest wait for the Remote connections to close when the driver stops.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
/// Longest wait for the server to end its connections after the Remote connections are closed.
/// The server checks once each second.
const SERVER_STOP_TIMEOUT: Duration = Duration::from_secs(3);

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

/// Run the server until it ends or a signal comes. At the first signal: close each Remote
/// connection with the close code 1001, waiting up to [`CLOSE_TIMEOUT`], then stop the server.
/// The server lets its connections end for up to [`SERVER_STOP_TIMEOUT`]. A second signal ends
/// the wait at once.
async fn run_until_signal(
    server: Server,
    mut signals: StopSignals,
    shutdown: Shutdown,
) -> io::Result<()> {
    let handle = server.handle();
    tokio::pin!(server);
    let signal = tokio::select! {
        result = &mut server => return result,
        signal = signals.recv() => signal,
    };
    info!("{signal} received, stopping");
    let stop = async {
        if !shutdown.close_connections(CLOSE_TIMEOUT).await {
            warn!(
                "Remote connections still open after {} s",
                CLOSE_TIMEOUT.as_secs()
            );
        }
        // The server handles the stop only while it is polled.
        let ((), result) = tokio::join!(handle.stop(true), &mut server);
        result
    };
    tokio::select! {
        result = stop => result,
        signal = signals.recv() => {
            warn!("{signal} received again, stopping at once");
            Ok(())
        }
    }
}

/// Advertise the integration driver with mDNS.
fn publish_mdns(api_port: u16, drv_metadata: IntegrationDriverUpdate) {
    let Some(driver_id) = drv_metadata.driver_id else {
        error!("driver_id missing in driver metadata, mDNS service not published");
        return;
    };
    let txt = vec![
        format!(
            "name={}",
            text_from_language_map(drv_metadata.name.as_ref(), "en").unwrap_or("Apple TV")
        ),
        format!(
            "developer={}",
            drv_metadata
                .developer
                .and_then(|d| d.name)
                .unwrap_or_default()
        ),
        "ws_path=/".into(),
        format!("pwd={}", drv_metadata.pwd_protected.unwrap_or_default()),
        format!("ver={APP_VERSION}"),
    ];
    if let Err(e) = publish_service(driver_id, "uc-integration", "tcp", api_port, txt) {
        error!("Error publishing mDNS service: {e}");
    }
}
