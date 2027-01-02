// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! The wait helpers of the tests, see [`WAIT_LIMIT`], [`TestDriver`], a driver of
//! `ucr-integration` for tests that talk to it as a Remote, and small helpers that several test
//! modules share.

use crate::configuration;
use serde_json::json;
use std::cell::RefCell;
use std::fmt::Debug;
use std::net::SocketAddr;
use std::sync::Once;
use std::time::{Duration, Instant};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use ucr_integration::artwork::{Artwork, ArtworkConfig, ArtworkSource, ArtworkStore};
use ucr_integration::entity::{CommandError, EntityHandle, EntityKind};
use ucr_integration::setup::SetupScript;
use ucr_integration::{IntegrationBuilder, IntegrationHandle};
use ucr_integration_testing::TestRemote;

/// Time limit of the wait-until loops of the tests: [`until`], [`until_with`], [`until_async`]
/// and [`until_async_within`]. Also for `timeout(WAIT_LIMIT, ..)` and
/// `set_read_timeout(Some(WAIT_LIMIT))` where no loop is needed, for each wait for a message of the
/// test Remote of [`TestDriver::remote`], and as a `Duration` limit in real time given to the
/// code under test that the test does not expect it to reach. A loaded CI machine with coverage
/// can be many times slower than a local run. A deadline, a limit in paused time and any other
/// limit in a `timeout`, a read timeout or an `elapsed() >` check outside an `assert` (a limit that
/// the test checks, a time given to the code under test, or a limit of a fake) has its own value
/// and a `// Own limit: <reason>` comment, see `wait_limit_tests.rs`. A time check in an `assert`
/// needs no comment.
///
/// The helpers measure this limit in real time, so they also end with paused tokio time. With
/// paused time, each poll moves the clock by [`POLL`], so timers of the code under test can fire
/// during the wait. So with paused time, only [`until_async_within`] may move the clock: it fails
/// when the state comes later than a bound below each timer that can give the same state. The
/// other helpers fail when paused time moved faster than real time in the wait. This check
/// misses a wrong use when a poll takes more than [`POLL`] of real time.
pub const WAIT_LIMIT: Duration = Duration::from_secs(15);

/// Limit for an answer that must come at once, without a wait for a device: a test checks it in
/// an `assert`. A fake device that the code waits for never answers, so that wait ends only at
/// [`WAIT_LIMIT`].
pub const AT_ONCE: Duration = Duration::from_secs(5);

/// A PNG image of 1 x 1 pixel.
pub const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR\x00\x00\x00\x01\x00\x00\x00\x01\x08\x02\x00\x00\x00\
    \x90\x77\x53\xde\x00\x00\x00\x0cIDAT\x78\xda\x63\xf8\xcf\xc0\x00\x00\x03\x01\x01\x00\xf7\x03\x41\x43\
    \x00\x00\x00\x00IEND\xae\x42\x60\x82";

/// An artwork store that keeps its images in memory: the store of a handle without a running
/// driver. Each call gives a new store.
pub fn artwork_store() -> ArtworkStore {
    SetupScript::new().context().integration().artwork()
}

/// The artwork of [`PNG`] with the key `key`, from a new [`artwork_store`]. Two keys give two
/// values that are not equal.
pub async fn artwork(key: &str) -> Artwork {
    let source = ArtworkSource::from(PNG).with_key(key);
    artwork_store().load(source).await.expect("a PNG image")
}

thread_local! {
    /// The log lines that [`keep_logs`] keeps for the current thread. `None`: not kept.
    static LOG_LINES: RefCell<Option<Vec<(log::Level, String)>>> = const { RefCell::new(None) };
}

/// The logger of the test process: it keeps the lines of the threads that called
/// [`keep_logs`], and drops the others.
struct KeptLogs;

impl log::Log for KeptLogs {
    fn enabled(&self, _: &log::Metadata<'_>) -> bool {
        LOG_LINES.with_borrow(Option::is_some)
    }

    fn log(&self, record: &log::Record<'_>) {
        LOG_LINES.with_borrow_mut(|lines| {
            if let Some(lines) = lines {
                lines.push((record.level(), record.args().to_string()));
            }
        });
    }

    fn flush(&self) {}
}

/// Keep the lines that the driver logs with `log` at info level and above on the current thread
/// from now on, for [`take_logs`]. For a test on a runtime with one thread: the code under test
/// must log on the thread of the test.
pub fn keep_logs() {
    static LOGGER: Once = Once::new();
    LOGGER.call_once(|| {
        log::set_logger(&KeptLogs).expect("no other logger in the tests");
        log::set_max_level(log::LevelFilter::Info);
    });
    LOG_LINES.set(Some(Vec::new()));
}

/// The lines that the current thread logged since [`keep_logs`] or the last call, with their
/// levels.
pub fn take_logs() -> Vec<(log::Level, String)> {
    LOG_LINES.with_borrow_mut(|lines| lines.as_mut().map_or_default(std::mem::take))
}

