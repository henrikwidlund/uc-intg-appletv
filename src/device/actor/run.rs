// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Commands of the Remote: checks, the command queue, the run and the retry.

use super::connect::{JoinWait, connect_ended};
use super::ctx::Handler;
use super::{AppleTvActor, COMMAND_MAX_WAIT, Ctx, IntoSpan, PAIRING_INVALID, SEND_AGAIN_DELAY};
use crate::device::commands::{Call, Planner, check_listed, exec_all};
use crate::device::state::{Dirty, Power};
use crate::device::{Command, DeviceEvent, DeviceStatus};
use crate::entities::{EntityKind, media_player, remote, select};
use crate::errors::ServiceError;
use crate::logging::RemoteText;
use log::{debug, info, warn};
use ratv::{AppleTv, Protocol};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::Instant;
use uc_api::intg::IntgRemoteCommand;

impl AppleTvActor {
    /// Check the parameters of an entity command. Needs no device state.
    fn parse(msg: &Command) -> Result<remote::RemoteRun, ServiceError> {
        let params = msg.params.as_ref();
        Ok(match msg.kind {
            EntityKind::MediaPlayer => remote::RemoteRun {
                actions: vec![media_player::command(&msg.cmd_id, params)?],
                repeat: 1,
                delay: Duration::ZERO,
            },
            EntityKind::Remote => remote::command(&msg.cmd_id, params)?,
            EntityKind::Select(kind) => remote::RemoteRun {
                actions: vec![media_player::Action::Select(
                    kind,
                    select::command(&msg.cmd_id, params)?,
                )],
                repeat: 1,
                delay: Duration::ZERO,
            },
            EntityKind::Sensor(_) | EntityKind::VoiceAssistant => {
                return Err(ServiceError::NotSupported(
                    RemoteText(&msg.cmd_id).to_string(),
                ));
            }
        })
    }

    /// Turn checked command parameters into calls, with the current device state.
    fn plan(&mut self, run: &remote::RemoteRun) -> Result<Vec<Call>, ServiceError> {
        // Kept only if the plan succeeds.
        let mut seek = self.seek;
        let mut planner = Planner {
            s: &self.s,
            seek: &mut seek,
            power: self.expected_power.unwrap_or(self.s.power),
            muted: self.expected_mute.or(self.s.muted),
        };
        let capacity = plan_capacity(run.actions.len(), run.repeat as usize, !run.delay.is_zero());
        let mut calls = Vec::with_capacity(capacity);
        for i in 0..run.repeat {
            for (j, action) in run.actions.iter().enumerate() {
                if !run.delay.is_zero() && (i > 0 || j > 0) {
                    calls.push(Call::Sleep(run.delay));
                }
                planner.plan(action, &mut calls)?;
            }
        }
        self.seek = seek;
        Ok(calls)
    }
}

/// Room for the calls of a run with one call for each action. With a delay, a sleep comes
/// before each action except the first.
const fn plan_capacity(actions: usize, repeat: usize, delay: bool) -> usize {
    let presses = actions.saturating_mul(repeat);
    if delay {
        presses.saturating_mul(2).saturating_sub(1)
    } else {
        presses
    }
}

impl Handler<Command> for AppleTvActor {
    // Answered inside `handle`. A future answer can be lost when a `Stop` comes in the same
    // mailbox run.
    type Result = Result<(), ServiceError>;

    fn handle(&mut self, mut msg: Command, ctx: &mut Ctx<Self>) -> Self::Result {
        let reply = msg.reply.take();
        let result = self.command(msg, reply.as_ref().map(|r| &r.ws_id), ctx);
        // The futures that the command spawned run only after `handle` returns, so this comes
        // before any event of the command. The controller handles both in order.
        if result.is_ok()
            && let Some(reply) = reply
        {
            let _ = self.controller.send(DeviceEvent::Accepted(reply));
        }
        result
    }
}

impl AppleTvActor {
    /// Checks and starts an entity command. Most commands run in the background. `remote` is the
    /// Remote connection of a voice command.
    fn command(
        &mut self,
        msg: Command,
        remote: Option<&Arc<str>>,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), ServiceError> {
        // `stop_send`, invalid parameters, unlisted shuffle or repeat and unknown voice commands
        // are answered before a connect starts.
        if msg.kind == EntityKind::Remote && msg.cmd_id == IntgRemoteCommand::StopSend.as_ref() {
            self.stop_runs();
            debug!("[{}] stop_send: commands stopped", self.cfg.name);
            return Ok(());
        }
        if msg.kind == EntityKind::VoiceAssistant {
            return match msg.cmd_id.as_str() {
                "voice_start" => self.voice_start(msg.params.as_ref(), remote, ctx),
                _ => Err(ServiceError::NotSupported(
                    RemoteText(&msg.cmd_id).to_string(),
                )),
            };
        }
        let run = Self::parse(&msg)?;
        self.refuse_unlisted(&run)?;
        self.connect_for_command(ctx);
        self.start_run(msg, run, ctx)
    }

