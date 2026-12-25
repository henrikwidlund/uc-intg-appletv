// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! The driver as a child process. It listens on one address, 127.0.0.1 unless
//! [`Driver::with_interface`] sets another, and does not publish itself with mDNS.
//!
//! On unix the child has its own process group, so Ctrl-C, Ctrl-\ and a closed terminal go only
//! to this tool. The tool must stop the child on every path: [`Driver::stop`] before a process
//! exit, and the kill when the [`Driver`] is dropped, also when a panic unwinds. The tool takes
//! SIGINT, SIGTERM, SIGHUP and SIGQUIT and stops the child. A signal that it cannot take, for
//! example SIGKILL, leaves the child running.

pub mod log;

use crate::Fail;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio::process::{Child, Command};
use tokio::time::sleep;

/// A byte position in the driver log. Outside the driver module, only [`Driver::log_len`] and
/// [`Driver::log_start`] make one, so a line index cannot be used as a mark.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct LogMark(u64);

impl LogMark {
    /// The start of the log.
    const START: Self = Self(0);

    /// A mark at byte `at`.
    #[cfg(test)]
    pub const fn at(at: u64) -> Self {
        Self(at)
    }
}

/// Whether the driver gets [`log_filter`] as `RUST_LOG`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RustLog {
    Set,
    /// The log level of the setup, or else info, is used.
    Unset,
}

pub struct Driver {
    bin: PathBuf,
    pub dir: PathBuf,
    pub port: u16,
    /// The address that the driver listens on.
    pub interface: IpAddr,
    /// Only the [`log`] module reads this file.
    log: PathBuf,
    child: Option<Child>,
    /// Log size when the driver was last started.
    log_start: LogMark,
}

impl Driver {
    pub fn new(bin: &Path, dir: &Path, port: u16) -> Self {
        Self {
            bin: bin.to_owned(),
            dir: dir.to_owned(),
            port,
            interface: IpAddr::V4(Ipv4Addr::LOCALHOST),
            log: dir.join("driver.log"),
            child: None,
            log_start: LogMark::START,
        }
    }

    /// The driver listens on `interface` instead of 127.0.0.1.
    pub const fn with_interface(mut self, interface: IpAddr) -> Self {
        self.interface = interface;
        self
    }

    /// The address and port of the driver.
    pub const fn addr(&self) -> SocketAddr {
        SocketAddr::new(self.interface, self.port)
    }

    /// Start the driver with [`log_filter`] as `RUST_LOG`.
    pub async fn start(&mut self) -> Result<(), Fail> {
        self.launch(RustLog::Set).await
    }

