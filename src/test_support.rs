// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! The wait helpers of the tests, see [`WAIT_LIMIT`].

use std::fmt::Debug;
use std::time::{Duration, Instant};

/// Time limit of the wait-until loops of the tests: [`until`], [`until_with`], [`until_async`]
/// and [`until_async_within`]. Also for `timeout(WAIT_LIMIT, ..)` and
/// `set_read_timeout(Some(WAIT_LIMIT))` where no loop is needed, and as a `Duration` limit in real
/// time given to the code under test that the test does not expect it to reach. A loaded CI
/// machine with coverage can be many times slower than a local run. A deadline, a limit in paused
/// time and any other limit in a `timeout`, a read timeout or an `elapsed() >` check outside an
/// `assert` (a limit that the test checks, a time given to the code under test, or a limit of a
/// fake) has its own value and a `// Own limit: <reason>` comment, see `wait_limit_tests.rs`. A
/// time check in an `assert` needs no comment.
///
/// The helpers measure this limit in real time, so they also end with paused tokio time. With
/// paused time, each poll moves the clock by [`POLL`], so timers of the code under test can fire
/// during the wait. So with paused time, only [`until_async_within`] may move the clock: it fails
/// when the state comes later than a bound below each timer that can give the same state. The
/// other helpers fail when paused time moved faster than real time in the wait. This check
/// misses a wrong use when a poll takes more than [`POLL`] of real time.
pub const WAIT_LIMIT: Duration = Duration::from_secs(15);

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
pub async fn until(what: &str, mut cond: impl FnMut() -> bool) {
    let start = Start::now();
    loop {
        let ok = cond();
        start.check_clock(what, None);
        if ok {
            return;
        }
        assert!(start.in_limit(), "timed out waiting for {what}");
        // Poll step: the wait checks its condition again after this time.
        tokio::time::sleep(POLL).await;
    }
}

/// Like [`until`]. At the time limit, the message also has the text from `detail`, for example
/// what the test saw.
pub async fn until_with(what: &str, mut cond: impl FnMut() -> bool, detail: impl Fn() -> String) {
    let start = Start::now();
    loop {
        let ok = cond();
        start.check_clock(what, None);
        if ok {
            return;
        }
        assert!(
            start.in_limit(),
            "timed out waiting for {what}: {}",
            detail()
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