    /// Stop the long remote runs that run or wait.
    fn stop_runs(&self) {
        self.stop.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// Refuse shuffle and repeat that the app does not list, see [`check_listed`]. Reads the
    /// now playing channel of the current connection, which holds the MRP command list that ratv
    /// checks. Only when the run would see the same list: MRP is open, ratv knows now playing,
    /// and no command waits or runs before it, for example an app launch. Otherwise ratv checks
    /// the list when it runs the call. The channel has no list when nothing plays after Home:
    /// the plan then refuses the call.
    fn refuse_unlisted(&self, run: &remote::RemoteRun) -> Result<(), ServiceError> {
        check_listed(&run.actions, || {
            let live = self.waiting_cmds == 0
                && self.cmd_lock.try_lock().is_ok()
                && self
                    .tv
                    .as_ref()
                    .is_some_and(|tv| tv.is_open(Protocol::Mrp) && tv.now_playing_known());
            self.np
                .as_ref()
                .filter(|_| live)
                .map(watch::Receiver::borrow)
        })
    }

    /// Start a connect for a command if there is no connection. The core can send a command
    /// before `exit_standby`. While a [`Disconnect`] waits for a running command, the
    /// connection is kept.
    ///
    /// [`Disconnect`]: crate::device::Disconnect
    pub(super) fn connect_for_command(&mut self, ctx: &mut Ctx<Self>) {
        if self.tv.is_none() && self.status == DeviceStatus::Disconnected {
            debug!("[{}] command while disconnected, connecting", self.cfg.name);
            self.start_connect(ctx);
        } else if !self.want && self.status == DeviceStatus::Connected {
            debug!(
                "[{}] command during disconnect, connection kept",
                self.cfg.name
            );
            self.want_again(ctx);
        }
    }

    /// Run a checked command in the background, after the connect and the command before.
    /// It first stops the long remote runs that run or wait, so it does not wait for them.
    fn start_run(
        &mut self,
        msg: Command,
        run: remote::RemoteRun,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), ServiceError> {
        // A command can come right after the Remote wakes up, while the connect still runs.
        let connecting = self.running_connect();
        if self.tv.is_none() && connecting.is_none() {
            let e = not_connected(self.status);
            // This command gets an OK answer, so this line is the only warning.
            if e.answers_ok() {
                warn!("[{}] {} not sent: {e}", self.cfg.name, msg.cmd_id);
            }
            return Err(e);
        }
        self.stop_runs();
        // A stop ends only long remote runs, so a single press is never lost. The epoch is read
        // after the stop of this command: the command does not stop itself.
        let epoch = (msg.kind == EntityKind::Remote && run.is_long()).then(|| *self.stop.borrow());
        let start = Start {
            queued: Instant::now(),
            epoch,
            disconnects: self.disconnect_count(),
            again: false,
            running: false,
        };
        // The Remote core waits at most 10 s for the answer, so the command runs in the
        // background. Later errors are only logged.
        // Plan after the command before has ended, so toggles see its result.
        // A command that gets the lock here, while connected, counts as running: a later
        // `Disconnect` waits for it. Only when no command waits, so the order stays.
        let held = if self.waiting_cmds == 0 && self.status == DeviceStatus::Connected {
            self.cmd_lock.clone().try_lock_owned().ok()
        } else {
            None
        };
        let at_once = held.is_some();
        if !at_once {
            self.waiting_cmds += 1;
        }
        let lock = self.cmd_lock.clone();
        let stop = self.stop.subscribe();
        // A stop ends the wait of a long run and frees the lock that it holds.
        let fut = until_stopped(
            async move {
                connect_ended(connecting, JoinWait::Deadline).await;
                match held {
                    Some(guard) => guard,
                    None => lock.lock_owned().await,
                }
            },
            stop,
            epoch,
        );
        ctx.spawn(fut, move |guard, act, ctx| {
            if !at_once {
                act.waiting_cmds -= 1;
            }
            let Some(guard) = guard else {
                let reason = Skip::Stopped;
                info!("[{}] {} not sent: {reason}", act.cfg.name, msg.cmd_id);
                return;
            };
            // A `Disconnect` after the command waits for it if it runs (see `Start::running`).
            // Other commands from before a `Disconnect` or a reconnect for a new configuration
            // are not sent.
            let check = Start {
                running: at_once && act.status == DeviceStatus::Connected,
                ..start
            };
            if let Some(reason) = act.skip_reason(check) {
                info!("[{}] {} not sent: {reason}", act.cfg.name, msg.cmd_id);
                return;
            }
            let generation = act.generation;
            let check = Start {
                running: act.status == DeviceStatus::Connected,
                ..check
            };
            act.run_command(msg, run, guard, check, ctx, move |mut end, act, ctx| {
                // The lock is kept, so a later command cannot run before this one.
                if let Some(e) = end.first_error.take() {
                    act.send_again(end, e, check, generation, ctx);
                }
            });
        });
        Ok(())
    }

    /// Why a command is not sent now, if it is not.
    fn skip_reason(&self, start: Start) -> Option<Skip> {
        if start.epoch.is_some_and(|e| *self.stop.borrow() != e) {
            Some(Skip::Stopped)
        } else if !start.running && start.disconnects != self.disconnect_count() {
            Some(Skip::Disconnect)
        } else if start.queued.elapsed() > COMMAND_MAX_WAIT {
            Some(Skip::TooLate)
        } else {
            None
        }
    }

    /// Send a command once more that was not sent, holding the lock in `end`. It waits
    /// [`SEND_AGAIN_DELAY`], so that the actor has seen the closed connection, and then for the
    /// reconnect. A stop ends both waits of a long run. Only a new connection can help: without
    /// a connect and with the handle of the first try (`generation`), it is not sent again.
    /// `error` is the error of the first try, for the log.
    fn send_again(
        &self,
        end: RunEnd,
        error: ServiceError,
        start: Start,
        generation: u64,
        ctx: &mut Ctx<Self>,
    ) {
        let RunEnd {
            guard, msg, run, ..
        } = end;
        let start = Start {
            again: true,
            ..start
        };
        let stop = self.stop.subscribe();
        // After a stop, `skip_reason` gives `Skip::Stopped`.
        let delay = until_stopped(tokio::time::sleep(SEND_AGAIN_DELAY), stop, start.epoch);
        ctx.spawn(delay, move |_, act, ctx| {
            if let Some(reason @ (Skip::Stopped | Skip::Disconnect)) = act.skip_reason(start) {
                info!("[{}] {} not sent: {reason}", act.cfg.name, msg.cmd_id);
                return;
            }
            // The Remote does not want the device now.
            if !act.want {
                warn!(
                    "[{}] {} failed: {error} (device not wanted)",
                    act.cfg.name, msg.cmd_id
                );
                return;
            }
            act.connect_for_command(ctx);
            let connecting = act.running_connect();
            if connecting.is_none() {
                // No connect starts after a pairing error.
                if act.tv.is_none() {
                    let e = not_connected(act.status);
                    warn!("[{}] {} failed: {e}", act.cfg.name, msg.cmd_id);
                    return;
                }
                if act.generation == generation {
                    warn!(
                        "[{}] {} failed: {error} (no new connection)",
                        act.cfg.name, msg.cmd_id
                    );
                    return;
                }
            }
            info!("[{}] {} not sent, sending again", act.cfg.name, msg.cmd_id);
            let wait = connect_ended(connecting, JoinWait::Deadline);
            let wait = until_stopped(wait, act.stop.subscribe(), start.epoch);
            ctx.spawn(wait, move |_, act, ctx| {
                match act.skip_reason(start) {
                    // The user asked for the stop, the disconnect or the new
                    // configuration, so it is no failure.
                    Some(reason @ (Skip::Stopped | Skip::Disconnect)) => {
                        info!("[{}] {} not sent: {reason}", act.cfg.name, msg.cmd_id);
                        return;
                    }
                    _ if !act.want => {
                        warn!(
                            "[{}] {} failed: {error} (device not wanted)",
                            act.cfg.name, msg.cmd_id
                        );
                        return;
                    }
                    Some(reason @ Skip::TooLate) => {
                        warn!(
                            "[{}] {} failed: {error} ({reason})",
                            act.cfg.name, msg.cmd_id
                        );
                        return;
                    }
                    None => {}
                }
                act.run_command(msg, run, guard, start, ctx, |_, _, _| {});
            });
        });
    }

    /// Log the error of a command. `send_again`: it is sent once more, so it is only info.
    fn log_failure(&self, cmd_id: &str, e: &ServiceError, send_again: bool) {
        // The error text can hold text from the Remote. `Display` cuts and escapes it.
        if e.is_refusal() {
            // The device refused it in its current state, or the item is gone, for example
            // from Up Next.
            info!("[{}] {cmd_id} not run: {e}", self.cfg.name);
        } else if send_again {
            info!("[{}] {cmd_id} failed: {e}", self.cfg.name);
        } else {
            warn!("[{}] {cmd_id} failed: {e}", self.cfg.name);
        }
    }
}

/// End of a command run.
struct RunEnd {
    /// Error of a first try of which nothing was sent, if there is time left to send it once
    /// more.
    first_error: Option<ServiceError>,
    /// The command lock. Kept while the command is sent again.
    guard: tokio::sync::OwnedMutexGuard<()>,
    /// The command and its checked parameters, to send it again.
    msg: Command,
    run: remote::RemoteRun,
}

/// Why a command is not sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Skip {
    Stopped,
    /// A [`Disconnect`] or a reconnect for a new configuration came after the command, and the
    /// command is not [`Start::running`].
    ///
    /// [`Disconnect`]: crate::device::Disconnect
    Disconnect,
    TooLate,
}