/// A layer of `tracing` that keeps each event and each new span with its target and fields, as
/// one line of text, for a test that checks what the crates trace.
pub struct KeepEvents(pub std::sync::Arc<std::sync::Mutex<Vec<String>>>);

/// Writes each field as ` name=value`.
struct Fields<'a>(&'a mut String);

impl tracing::field::Visit for Fields<'_> {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn Debug) {
        use std::fmt::Write as _;
        let _ = write!(self.0, " {}={value:?}", field.name());
    }
}

impl KeepEvents {
    fn push(&self, line: String) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(line);
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for KeepEvents {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        let mut line = event.metadata().target().to_owned();
        event.record(&mut Fields(&mut line));
        self.push(line);
    }

    fn on_new_span(
        &self,
        attrs: &tracing::span::Attributes<'_>,
        _: &tracing::span::Id,
        _: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let mut line = attrs.metadata().target().to_owned();
        attrs.record(&mut Fields(&mut line));
        self.push(line);
    }
}

/// A command handler that accepts each command.
pub async fn accept<K: EntityKind>(_: EntityHandle<K>, _: K::Command) -> Result<(), CommandError> {
    Ok(())
}

/// Subscribes `remote` to the events of the entities `ids`. Fails the test when the driver
/// refuses it.
pub async fn subscribe(remote: &mut TestRemote, ids: &[&str]) {
    let answer = remote
        .request("subscribe_events", Some(json!({ "entity_ids": ids })))
        .await
        .expect("an answer");
    assert_eq!(200, answer["code"], "{answer}");
}

/// How often the wait helpers check their condition.
const POLL: Duration = Duration::from_millis(20);

/// The start of a wait, in real time and in tokio time.
struct Start {
    real: Instant,
    tokio: tokio::time::Instant,
}

impl Start {
    fn now() -> Self {
        Self {
            real: Instant::now(),
            tokio: tokio::time::Instant::now(),
        }
    }

    /// Whether the wait is still in [`WAIT_LIMIT`].
    fn in_limit(&self) -> bool {
        self.real.elapsed() < WAIT_LIMIT
    }

    /// Fails the test when the tokio time of the wait reached `within`. Without `within`, fails
    /// when tokio time is ahead of real time: paused time moved in the wait. The real start is
    /// taken first and read last, so without paused time the check holds.
    fn check_clock(&self, what: &str, within: Option<Duration>) {
        let moved = self.tokio.elapsed();
        match within {
            Some(within) => assert!(
                moved < within,
                "waited {moved:?} for {what}, the bound is {within:?}"
            ),
            None => assert!(
                // 1 ms for the rounding of the clocks.
                moved <= self.real.elapsed() + Duration::from_millis(1),
                "paused time moved {moved:?} in the wait for {what}: use until_async_within with \
                 a bound below each timer that can give the same state"
            ),
        }
    }
}

/// Wait until `cond` is true. Fails the test after [`WAIT_LIMIT`] with
/// "timed out waiting for {what}".
pub async fn until(what: &str, cond: impl FnMut() -> bool) {
    poll(what, cond, None::<fn() -> String>).await;
}

/// Like [`until`]. At the time limit, the message also has the text from `detail`, for example
/// what the test saw.
pub async fn until_with(what: &str, cond: impl FnMut() -> bool, detail: impl Fn() -> String) {
    poll(what, cond, Some(detail)).await;
}

/// The loop of [`until`] and [`until_with`].
async fn poll(what: &str, mut cond: impl FnMut() -> bool, detail: Option<impl Fn() -> String>) {
    let start = Start::now();
    loop {
        let ok = cond();
        start.check_clock(what, None);
        if ok {
            return;
        }
        assert!(
            start.in_limit(),
            "timed out waiting for {what}{}",
            detail
                .as_ref()
                .map_or_else(String::new, |detail| format!(": {}", detail()))
        );
        // Poll step: the wait checks its condition again after this time.
        tokio::time::sleep(POLL).await;
    }
}

/// Wait until `done` is true for the value from `read`, for a value that needs `.await`, for
/// example the answer of an actor. Returns that value. Fails the test after [`WAIT_LIMIT`]; the
/// message has the last value. A `read` that does not end is not stopped.
pub async fn until_async<T: Debug>(
    what: &str,
    read: impl AsyncFnMut() -> T,
    done: impl FnMut(&T) -> bool,
) -> T {
    wait(what, None, read, done).await
}

/// Like [`until_async`], for paused tokio time. Also fails when the tokio time of the wait
/// reaches `within`. Panics without paused time.
pub async fn until_async_within<T: Debug>(
    what: &str,
    within: Duration,
    read: impl AsyncFnMut() -> T,
    done: impl FnMut(&T) -> bool,
) -> T {
    // Panics without paused time. With paused time, it does not move the clock.
    tokio::time::advance(Duration::ZERO).await;
    wait(what, Some(within), read, done).await
}