    /// Start the driver, with or without [`log_filter`] as `RUST_LOG`.
    pub async fn launch(&mut self, rust_log: RustLog) -> Result<(), Fail> {
        self.stop().await;
        // Another process on the port would look like a started driver.
        check_port_free(self.addr()).await?;
        // The child process needs a file of the standard library.
        let log = tokio::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log)
            .await?
            .into_std()
            .await;
        self.log_start = self.log_len();
        let child = self
            .command(rust_log)
            .stdout(log.try_clone()?)
            .stderr(log)
            .spawn()
            .map_err(|e| Fail::new(format!("cannot start {}: {e}", self.bin.display())))?;
        self.child = Some(child);
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            // The process check comes first: a port that answers counts only while the driver runs.
            if let Some(status) = self
                .child
                .as_mut()
                .and_then(|c| c.try_wait().ok().flatten())
            {
                return Err(Fail::new(format!("the driver ended at start: {status}")));
            }
            if listens(self.addr()).await {
                return Ok(());
            }
            if Instant::now() > deadline {
                return Err(Fail::new("the driver does not listen after 10 s"));
            }
            sleep(Duration::from_millis(50)).await;
        }
    }

    /// The command that starts the driver, without its output. The child gets the environment
    /// of the tool, but not `UC_LOG_LEVEL`. It has no input, is killed when it is dropped and, on
    /// unix, has its own process group.
    fn command(&self, rust_log: RustLog) -> Command {
        let mut command = Command::new(&self.bin);
        command
            .env("UC_CONFIG_HOME", &self.dir)
            // The checks read the cache files of the driver in this folder.
            .env("UC_DATA_HOME", &self.dir)
            .env("UC_INTEGRATION_INTERFACE", self.interface.to_string())
            .env("UC_INTEGRATION_HTTP_PORT", self.port.to_string())
            .env("UC_DISABLE_MDNS_PUBLISH", "true")
            // The checks set the log level through the setup and `RUST_LOG` only.
            .env_remove("UC_LOG_LEVEL");
        match rust_log {
            RustLog::Set => command.env(
                "RUST_LOG",
                log_filter(std::env::var("RUST_LOG").ok().as_deref()),
            ),
            RustLog::Unset => command.env_remove("RUST_LOG"),
        };
        command.stdin(Stdio::null()).kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        command
    }

    /// Stop the driver process and wait until it ended. Does nothing without one. On unix the
    /// driver gets SIGTERM and [`SOFT_STOP`] to end by itself. A driver that still runs is
    /// killed. Returns the exit status of a driver that ended by itself after SIGTERM.
    pub async fn stop(&mut self) -> Option<ExitStatus> {
        // The child stays in `self.child` until the stop is done: if this future is dropped
        // while it waits, the next `stop` waits for the end of the same process.
        let child = self.child.as_mut()?;
        let soft = soft_stop(child).await;
        if soft.is_none() {
            let _ = child.kill().await;
        }
        self.child = None;
        soft
    }

    /// Stop the driver process with SIGSTOP, as the Remote stops a driver in its standby. It reads
    /// nothing until [`Self::resume`]. Returns whether the signal was sent; never on other systems
    /// than unix.
    pub async fn pause(&self) -> bool {
        #[cfg(unix)]
        if let Some(child) = &self.child {
            return signal(child, "-STOP").await;
        }
        false
    }

    /// Start the driver process again after [`Self::pause`]. Returns whether the signal was sent.
    pub async fn resume(&self) -> bool {
        #[cfg(unix)]
        if let Some(child) = &self.child {
            return signal(child, "-CONT").await;
        }
        false
    }

    pub fn alive(&mut self) -> bool {
        self.child
            .as_mut()
            .is_some_and(|c| c.try_wait().ok().flatten().is_none())
    }

    pub fn config_file(&self) -> PathBuf {
        self.dir.join("config.json")
    }

    /// Log size when the driver was last started: a mark for [`log::driver_log`].
    pub const fn log_start(&self) -> LogMark {
        self.log_start
    }

    /// Current size of the log: a mark for [`log::driver_log`].
    pub fn log_len(&self) -> LogMark {
        LogMark(std::fs::metadata(&self.log).map_or(0, |m| m.len()))
    }

    /// The path of the log file, to show to the user.
    pub fn log_display(&self) -> std::path::Display<'_> {
        self.log.display()
    }

    /// Add `text` to the end of the log.
    #[cfg(test)]
    pub fn append_test_log(&self, text: &str) {
        use std::io::Write;
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log)
            .and_then(|mut f| f.write_all(text.as_bytes()))
            .expect("write the test log");
    }
}

/// Longest wait for the driver to end after SIGTERM. The driver needs up to 5 s.
#[cfg(unix)]
const SOFT_STOP: Duration = Duration::from_secs(6);

/// Send SIGTERM to `child` with the `kill` command and wait up to [`SOFT_STOP`] for its end.
/// SIGCONT follows, so a driver that [`Driver::pause`] stopped can end. Returns its exit status,
/// or `None` if it still runs or the signal was not sent.
#[cfg(unix)]
async fn soft_stop(child: &mut Child) -> Option<ExitStatus> {
    if !signal(child, "-TERM").await {
        return None;
    }
    signal(child, "-CONT").await;
    tokio::time::timeout(SOFT_STOP, child.wait())
        .await
        .ok()?
        .ok()
}

/// No SIGTERM on this system.
#[cfg(not(unix))]
async fn soft_stop(_child: &mut Child) -> Option<ExitStatus> {
    None
}

/// Send the signal `flag` of the `kill` command, for example `-TERM`, to `child`. Returns whether
/// it was sent.
#[cfg(unix)]
async fn signal(child: &Child, flag: &str) -> bool {
    // No id: the end of the process was read before.
    let Some(pid) = child.id() else {
        return false;
    };
    Command::new("kill")
        .args([flag, &pid.to_string()])
        .status()
        .await
        .is_ok_and(|s| s.success())
}

/// Log filter of the driver. Checks read its info and debug lines. `caller` is the `RUST_LOG`
/// of the caller. It is added after the default, for example `ratv::mrp=trace`. A level in it for
/// the same target, or a global level, replaces the one in the default.
fn log_filter(caller: Option<&str>) -> String {
    const DEFAULT: &str = "info,uc_intg_appletv=debug";
    match caller {
        Some(caller) if !caller.is_empty() => format!("{DEFAULT},{caller}"),
        _ => DEFAULT.to_owned(),
    }
}

/// True if a process listens on `addr`. A connect that the system gives the port of `addr` as
/// its own port connects to itself without a listener: that does not count.
async fn listens(addr: SocketAddr) -> bool {
    match TcpStream::connect(addr).await {
        Ok(stream) => stream
            .local_addr()
            .map_or(true, |local| local.port() != addr.port()),
        Err(_) => false,
    }
}

