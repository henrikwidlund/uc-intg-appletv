// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Reconnect policy of the device actor: the count of failed attempts, the connect at once after
//! a Remote request during a connect, and the fast retries while the network is not ready.
//!
//! [`Reconnect`] has no IO and no timers, and it does not read the clock. The actor gives it
//! the time and the jitter sample, starts the connects and runs the reconnect timer. Each method
//! matches one path of the actor, see the methods.

use std::time::Duration;
use tokio::time::Instant;
use ucr_integration::supervisor::RetryPolicy;

/// Time between connects while the network is not ready, for example right after wake-up.
pub(super) const NETWORK_RETRY_INTERVAL: Duration = Duration::from_millis(50);
/// Longest time to retry fast while the network is not ready. Then the normal delay is used.
const NETWORK_RETRY_TIMEOUT: Duration = Duration::from_secs(3);
/// Longest wait between two connects of a row of failed attempts. Shorter than the library's
/// default, so that an Apple TV that is back is found again within a few seconds.
const RECONNECT_MAX_DELAY: Duration = Duration::from_secs(5);

/// The retry policy of the device: the library's default with [`RECONNECT_MAX_DELAY`] as the
/// longest delay.
pub(super) fn retry_policy() -> RetryPolicy {
    let policy = RetryPolicy::default();
    policy.with_backoff(policy.initial(), RECONNECT_MAX_DELAY)
}

/// What the actor does for the connection, as far as the reconnect policy needs it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Phase {
    /// No connect runs and the reconnect timer does not run.
    #[default]
    Idle,
    /// A connect runs. `at_once`: a Remote asked for the device while it runs, for example after
    /// it woke. If this connect fails, the next one starts at once with a reset count.
    Connecting { at_once: bool },
    /// The reconnect timer runs. `network`: it is the fast retry while the network is not ready,
    /// else the [`retry_policy`] delay after a failed attempt.
    Waiting { network: bool },
}

/// Reconnect policy of one device. See the [module](self).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Reconnect {
    phase: Phase,
    /// Number of reconnects scheduled since the last connect request or command that started a
    /// connect, Remote request during a connect, or connect at once (after a configuration change,
    /// timeouts or the loss of a stable connection). Sets the reconnect delay. A successful
    /// connect keeps it: a connection that is lost before it was stable counts as one more failed
    /// attempt.
    attempts: u32,
    /// End of the fast retries while the network is not ready. Set at the first network error
    /// after a reset, and cleared when a connect works. A connect request or a Remote request
    /// during a connect clears an ended window, so it opens again at the next network error.
    network_end: Option<Instant>,
}

impl Reconnect {
    /// A connect starts (`connect_now`).
    pub(super) const fn connect_started(&mut self) {
        self.phase = Phase::Connecting { at_once: false };
    }

    /// A Remote asked for the device (`start_connect_for_remote`). While a connect runs, the
    /// count starts again, a failed connect starts the next one at once, and an ended fast
    /// retry window opens again. Else nothing changes.
    pub(super) fn remote_asked(&mut self, now: Instant) {
        if let Phase::Connecting { at_once } = &mut self.phase {
            *at_once = true;
            self.attempts = 0;
            self.network_end = running_window(self.network_end, now);
        }
    }

    /// A connect is asked for while no connect runs and there is no connection
    /// (`start_connect`). An ended fast retry window opens again. A running one keeps its end,
    /// so key presses cannot extend it.
    pub(super) fn requested(&mut self, now: Instant) {
        self.network_end = running_window(self.network_end, now);
    }

    /// A new row of attempts starts (`connect_anew`): the count starts again.
    pub(super) const fn new_row(&mut self) {
        self.attempts = 0;
    }

    /// A connect worked (`on_connected`). The count stays.
    pub(super) const fn connected(&mut self) {
        self.network_end = None;
        self.phase = Phase::Idle;
    }