impl std::fmt::Display for Skip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Stopped => "stopped by stop_send or a new command",
            Self::Disconnect => "disconnect or new configuration",
            Self::TooLate => "waited too long",
        })
    }
}

/// A protocol that the handle has no client for (`missing`) comes back only with a connect.
/// On the handle of the first try (`same_handle`) and without an MRP join, none runs now, so
/// sending again cannot help.
const fn stays_missing(missing: bool, same_handle: bool, joining: bool) -> bool {
    missing && same_handle && !joining
}

/// Send a first try of which nothing was sent (`unsent`) once more, if a new connection can
/// help and `waited` since the key press is less than [`COMMAND_MAX_WAIT`].
fn sends_again(unsent: bool, stays_missing: bool, start: Start, waited: Duration) -> bool {
    unsent && !stays_missing && !start.again && waited < COMMAND_MAX_WAIT
}

/// When a command was queued, its stop epoch, the [`AppleTvActor::disconnects`] count then, and
/// whether it is sent again.
#[derive(Clone, Copy)]
struct Start {
    queued: Instant,
    epoch: Option<u64>,
    disconnects: u64,
    again: bool,
    /// Its run started while connected. A [`Disconnect`] waits for it and does not skip it:
    /// `want` decides about a second try. A command that took the command lock while connected
    /// is not skipped before its run either.
    ///
    /// [`Disconnect`]: crate::device::Disconnect
    running: bool,
}

/// Error for a command without a connection.
pub(super) fn not_connected(status: DeviceStatus) -> ServiceError {
    if status == DeviceStatus::AuthError {
        ServiceError::ServiceUnavailable(PAIRING_INVALID.into())
    } else {
        ServiceError::NotConnected
    }
}

/// Resolves when a stop (a `stop_send` or a new command) came after `epoch`. Without `epoch` it
/// never resolves.
async fn stopped(mut rx: watch::Receiver<u64>, epoch: Option<u64>) {
    let Some(epoch) = epoch else {
        return std::future::pending().await;
    };
    if rx.wait_for(|n| *n != epoch).await.is_err() {
        // The actor is gone, and its futures with it.
        std::future::pending::<()>().await;
    }
}

/// Runs `fut` until a stop comes after `epoch`, see [`stopped`]. `None`: the stop came first,
/// and `fut` is dropped.
async fn until_stopped<T>(
    fut: impl Future<Output = T>,
    stop: watch::Receiver<u64>,
    epoch: Option<u64>,
) -> Option<T> {
    tokio::select! {
        biased;
        () = stopped(stop, epoch) => None,
        out = fut => Some(out),
    }
}

/// The end of [`exec_prepared`].
struct ExecEnd {
    /// `Ok(false)` after a stop.
    result: Result<bool, ServiceError>,
    /// Nothing was sent.
    unsent: bool,
    /// The handle has no client for the protocol of the call.
    missing: bool,
    /// No answer, or the Apple TV does not read.
    timed_out: bool,
}

impl ExecEnd {
    const fn of(result: Result<bool, ServiceError>, unsent: bool) -> Self {
        Self {
            result,
            unsent,
            missing: false,
            timed_out: false,
        }
    }
}

/// Run the planned calls of a command until a stop.
/// `no_tv`: nothing was sent when the calls could not be planned.
async fn exec_prepared(
    prepared: Result<(AppleTv, Vec<Call>), ServiceError>,
    no_tv: bool,
    stop: watch::Receiver<u64>,
    epoch: Option<u64>,
) -> ExecEnd {
    match prepared {
        // Dropping the run releases held keys.
        Ok((tv, calls)) => match until_stopped(exec_all(&tv, calls), stop, epoch).await {
            Some(Ok(())) => ExecEnd::of(Ok(true), false),
            Some(Err(e)) => ExecEnd {
                missing: matches!(e.error, ratv::Error::NotConnected(_)),
                timed_out: crate::errors::timed_out(&e.error),
                unsent: e.unsent,
                result: Err(ServiceError::from(e.error)),
            },
            None => ExecEnd::of(Ok(false), false),
        },
        Err(e) => ExecEnd::of(Err(e), no_tv),
    }
}

/// State that a command changes, to apply when it succeeds.
#[derive(Default)]
struct Expect {
    account: Option<String>,
    launched: Option<String>,
    mute: Option<bool>,
    power: Option<Power>,
    begins_seek: bool,
}

impl Expect {
    fn from_calls(calls: &[Call]) -> Self {
        let mut e = Self::default();
        for call in calls {
            match call {
                // The current account is not reported by the Apple TV, so it is set after a switch.
                Call::SwitchAccount(id) => e.account = Some(id.clone()),
                // The app in front is not reported either.
                Call::LaunchApp(id) => e.launched = Some(id.clone()),
                Call::Mute(m) => e.mute = Some(*m),
                Call::TurnOn => e.power = Some(Power::On),
                Call::TurnOff => e.power = Some(Power::Off),
                Call::BeginFastForward | Call::BeginRewind => e.begins_seek = true,
                _ => {}
            }
        }
        e
    }
}

