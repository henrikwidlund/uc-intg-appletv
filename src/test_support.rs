// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! The wait helpers of the tests, see [`WAIT_LIMIT`], and [`TestDriver`], a driver of
//! `ucr-integration` for tests that talk to it as a Remote.

use crate::configuration;
use crate::startup::APP_VERSION;
use std::fmt::Debug;
use std::net::SocketAddr;
use std::time::{Duration, Instant};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use ucr_integration::{Integration, IntegrationBuilder, IntegrationHandle};
use ucr_integration_testing::RemoteSimulator;

/// Time limit of the wait-until loops of the tests: [`until`], [`until_with`], [`until_async`]
/// and [`until_async_within`]. Also for `timeout(WAIT_LIMIT, ..)` and
/// `set_read_timeout(Some(WAIT_LIMIT))` where no loop is needed, for each wait for a message of the
/// Remote simulator of [`TestDriver::remote`], and as a `Duration` limit in real time given to the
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
/// Tests with it run in real time: the waits of the Remote simulator and of the library use tokio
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
    /// A setup has no time limit, so that a valid `UC_SETUP_TIMEOUT` does not change a test; each
    /// wait of the Remote ends after [`WAIT_LIMIT`]. `configure` can set a limit.
    ///
    /// The library reads its environment variables at the start: an invalid
    /// `UC_INTEGRATION_HTTP_PORT`, `UC_INTEGRATION_INTERFACE` or `UC_SETUP_TIMEOUT` makes the start
    /// fail, and a valid `UC_API_MSG_TRACING` is used.
    pub async fn start_with(
        configure: impl FnOnce(IntegrationBuilder) -> IntegrationBuilder,
    ) -> Self {
        let metadata = configuration::driver_metadata().expect("valid driver.json");
        let builder = Integration::builder(metadata)
            .listen(([127, 0, 0, 1], 0))
            .mdns(false)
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
    /// [`WAIT_LIMIT`]. Only this helper builds a [`RemoteSimulator`], see `wait_limit_tests.rs`.
    pub async fn remote(&self) -> RemoteSimulator {
        RemoteSimulator::builder(self.addr)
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

    /// `bind` takes our `driver.json`, and the Remote gets it.
    #[tokio::test]
    async fn test_driver_answers_with_the_driver_metadata() {
        let driver = TestDriver::start().await;
        let mut remote = driver.remote().await;
        let answer = remote
            .request("get_driver_version", None)
            .await
            .expect("an answer");
        assert_eq!(200, answer["code"]);
        assert_eq!("Apple TV (Rust)", answer["msg_data"]["name"]);
        assert_eq!(APP_VERSION, answer["msg_data"]["version"]["driver"]);
        remote.close().await;
        driver.stop().await.expect("a clean stop");
    }

    /// A stop closes each Remote connection with the close code 1001 (going away).
    #[tokio::test]
    async fn stop_closes_the_remotes_with_1001() {
        let driver = TestDriver::start().await;
        let mut remote = driver.remote().await;
        let (stopped, close) = tokio::join!(driver.stop(), remote.expect_close());
        stopped.expect("a clean stop");
        assert_eq!(Some(1001), close.expect("a close"));
    }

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