    /// A connect failed because the network is not ready (`network_retry`). Returns the time of
    /// the next connect, [`NETWORK_RETRY_INTERVAL`] from `now`, and the wait for it starts.
    /// The first call after a reset starts the window of [`NETWORK_RETRY_TIMEOUT`]. Returns
    /// `None` when the window is over: nothing changes, and the connect counts as failed, see
    /// [`Self::take_at_once`].
    pub(super) fn network_down(&mut self, now: Instant) -> Option<Instant> {
        if !retry_window_open(&mut self.network_end, now) {
            return None;
        }
        self.phase = Phase::Waiting { network: true };
        Some(now + NETWORK_RETRY_INTERVAL)
    }

    /// A connect failed for another reason than the pairing, and no fast retry follows
    /// (`connect_failed`). Returns `true` if a Remote asked for the device while it ran: the
    /// next connect starts at once.
    pub(super) const fn take_at_once(&mut self) -> bool {
        let at_once = matches!(self.phase, Phase::Connecting { at_once: true });
        self.phase = Phase::Idle;
        at_once
    }

    /// A connect failed, or a connection that was not stable was lost (`schedule_reconnect`).
    /// Counts the attempt and returns the time of the next connect: the [`retry_policy`] delay
    /// for the count, from `since`, and at least [`RetryPolicy::min_gap`] from `now`. `since` is
    /// the start of the connect that failed, or the end of the connection. `sample` is a random
    /// number in `0.0..1.0` for the jitter, see [`RetryPolicy::delay`].
    pub(super) fn backoff(&mut self, since: Instant, now: Instant, sample: f64) -> Instant {
        self.attempts = self.attempts.saturating_add(1);
        self.phase = Phase::Waiting { network: false };
        now + reconnect_wait(self.attempts, now.saturating_duration_since(since), sample)
    }

    /// The reconnect timer fired. Returns `true` for the fast retry while the network is not
    /// ready: the connect starts without more checks. Else the timer is the delay after a
    /// failed attempt.
    pub(super) const fn timer_fired(&mut self) -> bool {
        let network = matches!(self.phase, Phase::Waiting { network: true });
        self.phase = Phase::Idle;
        network
    }

    /// The connection closed (`close`). A running connect stops. The reconnect timer stays.
    pub(super) const fn connect_stopped(&mut self) {
        if let Phase::Connecting { .. } = self.phase {
            self.phase = Phase::Idle;
        }
    }

    /// The reconnect timer stopped (`stop_reconnect` and `cancel_timers`).
    pub(super) const fn wait_stopped(&mut self) {
        if let Phase::Waiting { .. } = self.phase {
            self.phase = Phase::Idle;
        }
    }

    /// The reconnect timer runs for the fast retry while the network is not ready.
    pub(super) const fn waits_network(&self) -> bool {
        matches!(self.phase, Phase::Waiting { network: true })
    }

    #[cfg(test)]
    pub(super) const fn attempts(&self) -> u32 {
        self.attempts
    }

    #[cfg(test)]
    pub(super) const fn set_attempts(&mut self, attempts: u32) {
        self.attempts = attempts;
    }

    /// A Remote asked for the device while the running connect ran.
    #[cfg(test)]
    pub(super) const fn at_once(&self) -> bool {
        matches!(self.phase, Phase::Connecting { at_once: true })
    }

    #[cfg(test)]
    pub(super) const fn network_end(&self) -> Option<Instant> {
        self.network_end
    }

    #[cfg(test)]
    pub(super) const fn set_network_end(&mut self, end: Option<Instant>) {
        self.network_end = end;
    }
}

/// The wait before the next connect after `failed` attempts in a row. `elapsed` is the time
/// since the start of the connect that failed, or since the end of a connection that was not
/// stable. `sample` is a random number in `0.0..1.0` for the jitter, see [`RetryPolicy::delay`].
fn reconnect_wait(failed: u32, elapsed: Duration, sample: f64) -> Duration {
    let policy = retry_policy();
    policy
        .delay(failed, sample)
        .saturating_sub(elapsed)
        .max(policy.min_gap())
}