impl AppleTvActor {
    /// Plan and run a command, then run `then` with the end of the run. `guard` is held until
    /// the results are applied, and goes to `then`.
    /// A `stop_send` or a new command after `start.epoch` stops the run; without it the run
    /// cannot be stopped.
    /// Sets [`RunEnd::first_error`] if nothing of a first try was sent (no connection, or see
    /// [`exec_all`]), a new connection can help and there is time left. That error is then
    /// logged at info, not warn.
    fn run_command<C>(
        &mut self,
        msg: Command,
        run: remote::RemoteRun,
        guard: tokio::sync::OwnedMutexGuard<()>,
        start: Start,
        ctx: &mut Ctx<Self>,
        then: C,
    ) where
        C: FnOnce(RunEnd, &mut Self, &mut Ctx<Self>) + 'static,
    {
        let epoch = start.epoch;
        let generation = self.generation;
        // The power state comes from Companion, so an MRP join keeps the expected power.
        let companion_gen = self.companion_gen;
        let stop = self.stop.subscribe();
        // Without a connection nothing was sent. A pairing error needs a new pairing.
        let no_tv = self.tv.is_none() && self.status != DeviceStatus::AuthError;
        // Plan only when connected: the plan changes the seek state.
        let prepared = self
            .tv
            .clone()
            .map_or(Err(not_connected(self.status)), |tv| {
                self.plan(&run).map(|calls| (tv, calls))
            });
        let Expect {
            account,
            launched,
            mute,
            power,
            begins_seek,
        } = match &prepared {
            Ok((_, calls)) => {
                debug!("[{}] {} -> {calls:?}", self.cfg.name, msg.cmd_id);
                Expect::from_calls(calls)
            }
            Err(_) => Expect::default(),
        };
        let fut = async move { (exec_prepared(prepared, no_tv, stop, epoch).await, guard) };
        ctx.spawn(fut.into_span(self), move |(exec, guard), act, ctx| {
            let ExecEnd {
                result,
                unsent,
                missing,
                timed_out,
            } = exec;
            let cmd_id = &msg.cmd_id;
            let stays_missing = stays_missing(
                missing,
                act.generation == generation && act.tv.is_some(),
                act.joining(),
            );
            let send_again = sends_again(unsent, stays_missing, start, start.queued.elapsed());
            let result = match result {
                Ok(true) => Ok(()),
                Ok(false) => {
                    let reason = Skip::Stopped;
                    info!("[{}] {cmd_id} {reason}", act.cfg.name);
                    // The device state after a partial run is not known.
                    Err(ServiceError::ServiceUnavailable("stopped".into()))
                }
                Err(e) => {
                    act.log_failure(cmd_id, &e, send_again);
                    Err(e)
                }
            };
            let ok = result.is_ok();
            if act.generation == generation && timed_out {
                act.command_timed_out(ctx);
            }
            if act.generation == generation {
                // After an error the device state is not known.
                if begins_seek && !ok {
                    act.seek = None;
                }
                if mute.is_some() {
                    act.expected_mute = mute.filter(|_| ok);
                }
            }
            if act.companion_gen == companion_gen && power.is_some() {
                act.expected_power = power.filter(|_| ok);
            }
            let first_error = result.err().filter(|_| send_again);
            if ok {
                if let Some(id) = account {
                    act.s.current_account = Some(id);
                    act.emit(Dirty::ACCOUNTS);
                }
                if let Some(id) = launched {
                    act.s.launched_app = Some(id);
                    act.launched_at = Some(Instant::now());
                    act.emit(Dirty::APP);
                }
            }
            let end = RunEnd {
                first_error,
                guard,
                msg,
                run,
            };
            then(end, act, ctx);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::actor::tests::{
        LONG, Run, Slot, Step, command, connected_with_running_command, idle_actor, local,
        status_and_want, step, task,
    };
    use crate::device::{Connect, DeviceAddr, Disconnect, UpdateConfig};
    use crate::entities::SensorKind;
    use crate::test_support::until_async_within;
    use ratv::mrp::NowPlaying;
    use serde_json::Value;
    use std::sync::atomic::Ordering;

    /// A key press: check the command and plan its calls.
    #[tokio::test]
    async fn alloc_command_parse_and_plan() {
        local(async {
            let actor = idle_actor("alloc-command", None);
            let play = command(EntityKind::MediaPlayer, "play_pause", Value::Null);
            let key = command(
                EntityKind::Remote,
                "send_cmd",
                serde_json::json!({ "command": "CURSOR_UP" }),
            );
            let counts = actor
                .send(Run(move |act: &mut AppleTvActor| {
                    act.s.power = Power::On;
                    let mut count = |msg: &Command| {
                        let (calls, allocs) = crate::util::alloc_count::measure(|| {
                            let run = AppleTvActor::parse(msg).expect("parse");
                            act.plan(&run).expect("plan")
                        });
                        assert_eq!(1, calls.len(), "{calls:?}");
                        allocs
                    };
                    (count(&play), count(&key))
                }))
                .await
                .expect("send");
            // The list of actions and the list of calls.
            assert!(counts.0.blocks <= 2 && counts.0.bytes <= 143, "{counts:?}");
            assert!(counts.1.blocks <= 2 && counts.1.bytes <= 143, "{counts:?}");
        })
        .await;
    }

    #[test]
    fn plan_capacity_counts_the_sleeps() {
        assert_eq!(1, plan_capacity(1, 1, false));
        assert_eq!(1, plan_capacity(1, 1, true));
        assert_eq!(6, plan_capacity(2, 3, false));
        assert_eq!(11, plan_capacity(2, 3, true));
        assert_eq!(0, plan_capacity(0, 3, true));
        assert_eq!(usize::MAX, plan_capacity(usize::MAX, 2, false));
    }

    /// Without a connection, a now playing channel does not refuse.
    #[tokio::test]
    async fn unlisted_without_connection_does_not_refuse() {
        local(async {
            let actor = idle_actor("unlisted", None);
            let results = actor
                .send(Run(|act: &mut AppleTvActor| {
                    let mut np = NowPlaying::default();
                    np.commands = vec![ratv::mrp::Command::Play];
                    act.np = Some(watch::channel(np).1);
                    [
                        command(
                            EntityKind::MediaPlayer,
                            "shuffle",
                            serde_json::json!({ "shuffle": true }),
                        ),
                        command(
                            EntityKind::MediaPlayer,
                            "repeat",
                            serde_json::json!({ "repeat": "ALL" }),
                        ),
                    ]
                    .map(|msg| {
                        let run = AppleTvActor::parse(&msg).expect("parse");
                        act.refuse_unlisted(&run)
                    })
                }))
                .await
                .expect("send");
            assert_eq!([Ok(()), Ok(())], results);
        })
        .await;
    }

    #[test]
    fn not_connected_tells_to_pair_after_auth_error() {
        assert_eq!(
            ServiceError::ServiceUnavailable(
                "Pairing is not valid, pair the Apple TV again".into()
            ),
            not_connected(DeviceStatus::AuthError)
        );
        assert_eq!(
            ServiceError::NotConnected,
            not_connected(DeviceStatus::Disconnected)
        );
    }

    #[test]
    fn retry_decision() {
        let start = Start {
            queued: Instant::now(),
            epoch: None,
            disconnects: 0,
            again: false,
            running: false,
        };
        let again = Start {
            again: true,
            ..start
        };
        let soon = Duration::from_secs(1);
        assert!(sends_again(true, false, start, soon));
        assert!(
            !sends_again(false, false, start, soon),
            "something was sent"
        );
        assert!(
            !sends_again(true, true, start, soon),
            "protocol stays missing"
        );
        assert!(!sends_again(true, false, again, soon), "only once");
        assert!(
            !sends_again(true, false, start, COMMAND_MAX_WAIT),
            "too late"
        );

        assert!(stays_missing(true, true, false));
        assert!(!stays_missing(false, true, false), "not a missing protocol");
        assert!(!stays_missing(true, false, false), "new handle");
        assert!(!stays_missing(true, true, true), "MRP join runs");
    }

    /// A command without a connection waits to be sent again and holds the command lock.
    /// Without `want` it is not sent again and frees the lock.
    #[tokio::test(start_paused = true)]
    async fn unsent_command_keeps_lock_until_it_is_dropped() {
        local(async {
            let actor = idle_actor("send-again", None);
            let free = || {
                actor.send(Run(|act: &mut AppleTvActor| {
                    act.cmd_lock.clone().try_lock_owned().is_ok()
                }))
            };
            actor
                .send(Run(|act: &mut AppleTvActor| {
                    act.want = true;
                    act.set_status(DeviceStatus::Connecting);
                }))
                .await
                .unwrap();
            let cmd = command(
                EntityKind::Remote,
                "send_cmd",
                serde_json::json!({ "command": "CURSOR_UP" }),
            );
            actor.send(cmd).await.unwrap().expect("accepted");
            // Tests the check for `want` in `send_again`. In use, a running command reaches this
            // check after a `Disconnect`. Here the test sets `want` to false by hand, without a
            // `Disconnect`, so `Skip::Disconnect` does not apply.
            actor
                .send(Run(|act: &mut AppleTvActor| {
                    act.want = false;
                    act.set_status(DeviceStatus::Disconnected);
                }))
                .await
                .unwrap();
            // Part of the time check: the command waits `SEND_AGAIN_DELAY` to be sent again.
            tokio::time::sleep(SEND_AGAIN_DELAY / 2).await;
            assert!(
                !free().await.unwrap(),
                "lock held while waiting to send again"
            );
            until_async_within(
                "the released lock",
                SEND_AGAIN_DELAY,
                async || free().await.unwrap(),
                |&free| free,
            )
            .await;
        })
        .await;
    }

    /// A command that waits for the connect is not sent after a `Disconnect`, also not again.
    #[tokio::test(start_paused = true)]
    async fn command_before_disconnect_is_not_sent() {
        local(async {
            let actor = idle_actor("disconnect-skip", None);
            actor
                .send(Run(|act: &mut AppleTvActor| {
                    act.want = true;
                    act.set_status(DeviceStatus::Connecting);
                }))
                .await
                .unwrap();
            let cmd = command(
                EntityKind::Remote,
                "send_cmd",
                serde_json::json!({ "command": "CURSOR_UP" }),
            );
            actor.send(cmd).await.unwrap().expect("accepted");
            actor.send(Disconnect).await.unwrap();
            assert_eq!(
                (DeviceStatus::Disconnected, false),
                status_and_want(&actor).await,
                "closed at once"
            );
            // Part of the time check: a sent command would hold the lock for `SEND_AGAIN_DELAY`.
            tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
            let free = actor
                .send(Run(|act: &mut AppleTvActor| {
                    act.cmd_lock.clone().try_lock_owned().is_ok()
                }))
                .await
                .unwrap();
            assert!(free, "skipped at once, no second try");
        })
        .await;
    }

    /// A command and a `Disconnect` in the same mailbox run, while MRP joins: the command takes
    /// the lock when it comes, so the `Disconnect` waits for it and the command runs.
    #[tokio::test(start_paused = true)]
    async fn command_in_the_same_run_as_disconnect_runs() {
        local(async {
            let actor = idle_actor("disconnect-same-run", None);
            actor
                .send(Run(|act: &mut AppleTvActor| {
                    act.want = true;
                    act.set_status(DeviceStatus::Connected);
                    // Own limit: the deadline of the MRP join does not come in the test.
                    act.mrp_join.send_replace(Some(Instant::now() + LONG));
                }))
                .await
                .unwrap();
            let cmd = command(
                EntityKind::Remote,
                "send_cmd",
                serde_json::json!({ "command": "CURSOR_UP" }),
            );
            actor.do_send(cmd);
            actor.do_send(Disconnect);
            // Time for a close that must not come while the command holds the lock.
            tokio::time::sleep(Duration::from_millis(20)).await;
            assert_eq!(
                (DeviceStatus::Connected, false),
                status_and_want(&actor).await,
                "the wait keeps the connection"
            );
            actor
                .send(Run(|act: &mut AppleTvActor| act.end_mrp_join()))
                .await
                .unwrap();
            // Part of the time check: the failed command holds the lock for `SEND_AGAIN_DELAY`.
            tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
            let (free, status) = actor
                .send(Run(|act: &mut AppleTvActor| {
                    (act.cmd_lock.clone().try_lock_owned().is_ok(), act.status)
                }))
                .await
                .unwrap();
            // Without a real connection the command fails and waits to be sent again.
            assert!(!free, "the command ran");
            assert_eq!(DeviceStatus::Connected, status);
            // The resend is not sent, then the wait closes.
            until_async_within(
                "the close after the wait",
                SEND_AGAIN_DELAY,
                async || status_and_want(&actor).await,
                |&state| state == (DeviceStatus::Disconnected, false),
            )
            .await;
        })
        .await;
    }

    /// A running command that failed is sent again after a `Disconnect` and a `Connect` in the
    /// wait.
    #[tokio::test(start_paused = true)]
    async fn running_command_is_sent_again_after_disconnect_and_connect() {
        local(async {
            // The connect at the end is the only IO. Paused time keeps the order of the steps.
            let actor = idle_actor("disconnect-resend", None);
            actor
                .send(Run(|act: &mut AppleTvActor| {
                    act.want = true;
                    act.set_status(DeviceStatus::Connected);
                    // Own limit: the deadline of the MRP join does not come in the test.
                    act.mrp_join.send_replace(Some(Instant::now() + LONG));
                }))
                .await
                .unwrap();
            let cmd = command(
                EntityKind::Remote,
                "send_cmd",
                serde_json::json!({ "command": "CURSOR_UP" }),
            );
            actor.send(cmd).await.unwrap().expect("accepted");
            actor.send(Disconnect).await.unwrap();
            actor.send(Connect).await.unwrap();
            // Without a real connection the command fails and waits to be sent again.
            actor
                .send(Run(|act: &mut AppleTvActor| act.end_mrp_join()))
                .await
                .unwrap();
            // Part of the time check: the failed command waits `SEND_AGAIN_DELAY` to be sent again.
            tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
            // Like a lost connection.
            let attempt = actor
                .send(Run(|act: &mut AppleTvActor| {
                    act.set_status(DeviceStatus::Disconnected);
                    act.attempt
                }))
                .await
                .unwrap();
            until_async_within(
                "the connect of the second try",
                SEND_AGAIN_DELAY,
                async || {
                    actor
                        .send(Run(|act: &mut AppleTvActor| act.attempt))
                        .await
                        .unwrap()
                },
                |&now| now > attempt,
            )
            .await;
        })
        .await;
    }

    /// A command that waited for the lock runs once it has it: after a `Disconnect` and a
    /// `Connect` in the wait, it is sent again.
    #[tokio::test(start_paused = true)]
    async fn waiting_command_runs_once_it_has_the_lock() {
        local(async {
            // The connect at the end is the only IO. Paused time keeps the order of the steps.
            let actor = idle_actor("disconnect-waited", None);
            let guard = connected_with_running_command(&actor).await;
            actor
                .send(Run(|act: &mut AppleTvActor| {
                    // Own limit: the deadline of the MRP join does not come in the test.
                    act.mrp_join.send_replace(Some(Instant::now() + LONG));
                }))
                .await
                .unwrap();
            let cmd = command(
                EntityKind::Remote,
                "send_cmd",
                serde_json::json!({ "command": "CURSOR_UP" }),
            );
            actor.send(cmd).await.unwrap().expect("accepted");
            drop(guard);
            // Without a real connection the command fails and waits to be sent again.
            actor
                .send(Run(|act: &mut AppleTvActor| act.end_mrp_join()))
                .await
                .unwrap();
            // Part of the time check: the failed command waits `SEND_AGAIN_DELAY` to be sent again.
            tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
            actor.send(Disconnect).await.unwrap();
            actor.send(Connect).await.unwrap();
            // Like a lost connection.
            let attempt = actor
                .send(Run(|act: &mut AppleTvActor| {
                    act.set_status(DeviceStatus::Disconnected);
                    act.attempt
                }))
                .await
                .unwrap();
            until_async_within(
                "the connect of the second try",
                SEND_AGAIN_DELAY,
                async || {
                    actor
                        .send(Run(|act: &mut AppleTvActor| act.attempt))
                        .await
                        .unwrap()
                },
                |&now| now > attempt,
            )
            .await;
        })
        .await;
    }

    /// A command during a connect does not count as running: a `Disconnect` closes at once, and
    /// the command is not sent after the next connect.
    #[tokio::test(start_paused = true)]
    async fn command_during_connect_is_not_sent_after_disconnect_and_connect() {
        local(async {
            let actor = idle_actor("disconnect-reconnect", None);
            let connecting = || {
                Run(|act: &mut AppleTvActor| {
                    act.want = true;
                    act.set_status(DeviceStatus::Connecting);
                })
            };
            actor.send(connecting()).await.unwrap();
            let cmd = command(
                EntityKind::Remote,
                "send_cmd",
                serde_json::json!({ "command": "CURSOR_UP" }),
            );
            actor.send(cmd).await.unwrap().expect("accepted");
            actor.do_send(Disconnect);
            actor.do_send(connecting());
            actor
                .send(Run(|act: &mut AppleTvActor| {
                    act.set_status(DeviceStatus::Connected);
                }))
                .await
                .unwrap();
            // Part of the time check: a sent command would hold the lock for `SEND_AGAIN_DELAY`.
            tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
            let free = actor.send(Run(|act: &mut AppleTvActor| {
                act.cmd_lock.clone().try_lock_owned().is_ok()
            }));
            assert!(free.await.unwrap(), "not sent");
        })
        .await;
    }

    /// A new command does not take the free lock while an older one waits for it.
    #[tokio::test]
    async fn waiting_command_keeps_its_place() {
        local(async {
            let actor = idle_actor("command-order", None);
            let guard = connected_with_running_command(&actor).await;
            actor
                .send(Run(|act: &mut AppleTvActor| {
                    // Own limit: the deadline of the MRP join does not come in the test.
                    act.mrp_join.send_replace(Some(Instant::now() + LONG));
                }))
                .await
                .unwrap();
            let cmd = || {
                command(
                    EntityKind::Remote,
                    "send_cmd",
                    serde_json::json!({ "command": "CURSOR_UP" }),
                )
            };
            actor.send(cmd()).await.unwrap().expect("accepted");
            drop(guard);
            actor.send(cmd()).await.unwrap().expect("accepted");
            let state = actor.send(Run(|act: &mut AppleTvActor| {
                (
                    act.waiting_cmds,
                    act.cmd_lock.clone().try_lock_owned().is_ok(),
                )
            }));
            assert_eq!((2, true), state.await.unwrap(), "both wait, lock free");
        })
        .await;
    }

    /// The actor looks connected and joins MRP, so a command waits for the join.
    async fn joining(actor: &DeviceAddr) {
        actor
            .send(Run(|act: &mut AppleTvActor| {
                act.want = true;
                act.set_status(DeviceStatus::Connected);
                // Own limit: the deadline of the MRP join does not come in the test.
                act.mrp_join.send_replace(Some(Instant::now() + LONG));
            }))
            .await
            .unwrap();
    }

    /// The number of commands that wait, and whether the command lock is free.
    async fn queue(actor: &DeviceAddr) -> (usize, bool) {
        actor
            .send(Run(|act: &mut AppleTvActor| {
                (
                    act.waiting_cmds,
                    act.cmd_lock.clone().try_lock_owned().is_ok(),
                )
            }))
            .await
            .unwrap()
    }

    fn key() -> Command {
        command(
            EntityKind::Remote,
            "send_cmd",
            serde_json::json!({ "command": "CURSOR_UP" }),
        )
    }

    fn sequence() -> Command {
        command(
            EntityKind::Remote,
            "send_cmd_sequence",
            serde_json::json!({ "sequence": ["CURSOR_UP", "CURSOR_DOWN"] }),
        )
    }

    /// A long run (`long`) holds the lock while it waits for the MRP join. The new command
    /// `new` ends it and runs after the join.
    async fn new_command_ends_the_run(name: &str, long: Command, new: Command) {
        tokio::time::pause();
        let actor = idle_actor(name, None);
        joining(&actor).await;
        actor.send(long).await.unwrap().expect("accepted");
        assert_eq!((0, false), queue(&actor).await, "the run holds the lock");
        actor.send(new).await.unwrap().expect("accepted");
        // The wait for the join ends later than the limit of this check.
        until_async_within(
            "the end of the run",
            SEND_AGAIN_DELAY,
            async || queue(&actor).await,
            |&state| state == (1, true),
        )
        .await;
        actor
            .send(Run(|act: &mut AppleTvActor| act.end_mrp_join()))
            .await
            .unwrap();
        // Without a real connection the new command fails and waits to be sent again.
        until_async_within(
            "the run of the new command",
            SEND_AGAIN_DELAY,
            async || queue(&actor).await,
            |&state| state == (0, false),
        )
        .await;
    }

    #[tokio::test]
    async fn new_command_ends_a_sequence_and_runs() {
        local(async {
            new_command_ends_the_run("new-ends-sequence", sequence(), key()).await;
        })
        .await;
    }

    #[tokio::test]
    async fn new_command_ends_a_repeat_and_runs() {
        local(async {
            let repeat = command(
                EntityKind::Remote,
                "send_cmd",
                serde_json::json!({ "command": "CURSOR_UP", "repeat": 3 }),
            );
            let play = command(EntityKind::MediaPlayer, "play_pause", Value::Null);
            new_command_ends_the_run("new-ends-repeat", repeat, play).await;
        })
        .await;
    }

    #[tokio::test]
    async fn new_command_ends_a_hold_and_runs() {
        local(async {
            let hold = command(
                EntityKind::Remote,
                "send_cmd",
                serde_json::json!({ "command": "CURSOR_UP", "hold": 500 }),
            );
            new_command_ends_the_run("new-ends-hold", hold, key()).await;
        })
        .await;
    }

    /// A new long run ends the long run before it and then runs.
    #[tokio::test]
    async fn new_sequence_ends_a_sequence_and_runs() {
        local(async {
            new_command_ends_the_run("new-sequence", sequence(), sequence()).await;
        })
        .await;
    }

    /// A single command is not ended: the next command waits for it.
    #[tokio::test(start_paused = true)]
    async fn two_fast_commands_keep_their_order() {
        local(async {
            let actor = idle_actor("fast-order", None);
            joining(&actor).await;
            actor.do_send(key());
            actor.do_send(command(EntityKind::MediaPlayer, "play_pause", Value::Null));
            // Time for a stop of the first command that must not come.
            tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
            assert_eq!(
                (1, false),
                queue(&actor).await,
                "the first holds the lock, the second waits"
            );
        })
        .await;
    }

    /// A long run that waits for the lock is ended too, so the new command is next.
    #[tokio::test(start_paused = true)]
    async fn new_command_ends_a_sequence_that_waits_for_the_lock() {
        local(async {
            let actor = idle_actor("new-ends-waiting", None);
            let guard = connected_with_running_command(&actor).await;
            joining(&actor).await;
            actor.send(sequence()).await.unwrap().expect("accepted");
            // The join ends, so the sequence waits for the lock. A new join lets the key wait.
            actor
                .send(Run(|act: &mut AppleTvActor| act.end_mrp_join()))
                .await
                .unwrap();
            joining(&actor).await;
            assert_eq!((1, false), queue(&actor).await, "the sequence waits");
            actor.send(key()).await.unwrap().expect("accepted");
            // Only the key waits. The wait for the join ends later than the limit of this check.
            until_async_within(
                "the end of the sequence",
                SEND_AGAIN_DELAY,
                async || queue(&actor).await,
                |&state| state == (1, false),
            )
            .await;
            drop(guard);
        })
        .await;
    }

    /// A command that is refused does not end a run.
    #[tokio::test(start_paused = true)]
    async fn refused_command_does_not_end_a_run() {
        local(async {
            let actor = idle_actor("refused-keeps-run", None);
            joining(&actor).await;
            actor.send(sequence()).await.unwrap().expect("accepted");
            let unknown = command(
                EntityKind::Remote,
                "send_cmd",
                serde_json::json!({ "command": "NOT_A_COMMAND" }),
            );
            assert!(matches!(
                actor.send(unknown).await.unwrap(),
                Err(ServiceError::BadRequest(_))
            ));
            // Time for a stop of the run that must not come.
            tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
            assert_eq!((0, false), queue(&actor).await, "the run holds the lock");
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn voice_command_does_not_end_a_run() {
        local(async {
            let actor = idle_actor("voice-keeps-run", None);
            joining(&actor).await;
            actor.send(sequence()).await.unwrap().expect("accepted");
            let voice = command(
                EntityKind::VoiceAssistant,
                "voice_start",
                serde_json::json!({ "session_id": 1 }),
            );
            // The voice command is refused: the test command has no Remote connection.
            let _ = actor.send(voice).await.unwrap();
            // Time for a stop of the run that must not come.
            tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
            assert_eq!((0, false), queue(&actor).await, "the run holds the lock");
        })
        .await;
    }

    /// `stop_send` ends a long run that waits for the MRP join, and one that waits to be sent
    /// again. A single command goes on.
    #[tokio::test(start_paused = true)]
    async fn stop_send_ends_a_waiting_run() {
        local(async {
            let actor = idle_actor("stop-send", None);
            let stop = || command(EntityKind::Remote, "stop_send", Value::Null);
            joining(&actor).await;
            actor.send(sequence()).await.unwrap().expect("accepted");
            actor.send(stop()).await.unwrap().expect("accepted");
            // The wait for the join ends later than the limit of this check.
            until_async_within(
                "the end of the run",
                SEND_AGAIN_DELAY,
                async || queue(&actor).await,
                |&state| state == (0, true),
            )
            .await;

            actor.send(sequence()).await.unwrap().expect("accepted");
            actor
                .send(Run(|act: &mut AppleTvActor| act.end_mrp_join()))
                .await
                .unwrap();
            // Part of the time check: without a real connection the run fails and waits
            // `SEND_AGAIN_DELAY` to be sent again.
            tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
            assert_eq!((0, false), queue(&actor).await, "waits to be sent again");
            actor.send(stop()).await.unwrap().expect("accepted");
            // Part of the time check: the stop ends the wait before `SEND_AGAIN_DELAY` is over.
            tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
            assert_eq!((0, true), queue(&actor).await, "ended before the delay");

            joining(&actor).await;
            actor.send(key()).await.unwrap().expect("accepted");
            actor.send(stop()).await.unwrap().expect("accepted");
            // Time for a stop of the key that must not come.
            tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
            assert_eq!((0, false), queue(&actor).await, "a single command goes on");
        })
        .await;
    }

    /// `stop_send` ends a long run that waits for the reconnect to be sent again.
    #[tokio::test(start_paused = true)]
    async fn stop_send_ends_a_run_that_waits_for_the_reconnect() {
        local(async {
            let actor = idle_actor("stop-reconnect", None);
            joining(&actor).await;
            actor.send(sequence()).await.unwrap().expect("accepted");
            actor
                .send(Run(|act: &mut AppleTvActor| act.end_mrp_join()))
                .await
                .unwrap();
            // Part of the time check: without a real connection the run fails and waits
            // `SEND_AGAIN_DELAY` to be sent again.
            tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
            joining(&actor).await;
            // Part of the time check: after `SEND_AGAIN_DELAY` the run waits for the join.
            tokio::time::sleep(SEND_AGAIN_DELAY).await;
            assert_eq!((0, false), queue(&actor).await, "waits for the join");
            let stop = command(EntityKind::Remote, "stop_send", Value::Null);
            actor.send(stop).await.unwrap().expect("accepted");
            // Part of the time check: the stop ends the wait long before the join ends.
            tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
            assert_eq!((0, true), queue(&actor).await, "ended before the join");
        })
        .await;
    }

    /// Without a connection and without a connect, the command fails at once.
    #[tokio::test]
    async fn command_without_a_connection_fails_at_once() {
        local(async {
            let actor = idle_actor("no-connection", None);
            actor
                .send(Run(|act: &mut AppleTvActor| {
                    act.want = true;
                    act.set_status(DeviceStatus::Connected);
                }))
                .await
                .unwrap();
            assert_eq!(
                Err(ServiceError::NotConnected),
                actor.send(key()).await.unwrap()
            );
            assert_eq!((0, true), queue(&actor).await);
        })
        .await;
    }

    /// A reconnect for a new configuration skips the commands from before and stops the reconnect
    /// timer from before.
    #[tokio::test]
    async fn config_reconnect_skips_older_commands_and_stops_the_timer() {
        local(async {
            let actor = idle_actor("config-reconnect", None);
            let disconnects = || actor.send(Run(|act: &mut AppleTvActor| act.disconnect_count()));
            actor
                .send(Run(|act: &mut AppleTvActor| act.want = true))
                .await
                .unwrap();
            let timer = task(&actor, Slot::Reconnect).await;
            let before = disconnects().await.unwrap();
            // A command from before the change that waits, and one that runs.
            let waiting = Start {
                queued: Instant::now(),
                epoch: None,
                disconnects: before,
                again: false,
                running: false,
            };
            let running = Start {
                running: true,
                ..waiting
            };
            let mut cfg = crate::config_store::tests::device();
            cfg.address = Some("192.0.2.7".parse().expect("ip"));
            actor.send(UpdateConfig(cfg)).await.unwrap();
            let _ = step(&actor, Step::Nothing).await;
            assert_eq!(before + 1, disconnects().await.unwrap(), "older commands");
            let reasons = actor
                .send(Run(move |act: &mut AppleTvActor| {
                    (act.skip_reason(waiting), act.skip_reason(running))
                }))
                .await
                .unwrap();
            assert_eq!((Some(Skip::Disconnect), None), reasons);
            assert!(timer.load(Ordering::Relaxed), "older timer stopped");
        })
        .await;
    }

    #[tokio::test]
    async fn skip_reason_after_disconnect() {
        local(async {
            let actor = idle_actor("disconnect-reason", None);
            let reasons = actor
                .send(Run(|act: &mut AppleTvActor| {
                    let start = Start {
                        queued: Instant::now(),
                        epoch: None,
                        disconnects: act.disconnect_count(),
                        again: false,
                        running: false,
                    };
                    let before = act.skip_reason(start);
                    // A normal reconnect does not count.
                    act.generation += 1;
                    let reconnect = act.skip_reason(start);
                    act.disconnects.fetch_add(1, Ordering::Relaxed);
                    let running = act.skip_reason(Start {
                        running: true,
                        ..start
                    });
                    (before, reconnect, act.skip_reason(start), running)
                }))
                .await
                .unwrap();
            assert_eq!((None, None, Some(Skip::Disconnect), None), reasons);
        })
        .await;
    }

    #[test]
    fn parse_checks_parameters_without_state() {
        let run = AppleTvActor::parse(&command(
            EntityKind::Remote,
            "send_cmd",
            serde_json::json!({ "command": "CURSOR_UP", "repeat": 3 }),
        ))
        .expect("valid");
        assert_eq!(3, run.repeat);
        assert!(matches!(
            AppleTvActor::parse(&command(
                EntityKind::Remote,
                "send_cmd",
                serde_json::json!({ "command": "NOT_A_COMMAND" }),
            )),
            Err(ServiceError::BadRequest(_))
        ));
        assert!(matches!(
            AppleTvActor::parse(&command(
                EntityKind::Sensor(SensorKind::App),
                "x",
                Value::Null
            )),
            Err(ServiceError::NotSupported(_))
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn stopped_waits_for_a_new_stop() {
        let tx = watch::Sender::new(0u64);
        // Own limit: the time in which no stop must come. With paused time, a stop that comes
        // is seen before this time.
        let wait =
            |epoch| tokio::time::timeout(Duration::from_millis(50), stopped(tx.subscribe(), epoch));
        assert!(wait(Some(0)).await.is_err(), "no stop yet");
        tx.send_modify(|n| *n += 1);
        assert!(wait(Some(0)).await.is_ok(), "stop after the epoch");
        assert!(wait(None).await.is_err(), "a short run cannot be stopped");
    }

    #[tokio::test(start_paused = true)]
    async fn until_stopped_ends_a_long_run_at_a_stop() {
        let tx = watch::Sender::new(0u64);
        let done = until_stopped(async { 1 }, tx.subscribe(), Some(0));
        assert_eq!(Some(1), done.await, "no stop");
        let mut run = std::pin::pin!(until_stopped(
            std::future::pending::<()>(),
            tx.subscribe(),
            Some(0)
        ));
        // Own limit: the time in which the run must not end. With paused time, an end that
        // comes is seen before this time.
        let early = tokio::time::timeout(Duration::from_millis(50), &mut run);
        assert!(early.await.is_err(), "the run goes on");
        tx.send_modify(|n| *n += 1);
        assert_eq!(None, run.await, "stopped in the run");
        let late = until_stopped(async { 1 }, tx.subscribe(), Some(0));
        assert_eq!(None, late.await, "stopped before the start");
        let short = until_stopped(async { 1 }, tx.subscribe(), None);
        assert_eq!(Some(1), short.await, "a short run is not stopped");
    }

    // The `#[proptest]` macro writes paths that the lint finds too long.
    #[allow(unused_qualifications)]
    mod props {
        use super::super::AppleTvActor;
        use crate::device::Command;
        use crate::entities::EntityKind;
        use proptest::prelude::*;
        use serde_json::{Map, Value};
        use test_strategy::proptest;

        /// Command ids of the entities, with all ids that read parameters.
        const CMD_IDS: &[&str] = &[
            "on",
            "off",
            "toggle",
            "play_pause",
            "stop",
            "next",
            "previous",
            "seek",
            "volume",
            "volume_up",
            "volume_down",
            "mute_toggle",
            "mute",
            "unmute",
            "select_source",
            "select_sound_mode",
            "shuffle",
            "repeat",
            "play_media",
            "audio_track",
            "subtitle",
            "menu",
            "back",
            "send_cmd",
            "send_cmd_sequence",
            "stop_send",
            "select_option",
            "select_first",
            "select_last",
            "select_next",
            "select_previous",
            "fast_forward",
            "rewind",
            "voice_start",
        ];

        /// Parameter names of the commands.
        const PARAMS: &[&str] = &[
            "media_position",
            "volume",
            "source",
            "mode",
            "repeat",
            "shuffle",
            "command",
            "sequence",
            "hold",
            "delay",
            "option",
            "cycle",
            "media_id",
            "media_type",
        ];

        /// Words that some parameters take.
        const WORDS: &[&str] = &["OFF", "ALL", "ONE", "CURSOR_UP", "play_pause", "true"];

        /// Mostly a known command id, or any text.
        fn cmd_id() -> impl Strategy<Value = String> {
            prop_oneof![
                4 => prop::sample::select(CMD_IDS).prop_map(str::to_owned),
                1 => any::<String>(),
            ]
        }

        /// Null, a bool, a number, text or a list of text. Mostly values in the valid ranges and
        /// words that the parameters take.
        fn value() -> impl Strategy<Value = Value> {
            prop_oneof![
                1 => Just(Value::Null),
                3 => any::<bool>().prop_map(Value::from),
                3 => (-10i64..120).prop_map(Value::from),
                3 => (-10.0f64..120.0).prop_map(Value::from),
                1 => any::<u64>().prop_map(Value::from),
                1 => any::<f64>().prop_map(Value::from),
                1 => (" ?", -10.0f64..120.0, " ?")
                    .prop_map(|(a, n, b)| Value::from(format!("{a}{n}{b}"))),
                3 => prop::sample::select(WORDS).prop_map(Value::from),
                1 => any::<String>().prop_map(Value::from),
                1 => prop::collection::vec(any::<String>(), 0..4).prop_map(Value::from),
            ]
        }

        /// Each known parameter with a chance of one half, and one unknown parameter.
        fn params() -> impl Strategy<Value = Map<String, Value>> {
            (
                prop::collection::vec(prop::option::of(value()), PARAMS.len()),
                "[a-z_]{1,12}",
                value(),
            )
                .prop_map(|(values, other, other_value)| {
                    let mut map: Map<String, Value> = PARAMS
                        .iter()
                        .zip(values)
                        .filter_map(|(name, v)| Some(((*name).to_owned(), v?)))
                        .collect();
                    map.entry(other).or_insert(other_value);
                    map
                })
        }

        /// Known and unknown command ids with known and unknown parameters (null, bool, number,
        /// text, list of text), for each entity: no panic.
        #[proptest]
        fn parse_never_panics(
            #[strategy(cmd_id())] cmd_id: String,
            #[strategy(params())] map: Map<String, Value>,
        ) {
            for kind in EntityKind::all() {
                let msg = Command {
                    kind,
                    cmd_id: cmd_id.clone(),
                    params: Some(map.clone()),
                    reply: None,
                };
                let _ = AppleTvActor::parse(&msg);
            }
        }
    }
}