/// The loop of [`until_async`] and [`until_async_within`].
async fn wait<T: Debug>(
    what: &str,
    within: Option<Duration>,
    mut read: impl AsyncFnMut() -> T,
    mut done: impl FnMut(&T) -> bool,
) -> T {
    let start = Start::now();
    loop {
        let value = read().await;
        start.check_clock(what, within);
        if done(&value) {
            return value;
        }
        assert!(
            start.in_limit(),
            "timed out waiting for {what}, last value: {value:?}"
        );
        // Poll step: the wait checks its condition again after this time.
        tokio::time::sleep(POLL).await;
    }
}

/// A driver of `ucr-integration` that runs in the background on a free local port, with the
/// metadata of `resources/driver.json`. It is not advertised with mDNS.
///
/// Tests with it run in real time: the waits of the test Remote and of the library use tokio
/// time, so with paused time they can end while real socket IO is still under way.
pub struct TestDriver {
    addr: SocketAddr,
    handle: IntegrationHandle,
    stop: oneshot::Sender<()>,
    run: JoinHandle<Result<(), ucr_integration::Error>>,
}

impl TestDriver {
    /// Starts the driver with the default settings of [`Self::start_with`].
    pub async fn start() -> Self {
        Self::start_with(|builder| builder).await
    }

    /// Starts the driver. `configure` sets a setup flow or other settings of the builder.
    ///
    /// A setup has no time limit, and `configure` can set one. A valid `UC_SETUP_TIMEOUT`
    /// overrides it, so a test run must not set it. Each wait of the Remote ends after
    /// [`WAIT_LIMIT`].
    ///
    /// The library reads its environment variables at the start: an invalid
    /// `UC_INTEGRATION_HTTP_PORT` or `UC_INTEGRATION_INTERFACE` makes the start fail, and a valid
    /// `UC_API_MSG_TRACING` is used. A `UC_INTEGRATION_WEBSOCKET_TOKEN` makes the test Remotes fail
    /// to connect, so a test run must not set it.
    pub async fn start_with(
        configure: impl FnOnce(IntegrationBuilder) -> IntegrationBuilder,
    ) -> Self {
        let metadata = configuration::driver_metadata().expect("valid driver.json");
        let builder = configuration::builder(metadata)
            .listen(([127, 0, 0, 1], 0))
            .mdns(false)
            // No image files of a test in the data directory.
            .artwork(ArtworkConfig::new().cache_size_mb(0))
            .setup_timeout(Duration::ZERO);
        let integration = configure(builder).bind().await.expect("bind the driver");
        let addr = integration.local_addr();
        let handle = integration.handle();
        let (stop, stopped) = oneshot::channel::<()>();
        let run = tokio::spawn(integration.run_until(async {
            let _ = stopped.await;
        }));
        Self {
            addr,
            handle,
            stop,
            run,
        }
    }

    /// The handle of the driver, to add devices and entities.
    pub const fn handle(&self) -> &IntegrationHandle {
        &self.handle
    }

    /// A Remote that is connected and authenticated. Each of its waits for a message ends after
    /// [`WAIT_LIMIT`]. Only this helper builds a [`TestRemote`], see `wait_limit_tests.rs`.
    pub async fn remote(&self) -> TestRemote {
        TestRemote::builder(self.addr)
            .timeout(WAIT_LIMIT)
            .connect()
            .await
            .expect("connect to the driver")
    }

    /// Stops the driver and returns the result of its run. Close the Remotes first: the driver
    /// waits up to 5 s for a Remote that is still connected.
    pub async fn stop(self) -> Result<(), ucr_integration::Error> {
        let _ = self.stop.send(());
        tokio::time::timeout(WAIT_LIMIT, self.run)
            .await
            .expect("the driver stops in time")
            .expect("the driver does not panic")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    #[should_panic(expected = "paused time moved")]
    async fn until_fails_when_paused_time_moves() {
        let mut polls = 0;
        until("the second poll", || {
            polls += 1;
            polls > 1
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn until_ends_at_once_with_paused_time() {
        until("a true condition", || true).await;
    }

    #[tokio::test(start_paused = true)]
    async fn until_async_within_moves_paused_time() {
        // Own limit: the time that the test checks.
        let end = tokio::time::Instant::now() + POLL * 3;
        let at = until_async_within(
            "the fourth poll",
            POLL * 4,
            async || tokio::time::Instant::now(),
            |&now| now >= end,
        )
        .await;
        assert_eq!(end, at);
    }

    #[tokio::test(start_paused = true)]
    #[should_panic(expected = "the bound is")]
    async fn until_async_within_fails_at_the_bound() {
        until_async_within("a false condition", POLL * 2, async || (), |()| false).await;
    }

    #[tokio::test]
    #[should_panic(expected = "time is not frozen")]
    async fn until_async_within_needs_paused_time() {
        until_async_within("a true condition", POLL, async || (), |()| true).await;
    }

    #[tokio::test]
    async fn until_async_runs_in_real_time() {
        let mut polls = 0;
        let value = until_async(
            "the third poll",
            async || {
                polls += 1;
                polls
            },
            |&polls| polls == 3,
        )
        .await;
        assert_eq!(3, value);
    }
}