/// Start the retry window at the first call. Returns `false` when the window is over. Also used
/// for the tries of the missing protocols.
pub(super) fn retry_window_open(end: &mut Option<Instant>, now: Instant) -> bool {
    now < *end.get_or_insert(now + NETWORK_RETRY_TIMEOUT)
}

/// The end of a window that still runs, else `None`.
fn running_window(end: Option<Instant>, now: Instant) -> Option<Instant> {
    end.filter(|end| now < *end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_window() {
        let t0 = Instant::now();
        let mut end = None;
        assert!(retry_window_open(&mut end, t0));
        let first = t0 + NETWORK_RETRY_TIMEOUT;
        assert_eq!(Some(first), end);
        // A key press keeps a running window.
        let press = t0 + Duration::from_millis(100);
        assert_eq!(Some(first), running_window(end, press));
        assert!(retry_window_open(&mut end, press));
        assert!(!retry_window_open(&mut end, first), "window over");
        assert_eq!(Some(first), end, "the end does not move");
        // A key press after the end starts a new window.
        let later = first + Duration::from_secs(1);
        end = running_window(end, later);
        assert_eq!(None, end);
        assert!(retry_window_open(&mut end, later));
        assert_eq!(Some(later + NETWORK_RETRY_TIMEOUT), end);
    }

    #[test]
    fn reconnect_waits_follow_the_retry_policy() {
        let ms = |failed, elapsed, sample| {
            reconnect_wait(failed, Duration::from_millis(elapsed), sample).as_millis()
        };
        let waits: Vec<_> = (1..=8).map(|failed| ms(failed, 0, 0.0)).collect();
        assert_eq!(
            vec![500, 1_000, 2_000, 4_000, 5_000, 5_000, 5_000, 5_000],
            waits
        );
        assert_eq!(5_000, ms(u32::MAX, 0, 0.0), "at most the maximum");
        assert_eq!(400, ms(1, 0, 1.0), "the jitter shortens by up to a fifth");
        assert_eq!(
            1500,
            ms(3, 500, 0.0),
            "counts from the start of the attempt"
        );
        assert_eq!(50, ms(1, 10_000, 0.0), "at least the minimum gap");
        let library = RetryPolicy::default();
        assert_eq!(
            library,
            retry_policy().with_backoff(library.initial(), library.max()),
            "only the maximum is the driver's"
        );
    }

    // The `#[proptest]` macro writes full paths that the lint finds not needed.
    #[allow(unused_qualifications)]
    mod props {
        use super::super::{
            NETWORK_RETRY_INTERVAL, NETWORK_RETRY_TIMEOUT, Phase, Reconnect, reconnect_wait,
            retry_policy,
        };
        use proptest::prelude::*;
        use std::time::Duration;
        use test_strategy::proptest;
        use tokio::time::Instant;

        /// One event of the actor. The model allows some orders that the actor does not, for
        /// example a connect at once after a `Disconnect`. Each step that does not fit the
        /// phase of the model does nothing.
        #[derive(Clone, Debug)]
        enum Step {
            /// A connect request, or a command without a pairing error, while no connect runs
            /// (`start_connect`).
            Request,
            /// A Remote `Connect` (`start_connect_for_remote`).
            RemoteAsk,
            /// A connect at once: stable loss, timeouts or a new configuration
            /// (`reconnect_now`).
            AtOnce,
            /// The running connect worked.
            Connected,
            /// The running connect failed because the network is not ready.
            NetworkDown,
            /// The running connect failed for another reason.
            Failed,
            /// The running connect failed with a pairing error.
            PairingFailed,
            /// A connection that was not stable was lost (`attempt_failed`). `ms` ago it ended.
            Lost { ms: u64 },
            /// The reconnect timer fired.
            Fire,
            /// A `Disconnect` (`disconnect_asked` and `disconnect`).
            Disconnect,
            /// Time goes on.
            Advance { ms: u64 },
        }

        fn step() -> impl Strategy<Value = Step> {
            prop_oneof![
                2 => Just(Step::Request),
                2 => Just(Step::RemoteAsk),
                1 => Just(Step::AtOnce),
                2 => Just(Step::Connected),
                3 => Just(Step::NetworkDown),
                3 => Just(Step::Failed),
                1 => Just(Step::PairingFailed),
                1 => (0u64..40_000).prop_map(|ms| Step::Lost { ms }),
                3 => Just(Step::Fire),
                1 => Just(Step::Disconnect),
                3 => (0u64..200).prop_map(|ms| Step::Advance { ms }),
                2 => (0u64..5_000).prop_map(|ms| Step::Advance { ms }),
            ]
        }

        /// A jitter sample: the ends and any value in between.
        fn sample() -> impl Strategy<Value = f64> {
            prop_oneof![Just(0.0), Just(0.999_999), 0.0..1.0]
        }

        /// A small model of the policy, kept by hand from the rules in the docs.
        #[derive(Debug, Default)]
        struct Model {
            phase: Phase,
            attempts: u32,
            network_end: Option<Instant>,
            /// Start of the running connect.
            started: Option<Instant>,
            /// A connection is up.
            connected: bool,
        }

        /// What the actor saw: the time of each armed timer, whether a failed connect started
        /// the next one at once, and whether a network error got a fast retry.
        #[derive(Debug, PartialEq)]
        enum Seen {
            Timer(Instant),
            Nothing,
            AtOnce(bool),
            Network(bool),
        }

        impl Model {
            fn start(&mut self, now: Instant) {
                self.phase = Phase::Connecting { at_once: false };
                self.started = Some(now);
                self.connected = false;
            }

            /// The end of the network window after a reset by a request at `now`.
            fn reopen(&mut self, now: Instant) {
                if self.network_end.is_some_and(|end| now >= end) {
                    self.network_end = None;
                }
            }
        }

        /// Runs `steps` from a fresh policy and checks it against the model after each step.
        /// Returns what the actor saw.
        fn run(
            steps: &[Step],
            samples: &[f64],
            t0: Instant,
        ) -> Result<(Vec<Seen>, Reconnect), TestCaseError> {
            let mut r = Reconnect::default();
            let mut m = Model::default();
            let mut now = t0;
            let mut seen = Vec::with_capacity(steps.len());
            let mut samples = samples.iter().copied().cycle();
            for step in steps {
                let before = r.clone();
                match *step {
                    Step::Request => {
                        request(&mut r, &mut m, now);
                        seen.push(Seen::Nothing);
                    }
                    Step::RemoteAsk => {
                        r.remote_asked(now);
                        if let Phase::Connecting { .. } = m.phase {
                            m.phase = Phase::Connecting { at_once: true };
                            m.attempts = 0;
                            m.reopen(now);
                        } else {
                            prop_assert_eq!(&before, &r, "no connect runs: nothing changes");
                        }
                        request(&mut r, &mut m, now);
                        seen.push(Seen::Nothing);
                    }
                    Step::AtOnce => {
                        r.connect_stopped();
                        r.wait_stopped();
                        r.new_row();
                        r.connect_started();
                        m.attempts = 0;
                        m.start(now);
                        seen.push(Seen::Nothing);
                    }
                    Step::Connected => {
                        if let Phase::Connecting { .. } = m.phase {
                            r.connected();
                            m.phase = Phase::Idle;
                            m.network_end = None;
                            m.started = None;
                            m.connected = true;
                        }
                        seen.push(Seen::Nothing);
                    }
                    Step::NetworkDown => {
                        if let Phase::Connecting { at_once } = m.phase {
                            network_down(&mut r, &mut m, at_once, now, samples.next(), &mut seen)?;
                        } else {
                            seen.push(Seen::Nothing);
                        }
                    }
                    Step::Failed => {
                        if let Phase::Connecting { at_once } = m.phase {
                            fail(&mut r, &mut m, at_once, now, samples.next(), &mut seen)?;
                        } else {
                            seen.push(Seen::Nothing);
                        }
                    }
                    Step::PairingFailed => {
                        if let Phase::Connecting { .. } = m.phase {
                            r.connect_stopped();
                            m.phase = Phase::Idle;
                            m.started = None;
                        }
                        seen.push(Seen::Nothing);
                    }
                    Step::Lost { ms } => {
                        // Only a connection that is up can be lost.
                        if m.connected {
                            let since = now.checked_sub(Duration::from_millis(ms)).unwrap_or(now);
                            r.connect_stopped();
                            m.connected = false;
                            backoff(&mut r, &mut m, since, now, samples.next(), &mut seen)?;
                        } else {
                            seen.push(Seen::Nothing);
                        }
                    }
                    Step::Fire => {
                        if let Phase::Waiting { network } = m.phase {
                            prop_assert_eq!(network, r.timer_fired());
                            // Both timers start a connect here: the backoff path checks that the
                            // connection is still wanted, which it is in this model.
                            r.connect_started();
                            m.start(now);
                        }
                        seen.push(Seen::Nothing);
                    }
                    Step::Disconnect => {
                        r.wait_stopped();
                        r.connect_stopped();
                        m.phase = Phase::Idle;
                        m.started = None;
                        m.connected = false;
                        seen.push(Seen::Nothing);
                    }
                    Step::Advance { ms } => {
                        now += Duration::from_millis(ms);
                        seen.push(Seen::Nothing);
                    }
                }
                check(&r, &m, step)?;
            }
            Ok((seen, r))
        }

        /// The policy equals the model after `step`.
        fn check(r: &Reconnect, m: &Model, step: &Step) -> Result<(), TestCaseError> {
            prop_assert_eq!(m.phase, r.phase, "phase after {:?}", step);
            prop_assert_eq!(m.attempts, r.attempts, "attempts after {:?}", step);
            prop_assert_eq!(m.network_end, r.network_end, "window after {:?}", step);
            prop_assert_eq!(
                matches!(m.phase, Phase::Waiting { network: true }),
                r.waits_network()
            );
            Ok(())
        }

        /// `start_connect`: a connect starts if there is no connection and no connect runs.
        fn request(r: &mut Reconnect, m: &mut Model, now: Instant) {
            if !m.connected && !matches!(m.phase, Phase::Connecting { .. }) {
                r.requested(now);
                r.wait_stopped();
                r.new_row();
                r.connect_started();
                m.reopen(now);
                m.attempts = 0;
                m.start(now);
            }
        }

        /// A connect failed and no fast retry follows (`connect_failed`).
        fn fail(
            r: &mut Reconnect,
            m: &mut Model,
            at_once: bool,
            now: Instant,
            sample: Option<f64>,
            seen: &mut Vec<Seen>,
        ) -> Result<(), TestCaseError> {
            prop_assert_eq!(at_once, r.take_at_once());
            prop_assert_eq!(Phase::Idle, r.phase);
            seen.push(Seen::AtOnce(at_once));
            r.connect_stopped();
            if at_once {
                r.wait_stopped();
                r.new_row();
                r.connect_started();
                m.attempts = 0;
                m.start(now);
                prop_assert_eq!(0, r.attempts, "a connect at once has a reset count");
            } else {
                let since = m.started.unwrap_or(now);
                backoff(r, m, since, now, sample, seen)?;
            }
            Ok(())
        }

        /// The running connect failed because the network is not ready (`network_retry`).
        fn network_down(
            r: &mut Reconnect,
            m: &mut Model,
            at_once: bool,
            now: Instant,
            sample: Option<f64>,
            seen: &mut Vec<Seen>,
        ) -> Result<(), TestCaseError> {
            let phase = r.phase;
            let first = m.network_end.is_none();
            let at = r.network_down(now);
            let end = *m.network_end.get_or_insert(now + NETWORK_RETRY_TIMEOUT);
            prop_assert_eq!(Some(end), r.network_end, "first: {}", first);
            if now < end {
                prop_assert_eq!(Some(now + NETWORK_RETRY_INTERVAL), at);
                m.phase = Phase::Waiting { network: true };
                m.started = None;
                seen.push(Seen::Network(true));
            } else {
                prop_assert_eq!(None, at, "the window is over");
                prop_assert_eq!(phase, r.phase, "nothing changes");
                seen.push(Seen::Network(false));
                fail(r, m, at_once, now, sample, seen)?;
            }
            Ok(())
        }

        /// The delay after a failed attempt (`schedule_reconnect`). `since` is the start of the
        /// connect or the end of the connection.
        fn backoff(
            r: &mut Reconnect,
            m: &mut Model,
            since: Instant,
            now: Instant,
            sample: Option<f64>,
            seen: &mut Vec<Seen>,
        ) -> Result<(), TestCaseError> {
            let failed = m.attempts.saturating_add(1);
            let sample = sample.unwrap_or(0.0);
            r.wait_stopped();
            let at = r.backoff(since, now, sample);
            prop_assert_eq!(now + reconnect_wait(failed, now - since, sample), at);
            m.attempts = failed;
            m.phase = Phase::Waiting { network: false };
            m.started = None;
            seen.push(Seen::Timer(at));
            Ok(())
        }

        /// Any order of actor events: the policy follows the model. The count changes only at a
        /// request, a Remote request during a connect, a connect at once and a failed attempt. A
        /// failed connect starts the next one at once only after a Remote request during it. The
        /// network window follows its rules. A second run of the same steps gives the same
        /// results: this finds a hidden clock read or other state outside the type.
        #[proptest]
        fn policy_follows_the_model(
            #[strategy(prop::collection::vec(step(), 0..80))] steps: Vec<Step>,
            #[strategy(prop::collection::vec(sample(), 1..8))] samples: Vec<f64>,
        ) {
            let t0 = Instant::now();
            let first = run(&steps, &samples, t0)?;
            let again = run(&steps, &samples, t0)?;
            prop_assert_eq!(first, again, "deterministic replay");
        }

        /// The wait after a failed attempt is the policy delay minus the time since `since`, and
        /// at least the minimum gap. It is never longer than the maximum.
        #[proptest]
        fn backoff_waits_the_policy_delay(
            #[strategy(0u32..40)] attempts: u32,
            #[strategy(0u64..60_000)] elapsed_ms: u64,
            #[strategy(sample())] sample: f64,
        ) {
            let policy = retry_policy();
            // Own limit: a base time given to the code under test; `since` up to 60 s before it
            // is then always a valid `Instant`.
            let now = Instant::now() + Duration::from_secs(120);
            let since = now - Duration::from_millis(elapsed_ms);
            let mut r = Reconnect {
                attempts,
                ..Reconnect::default()
            };
            let at = r.backoff(since, now, sample);
            let failed = attempts + 1;
            let expected = policy
                .delay(failed, sample)
                .saturating_sub(now - since)
                .max(policy.min_gap());
            prop_assert_eq!(expected, at - now);
            prop_assert!(at - now >= policy.min_gap());
            prop_assert!(at - now <= policy.max());
            prop_assert_eq!(failed, r.attempts);
            prop_assert_eq!(Phase::Waiting { network: false }, r.phase);
        }

        /// More failed attempts never give a shorter delay with the same sample.
        #[proptest]
        fn delay_grows_with_the_attempts(
            #[strategy(0u32..u32::MAX)] failed: u32,
            #[strategy(sample())] sample: f64,
        ) {
            prop_assert!(
                reconnect_wait(failed + 1, Duration::ZERO, sample)
                    >= reconnect_wait(failed, Duration::ZERO, sample)
            );
        }

        /// The count saturates at the largest value.
        #[proptest]
        fn backoff_count_saturates(#[strategy(sample())] sample: f64) {
            let now = Instant::now();
            let mut r = Reconnect {
                attempts: u32::MAX,
                ..Reconnect::default()
            };
            let at = r.backoff(now, now, sample);
            prop_assert_eq!(u32::MAX, r.attempts);
            prop_assert!(at - now <= retry_policy().max());
        }
    }
}
