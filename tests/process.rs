// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Starts the built driver as a process and checks its start, one request of a Remote and its
//! stop at SIGTERM. The other tests build the driver inside the test process and do not run
//! `main`.
//!
//! The driver gets an empty configuration folder, so it has no Apple TV and opens no connection
//! to the network. It listens on the loopback address only and does not announce itself with
//! mDNS.

#![cfg(unix)]

use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};
use tokio::time::{sleep, timeout};
use ucr_integration_testing::TestRemote;

/// The limit of each wait of this test: the value of `WAIT_LIMIT` in `src/test_support.rs`,
/// which a test outside the crate cannot use.
const WAIT_LIMIT: Duration = Duration::from_secs(15);

/// The time between two checks of a wait.
const POLL: Duration = Duration::from_millis(50);

/// The driver process and its configuration folder. The drop ends a process that still runs
/// and removes the folder, also when the test fails.
struct Driver {
    child: Child,
    dir: PathBuf,
}

impl Driver {
    /// Start the driver with an empty configuration folder, on `port` of the loopback address
    /// and without the mDNS announcement.
    fn start(port: u16) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "uc-intg-appletv-process-test-{}",
            std::process::id()
        ));
        // A folder of an earlier run that was killed can hold a configuration.
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("make the configuration folder");
        let child = Command::new(env!("CARGO_BIN_EXE_uc-intg-appletv"))
            .env("UC_CONFIG_HOME", &dir)
            .env("UC_INTEGRATION_INTERFACE", "127.0.0.1")
            .env("UC_INTEGRATION_HTTP_PORT", port.to_string())
            .env("UC_DISABLE_MDNS_PUBLISH", "true")
            // Settings of the caller must not change where the driver writes and who may
            // connect.
            .env_remove("UC_DATA_HOME")
            .env_remove("UC_INTEGRATION_WEBSOCKET_TOKEN")
            // A value that is not valid stops the driver at its start.
            .env_remove("UC_ARTWORK_CACHE_SIZE_MB")
            .env_remove("UC_ARTWORK_BASE_URL")
            // The driver writes nothing into the folder of the caller.
            .current_dir(&dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .spawn();
        match child {
            Ok(child) => Self { child, dir },
            Err(e) => {
                let _ = std::fs::remove_dir_all(&dir);
                panic!("start the driver: {e}");
            }
        }
    }

    /// The exit status, if the driver has ended.
    fn ended(&mut self) -> Option<ExitStatus> {
        self.child.try_wait().expect("read the driver status")
    }

    /// Send SIGTERM to the driver.
    fn terminate(&self) {
        let status = Command::new("kill")
            .args(["-TERM", &self.child.id().to_string()])
            .status()
            .expect("run kill");
        assert!(status.success(), "kill -TERM: {status}");
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        // An error says that the driver has ended.
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A port of the loopback address that was free at the call.
fn free_port() -> u16 {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .and_then(|listener| listener.local_addr())
        .expect("find a free port")
        .port()
}

#[tokio::test]
async fn the_driver_process_starts_answers_a_remote_and_stops_at_sigterm() {
    let port = free_port();
    let mut driver = Driver::start(port);
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));

    // The driver listens a moment after its start.
    let end = Instant::now() + WAIT_LIMIT;
    let mut remote = loop {
        // The limit of the builder is for messages only: the connect gets its own.
        let connect = TestRemote::builder(addr).timeout(WAIT_LIMIT).connect();
        match timeout(WAIT_LIMIT, connect)
            .await
            .map_err(|e| e.to_string())
            .and_then(|connected| connected.map_err(|e| e.to_string()))
        {
            Ok(remote) => break remote,
            Err(e) => {
                let ended = driver.ended();
                assert!(ended.is_none(), "the driver ended at its start: {ended:?}");
                assert!(Instant::now() < end, "no connection to the driver: {e}");
                // Poll step: the driver does not listen yet.
                sleep(POLL).await;
            }
        }
    };

    let version = remote
        .request("get_driver_version", None)
        .await
        .expect("the driver answers");
    assert_eq!(200, version["code"], "{version}");
    assert_eq!("driver_version", version["msg"], "{version}");
    // With an open connection, the driver waits up to 5 s for its close before it ends.
    timeout(WAIT_LIMIT, remote.close())
        .await
        .expect("the connection closes");

    driver.terminate();
    let end = Instant::now() + WAIT_LIMIT;
    let status = loop {
        if let Some(status) = driver.ended() {
            break status;
        }
        assert!(Instant::now() < end, "the driver did not end after SIGTERM");
        // Poll step: the driver still stops.
        sleep(POLL).await;
    };
    assert_eq!(Some(0), status.code(), "{status}");
}