/// Fails if a process listens on `addr`.
pub async fn check_port_free(addr: SocketAddr) -> Result<(), Fail> {
    if listens(addr).await {
        return Err(Fail::new(format!(
            "port {} is used by another process. Stop it or use --port",
            addr.port()
        )));
    }
    Ok(())
}

/// Held by each test that opens a port or starts a process. A process that starts while another
/// test opens a socket can get a copy of the socket, and then the port stays in use after the
/// test closed it.
#[cfg(test)]
pub static TEST_SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_used_port_is_not_taken_for_a_started_driver() {
        let _serial = TEST_SERIAL.lock().await;
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind");
        let port = listener.local_addr().expect("address").port();
        let dir = std::env::temp_dir().join(format!("remote-sim-port-test-{}", std::process::id()));
        let mut driver = Driver::new(Path::new("none"), &dir, port);
        let error = driver.start().await.expect_err("port used");
        assert_eq!(
            format!("port {port} is used by another process. Stop it or use --port"),
            error.msg
        );
        assert!(driver.child.is_none(), "no driver started");
    }

    /// A port that was free a moment ago.
    async fn free_port() -> u16 {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind");
        listener.local_addr().expect("address").port()
    }

    #[tokio::test]
    async fn a_free_port_passes_and_a_missing_binary_fails() {
        let _serial = TEST_SERIAL.lock().await;
        let port = free_port().await;
        assert!(
            check_port_free(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
                .await
                .is_ok()
        );
        let dir = std::env::temp_dir().join(format!("remote-sim-bin-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("test folder");
        let bin = dir.join("missing-driver");
        let mut driver = Driver::new(&bin, &dir, port);
        let error = driver.launch(RustLog::Unset).await.expect_err("no binary");
        assert!(
            error
                .msg
                .starts_with(&format!("cannot start {}: ", bin.display())),
            "{}",
            error.msg
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The process group and the state of the process `pid` from `ps`. `None` if there is no such
    /// process.
    #[cfg(unix)]
    fn ps(pid: u32) -> Option<(String, String)> {
        let out = std::process::Command::new("ps")
            .args(["-o", "pgid=,stat=", "-p", &pid.to_string()])
            .output()
            .expect("ps");
        let text = String::from_utf8_lossy(&out.stdout);
        let mut words = text.split_whitespace();
        Some((words.next()?.to_owned(), words.next()?.to_owned()))
    }

    /// True if the process `pid` is gone, or ended and waits for its parent.
    #[cfg(unix)]
    fn ended(pid: u32) -> bool {
        ps(pid).is_none_or(|(_, state)| state.starts_with('Z'))
    }

    /// A child of the driver command of a program that runs until it is killed.
    #[cfg(unix)]
    fn endless_child(name: &str) -> (Driver, Child) {
        let dir = std::env::temp_dir().join(format!("remote-sim-{name}-{}", std::process::id()));
        let driver = Driver::new(Path::new("/usr/bin/yes"), &dir, 0);
        let child = driver
            .command(RustLog::Unset)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start yes");
        (driver, child)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_child_has_its_own_process_group_and_stop_ends_it() {
        let _serial = TEST_SERIAL.lock().await;
        let (mut driver, child) = endless_child("group-test");
        let pid = child.id().expect("pid");
        driver.child = Some(child);
        let (group, _) = ps(pid).expect("the child runs");
        let (own, _) = ps(std::process::id()).expect("this process");
        assert_eq!(pid.to_string(), group, "the child leads its own group");
        assert_ne!(own, group, "not the group of this process");
        assert!(driver.alive());
        driver.stop().await;
        assert!(driver.child.is_none());
        assert!(ps(pid).is_none(), "stop waits for the end of the child");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_dropped_driver_kills_the_child() {
        let _serial = TEST_SERIAL.lock().await;
        let (mut driver, child) = endless_child("drop-test");
        let pid = child.id().expect("pid");
        driver.child = Some(child);
        assert!(!ended(pid));
        drop(driver);
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ended(pid) {
            assert!(Instant::now() < deadline, "the child still runs");
            sleep(Duration::from_millis(20)).await;
        }
    }

    #[test]
    fn caller_filter_is_added_after_the_default() {
        let default = "info,uc_intg_appletv=debug";
        assert_eq!(default, log_filter(None));
        assert_eq!(default, log_filter(Some("")));
        assert_eq!(
            format!("{default},ratv::mrp=trace"),
            log_filter(Some("ratv::mrp=trace"))
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_driver_that_ends_at_start_fails() {
        let _serial = TEST_SERIAL.lock().await;
        let port = free_port().await;
        let dir = std::env::temp_dir().join(format!("remote-sim-end-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("test folder");
        let mut driver = Driver::new(Path::new("/usr/bin/true"), &dir, port);
        let error = driver.start().await.expect_err("ended");
        assert!(
            error.msg.starts_with("the driver ended at start: "),
            "{}",
            error.msg
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
