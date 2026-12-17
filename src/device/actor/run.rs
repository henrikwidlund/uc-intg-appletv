// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Commands of the Remote: checks, the command queue, the run and the retry.

use super::connect::{JoinWait, connect_ended};
use super::{AppleTvActor, COMMAND_MAX_WAIT, Ctx, IntoSpan, PAIRING_INVALID, SEND_AGAIN_DELAY};
use crate::device::commands::{Call, Planner, RunError, Sender, check_listed, exec_all};
use crate::device::state::{Dirty, Power};
use crate::device::{Command, DeviceStatus, HoldCommand};
use crate::entities::media_player::Action;
use crate::entities::remote::{HoldKind, PressAndHold};
use crate::entities::{EntityKind, remote};
use crate::errors::ServiceError;
use log::{debug, info, warn};
use ratv::{AppleTv, Key, Protocol};
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::Instant;

impl AppleTvActor {
    /// Turn checked command parameters into calls, with the current device state. The whole
    /// list of actions is planned `run.repeat` times, see [`remote::RemoteRun::repeat`].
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

impl AppleTvActor {
    /// Starts an entity command with checked parameters. Most commands run in the background.
    // Answered when this returns. A future answer can be lost when a `Stop` comes in the same
    // mailbox run.
    pub(super) fn command(
        &mut self,
        msg: Command,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), ServiceError> {
        self.queue_command(msg, false, ctx).map(drop)
    }

    /// [`Self::command`], also for the run of a hold that is kept (`hold`): that run gets a
    /// new hold id, see [`Self::last_hold`]. Gives the start values of the run.
    fn queue_command(
        &mut self,
        msg: Command,
        hold: bool,
        ctx: &mut Ctx<Self>,
    ) -> Result<Start, ServiceError> {
        let Command { kind, name, run } = msg;
        // Unlisted shuffle or repeat is answered before a connect starts.
        self.refuse_unlisted(&run)?;
        self.connect_for_command(ctx);
        // After the start of a connect, which can close an old connection first.
        let hold = hold.then(|| {
            self.last_hold += 1;
            self.last_hold
        });
        self.start_run(kind, name, run, hold, ctx)
    }

    /// Stop the long remote runs that run or wait, and the repeat or the held key of the run of
    /// a hold. Each new command does this, and also the release of a repeat hold or a key hold,
    /// a `Stop` of the Remote and a close of the connection with such a hold kept.
    fn stop_runs(&self) {
        self.stop.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// Runs a press-and-hold command of the remote entity.
    pub(super) fn hold_command(
        &mut self,
        msg: HoldCommand,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), ServiceError> {
        let HoldCommand { name, command } = msg;
        match command {
            PressAndHold::Hold(action) => self.hold(name, action, ctx),
            PressAndHold::Release => self.release(name, ctx),
            PressAndHold::Stop => {
                self.stop_runs();
                Ok(())
            }
        }
    }

    /// Start the hold of a button with `action`, see [`HoldKind`]. [`Self::held`] keeps what
    /// the release must end, if the hold started. A hold that is kept gets an id, and its run
    /// carries the id: the run is not sent after a close of the connection, see
    /// [`Self::drop_hold`].
    fn hold(
        &mut self,
        name: &'static str,
        action: Action,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), ServiceError> {
        // The library sends the release of a hold before the next hold. A hold that is still
        // kept is ended here, so that it cannot run on.
        if self.held.is_some()
            && let Err(e) = self.release(name, ctx)
        {
            debug!("[{}] hold before {name} not ended: {e}", self.cfg.name);
        }
        let kind = HoldKind::of(&action);
        match kind {
            HoldKind::Once => {
                let run = remote::RemoteRun::once(action);
                self.command(Command::remote(name, run), ctx)
            }
            HoldKind::Key(key) => self.hold_key(name, key, ctx),
            HoldKind::Seek { end } => {
                let run = remote::RemoteRun::once(action);
                self.queue_command(Command::remote(name, run), true, ctx)?;
                self.held = Some(Held::Seek { end });
                Ok(())
            }
            HoldKind::Repeat { pause } => {
                let mut run = remote::RemoteRun::once(action);
                run.repeat_pause = Some(pause);
                let start = self.queue_command(Command::remote(name, run), true, ctx)?;
                // The epoch of the repeat of the run itself: the next stop ends the repeat.
                self.held = start
                    .until_stop
                    .map(|UntilStop { epoch, .. }| Held::Repeat { epoch });
                Ok(())
            }
        }
    }

    /// Start the hold of a key with a long press, see [`HoldKind::Key`]. The run sends the key
    /// down, waits for the next stop, sends the key up and then frees the command lock, see
    /// [`Phase::KeyDown`]. The run owns the held key, so [`Self::held`] keeps only its epoch.
    fn hold_key(
        &mut self,
        name: &'static str,
        key: Key,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), ServiceError> {
        let run = remote::RemoteRun::once(Action::KeyDown(key));
        let start = self.queue_command(Command::remote(name, run), true, ctx)?;
        // The epoch of the run itself: the next stop releases the key.
        self.held = start
            .until_stop
            .map(|UntilStop { epoch, .. }| Held::Key { epoch });
        Ok(())
    }

    /// End what the hold of a button started, see [`Held`]. Does nothing when nothing is kept:
    /// the hold ran once, or it did not start.
    ///
    /// It starts no connect, and it does not change whether a connection is wanted: the
    /// release also comes when the Remote is gone.
    fn release(&mut self, name: &'static str, ctx: &mut Ctx<Self>) -> Result<(), ServiceError> {
        match self.held.take() {
            None => Ok(()),
            Some(Held::Seek { end }) => {
                // The run of the end waits for the command lock, so the begin has returned
                // before the end is sent.
                // The end carries no hold id: it is also sent alone, which changes nothing
                // on the device.
                let end = remote::RemoteRun::once(end);
                self.start_run(EntityKind::Remote, name, end, None, ctx)
                    .map(drop)
            }
            Some(Held::Repeat { epoch } | Held::Key { epoch }) => {
                self.stop_hold_run(epoch);
                Ok(())
            }
        }
    }

    /// Stop the repeat or the held key of the run of a hold that started at the stop count
    /// `epoch`. A run that has not sent its calls once yet still sends them: it then does not
    /// repeat, or it sends the key up at once after the key down. After a later stop the run
    /// has left this phase, and another long run can run: it is not stopped.
    fn stop_hold_run(&self, epoch: u64) {
        if *self.stop.borrow() == epoch {
            self.stop_runs();
        }
    }

    /// Forget the hold of a button when the connection closes. After a lost connection nothing
    /// of it can be ended on the device.
    ///
    /// The run of each hold up to now is not sent after this, see [`Skip::HoldDropped`]: a run
    /// that still waits for a connect or for the command before it, and a run that waits to be
    /// sent again. So no fast forward or rewind begins after its hold was forgotten.
    ///
    /// A kept fast forward or rewind is forgotten and its end is not sent: when the connection
    /// closes before the release, the Apple TV can go on with the fast forward or rewind.
    ///
    /// The repeat of a kept run is stopped. That run holds a clone of the handle, which keeps
    /// the connection open.
    ///
    /// The run of a kept key hold is stopped too: it holds the key of ratv, which also keeps
    /// the connection of its protocol open. The run then sends the key up. After a lost
    /// connection that fails, and the run ends with one warning in the log. At a close that the
    /// actor starts itself, the run still has its clone of the handle: the key up is sent on
    /// that connection, which closes after the run.
    pub(super) fn drop_hold(&mut self) {
        self.dropped_holds = self.last_hold;
        if let Some(Held::Repeat { epoch } | Held::Key { epoch }) = self.held.take() {
            self.stop_hold_run(epoch);
        }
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

    /// Start a connect for a command if there is no connection and no connect runs. The core
    /// can send a command before `exit_standby`. While a [`Disconnect`] waits for a running
    /// command, the connection is kept.
    ///
    /// [`Disconnect`]: crate::device::DeviceMsg::Disconnect
    pub(super) fn connect_for_command(&mut self, ctx: &mut Ctx<Self>) {
        if self.tv.is_none() && self.can_connect() {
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
    /// `hold_id`: the id of the hold whose run it is, see [`Start::hold`]. Gives the start
    /// values of the run.
    fn start_run(
        &mut self,
        kind: EntityKind,
        name: &'static str,
        run: remote::RemoteRun,
        hold_id: Option<u64>,
        ctx: &mut Ctx<Self>,
    ) -> Result<Start, ServiceError> {
        // A command can come right after the Remote wakes up, while the connect still runs.
        let connecting = self.running_connect();
        if self.tv.is_none() && connecting.is_none() {
            let e = not_connected(self.status);
            // This command gets an OK answer, so this line is the only warning.
            if e.answers_ok() {
                warn!("[{}] {} not sent: {e}", self.cfg.name, name);
            }
            return Err(e);
        }
        self.stop_runs();
        // A stop ends only long remote runs, so a single press is never lost. The epoch is read
        // after the stop of this command: the command does not stop itself.
        let epoch = (kind == EntityKind::Remote && run.is_long()).then(|| *self.stop.borrow());
        let start = Start {
            until_stop: UntilStop::of(&run, *self.stop.borrow()),
            hold: hold_id,
            ..Start::queued(epoch, self.disconnect_count())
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
                info!("[{}] {} not sent: {reason}", act.cfg.name, name);
                return;
            };
            // A `Disconnect` after the command waits for it if it runs (see `Start::running`).
            // Other commands from before a `Disconnect` or a reconnect for a new configuration
            // are not sent.
            let connected = act.status == DeviceStatus::Connected;
            if let Some(reason) = act.skip_reason(start.with_lock(at_once, connected)) {
                info!("[{}] {} not sent: {reason}", act.cfg.name, name);
                return;
            }
            let generation = act.generation;
            let check = start.at_run(connected);
            act.run_command(name, run, guard, check, ctx, move |mut end, act, ctx| {
                // The lock is kept, so a later command cannot run before this one.
                if let Some(e) = end.first_error.take() {
                    act.send_again(end, e, check, generation, ctx);
                }
            });
        });
        Ok(start)
    }

    /// Why a command is not sent now, if it is not.
    fn skip_reason(&self, start: Start) -> Option<Skip> {
        if start.epoch.is_some_and(|e| *self.stop.borrow() != e) {
            Some(Skip::Stopped)
        } else if start.hold.is_some_and(|id| id <= self.dropped_holds) {
            Some(Skip::HoldDropped)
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
            guard, name, run, ..
        } = end;
        let start = Start {
            again: true,
            ..start
        };
        let stop = self.stop.subscribe();
        // After a stop, `skip_reason` gives `Skip::Stopped`.
        let delay = until_stopped(tokio::time::sleep(SEND_AGAIN_DELAY), stop, start.epoch);
        ctx.spawn(delay, move |_, act, ctx| {
            if let Some(reason @ (Skip::Stopped | Skip::HoldDropped | Skip::Disconnect)) =
                act.skip_reason(start)
            {
                info!("[{}] {} not sent: {reason}", act.cfg.name, name);
                return;
            }
            // The Remote does not want the device now.
            if !act.want {
                warn!(
                    "[{}] {} failed: {error} (device not wanted)",
                    act.cfg.name, name
                );
                return;
            }
            act.connect_for_command(ctx);
            let connecting = act.running_connect();
            if connecting.is_none() {
                // No connect starts after a pairing error.
                if act.tv.is_none() {
                    let e = not_connected(act.status);
                    warn!("[{}] {} failed: {e}", act.cfg.name, name);
                    return;
                }
                if act.generation == generation {
                    warn!(
                        "[{}] {} failed: {error} (no new connection)",
                        act.cfg.name, name
                    );
                    return;
                }
            }
            info!("[{}] {} not sent, sending again", act.cfg.name, name);
            let wait = connect_ended(connecting, JoinWait::Deadline);
            let wait = until_stopped(wait, act.stop.subscribe(), start.epoch);
            ctx.spawn(wait, move |_, act, ctx| {
                match act.skip_reason(start) {
                    // The user asked for the stop, the disconnect or the new
                    // configuration, or the connection of the hold closed, so it is no
                    // failure.
                    Some(reason @ (Skip::Stopped | Skip::HoldDropped | Skip::Disconnect)) => {
                        info!("[{}] {} not sent: {reason}", act.cfg.name, name);
                        return;
                    }
                    _ if !act.want => {
                        warn!(
                            "[{}] {} failed: {error} (device not wanted)",
                            act.cfg.name, name
                        );
                        return;
                    }
                    Some(reason @ Skip::TooLate) => {
                        warn!("[{}] {} failed: {error} ({reason})", act.cfg.name, name);
                        return;
                    }
                    None => {}
                }
                act.run_command(name, run, guard, start, ctx, |_, _, _| {});
            });
        });
    }

    /// Log the error of a command. `send_again`: it is sent once more, so it is only info.
    fn log_failure(&self, name: &str, e: &ServiceError, send_again: bool) {
        // The error text can hold text from the Remote. `Display` cuts and escapes it.
        if e.is_refusal() {
            // The device refused it in its current state, or the item is gone, for example
            // from Up Next.
            info!("[{}] {name} not run: {e}", self.cfg.name);
        } else if send_again {
            info!("[{}] {name} failed: {e}", self.cfg.name);
        } else {
            warn!("[{}] {name} failed: {e}", self.cfg.name);
        }
    }
}

/// What the hold of a button of the remote entity runs, for its release.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Held {
    /// Fast forward or rewind. `end` is the action that ends it.
    Seek { end: Action },
    /// A run that sends its last call again and again, see
    /// [`remote::RemoteRun::repeat_pause`]. `epoch` is the stop count at its start: the next
    /// stop ends its repeat.
    Repeat { epoch: u64 },
    /// A run that keeps a key down, see [`Phase::KeyDown`]. `epoch` is the stop count at its
    /// start: the next stop lets the run send the key up.
    Key { epoch: u64 },
}

/// End of a command run.
struct RunEnd {
    /// Error of a first try of which nothing was sent, if there is time left to send it once
    /// more.
    first_error: Option<ServiceError>,
    /// The command lock. Kept while the command is sent again.
    guard: tokio::sync::OwnedMutexGuard<()>,
    /// The command name and its checked parameters, to send it again.
    name: &'static str,
    run: remote::RemoteRun,
}

/// Why a command is not sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Skip {
    Stopped,
    /// The run is the run of a hold, and the connection closed after the hold started: the
    /// hold is forgotten, see [`AppleTvActor::drop_hold`].
    HoldDropped,
    /// A [`Disconnect`] or a reconnect for a new configuration came after the command, and the
    /// command is not [`Start::running`].
    ///
    /// [`Disconnect`]: crate::device::DeviceMsg::Disconnect
    Disconnect,
    TooLate,
}

impl std::fmt::Display for Skip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Stopped => "stopped",
            Self::HoldDropped => "the connection closed after the hold of the button",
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
    /// What the run does after its calls, for the run of a repeat hold or a key hold, see
    /// [`UntilStop::of`].
    until_stop: Option<UntilStop>,
    /// The id of the hold that started the run, see [`AppleTvActor::last_hold`]. `None` for a
    /// run that no hold keeps.
    hold: Option<u64>,
    disconnects: u64,
    again: bool,
    /// Its run started while connected. A [`Disconnect`] waits for it and does not skip it:
    /// `want` decides about a second try. A command that took the command lock while connected
    /// is not skipped before its run either.
    ///
    /// [`Disconnect`]: crate::device::DeviceMsg::Disconnect
    running: bool,
}

/// The three values of [`Start::running`], in the order of a command.
impl Start {
    /// A new command. It waits for the connect or for the command lock: it does not run.
    fn queued(epoch: Option<u64>, disconnects: u64) -> Self {
        Self {
            queued: Instant::now(),
            epoch,
            until_stop: None,
            hold: None,
            disconnects,
            again: false,
            running: false,
        }
    }

    /// The command has the command lock, for the skip check before its run: it runs if it took
    /// the lock when it came (`at_once`) and the device is still `connected`.
    const fn with_lock(self, at_once: bool, connected: bool) -> Self {
        Self {
            running: at_once && connected,
            ..self
        }
    }

    /// The run of the command starts: it runs if the device is `connected`.
    const fn at_run(self, connected: bool) -> Self {
        Self {
            running: connected,
            ..self
        }
    }
}

/// Error for a command without a connection.
pub(super) fn not_connected(status: DeviceStatus) -> ServiceError {
    if status == DeviceStatus::AuthError {
        ServiceError::ServiceUnavailable(PAIRING_INVALID.into())
    } else {
        ServiceError::NotConnected
    }
}

/// Resolves when a stop came after `epoch`: a new command, the release of a repeat hold or a
/// key hold, a `Stop` of the Remote or a close of the connection with such a hold kept, see
/// [`AppleTvActor::stop_runs`]. Without `epoch` it never resolves.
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
    /// `Ok(false)` after a stop before all calls ran. A stop of the repeat or of the held key
    /// of a run is `Ok(true)`, see [`exec_run`].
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

/// Run `step` again and again, with `pause` before each time, until it fails. The next pause
/// starts when the step has returned. Gives the error of the last step.
async fn repeat_until_error<E>(mut step: impl AsyncFnMut() -> Result<(), E>, pause: Duration) -> E {
    loop {
        tokio::time::sleep(pause).await;
        if let Err(e) = step().await {
            return e;
        }
    }
}

/// What a run does after its calls, until a stop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// The run sends its last call again and again, with `pause` before each time, see
    /// [`remote::RemoteRun::repeat_pause`]. The stop ends it.
    Repeat { pause: Duration },
    /// The last call of the run is a [`Call::KeyDown`]: the run waits and keeps the key down.
    /// At the stop it sends [`Call::KeyUp`].
    KeyDown,
}

/// The phase of a run after its calls, which a stop after `epoch` ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct UntilStop {
    phase: Phase,
    /// A stop after this stop count ends the phase.
    epoch: u64,
}

impl UntilStop {
    /// The phase after the calls of `run`, which is queued at the stop count `stops`. `None`
    /// for a run without a repeat pause that does not end with a key down.
    fn of(run: &remote::RemoteRun, stops: u64) -> Option<Self> {
        let phase = match (run.repeat_pause, run.actions.last()) {
            (Some(pause), _) => Phase::Repeat { pause },
            (None, Some(Action::KeyDown(_))) => Phase::KeyDown,
            (None, _) => return None,
        };
        Some(Self {
            phase,
            epoch: stops,
        })
    }
}

/// Run the calls in order with `send`, see [`exec_all`], until a stop after `epoch`.
/// `Ok(false)`: stopped before all calls ran.
///
/// With `until_stop`, the run then has one more phase, which a stop after [`UntilStop::epoch`]
/// ends, also a stop that came while the calls ran. The calls have all run then, so the end is
/// `Ok(true)`. An error in this phase has `unsent: false`.
/// - [`Phase::Repeat`]: the last call is sent again and again, see [`repeat_until_error`]. The
///   calls before the last one prepare it, for example a power on, and run once.
/// - [`Phase::KeyDown`]: the run waits for the stop and then sends [`Call::KeyUp`]. After a
///   stop that came while the calls ran, the key up follows the key down at once.
async fn exec_run(
    calls: Vec<Call>,
    until_stop: Option<UntilStop>,
    stop: watch::Receiver<u64>,
    epoch: Option<u64>,
    mut send: impl AsyncFnMut(Call) -> Result<(), ratv::Error>,
) -> Result<bool, RunError> {
    let later = until_stop.map(|UntilStop { phase, epoch }| {
        let again = match phase {
            Phase::Repeat { .. } => calls.last().cloned(),
            Phase::KeyDown => None,
        };
        (phase, epoch, again, stop.clone())
    });
    let first = exec_all(calls, async |call| send(call).await);
    match until_stopped(first, stop, epoch).await {
        Some(result) => result?,
        None => return Ok(false),
    }
    let Some((phase, epoch, again, stop)) = later else {
        return Ok(true);
    };
    let error = match (phase, again) {
        (Phase::Repeat { pause }, Some(call)) => {
            let steps = repeat_until_error(async || send(call.clone()).await, pause);
            until_stopped(steps, stop, Some(epoch)).await
        }
        // No call to send again.
        (Phase::Repeat { .. }, None) => None,
        (Phase::KeyDown, _) => {
            stopped(stop, Some(epoch)).await;
            send(Call::KeyUp).await.err()
        }
    };
    error.map_or(Ok(true), |error| {
        Err(RunError {
            error,
            unsent: false,
        })
    })
}

/// Run the planned calls of a command until a stop, see [`exec_run`].
/// `no_tv`: nothing was sent when the calls could not be planned.
async fn exec_prepared(
    prepared: Result<(AppleTv, Vec<Call>), ServiceError>,
    no_tv: bool,
    until_stop: Option<UntilStop>,
    stop: watch::Receiver<u64>,
    epoch: Option<u64>,
) -> ExecEnd {
    match prepared {
        // Dropping the run releases held keys.
        Ok((tv, calls)) => {
            let mut sender = Sender::new(tv);
            let send = async |call| sender.exec(call).await;
            match exec_run(calls, until_stop, stop, epoch, send).await {
                Ok(done) => ExecEnd::of(Ok(done), false),
                Err(e) => ExecEnd {
                    missing: matches!(e.error, ratv::Error::NotConnected(_)),
                    timed_out: crate::errors::timed_out(&e.error),
                    unsent: e.unsent,
                    result: Err(ServiceError::from(e.error)),
                },
            }
        }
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
    /// A stop after `start.epoch` stops the run; without it the run cannot be stopped.
    /// The phase in `start.until_stop` ends at each stop after its own epoch, see
    /// [`Self::stop_runs`].
    /// Sets [`RunEnd::first_error`] if nothing of a first try was sent (no connection, or see
    /// [`exec_all`]), a new connection can help and there is time left. That error is then
    /// logged at info, not warn.
    fn run_command<C>(
        &mut self,
        name: &'static str,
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
                debug!("[{}] {} -> {calls:?}", self.cfg.name, name);
                Expect::from_calls(calls)
            }
            Err(_) => Expect::default(),
        };
        let until_stop = start.until_stop;
        let fut = async move {
            let end = exec_prepared(prepared, no_tv, until_stop, stop, epoch).await;
            (end, guard)
        };
        ctx.spawn(fut.into_span(self), move |(exec, guard), act, ctx| {
            let ExecEnd {
                result,
                unsent,
                missing,
                timed_out,
            } = exec;
            let stays_missing = stays_missing(
                missing,
                act.generation == generation && act.tv.is_some(),
                act.joining(),
            );
            let send_again = sends_again(unsent, stays_missing, start, start.queued.elapsed());
            let (ok, error) = match result {
                Ok(true) => (true, None),
                Ok(false) => {
                    let reason = Skip::Stopped;
                    info!("[{}] {name} {reason}", act.cfg.name);
                    // Not ok: the device state after a partial run is not known.
                    (false, None)
                }
                Err(e) => {
                    act.log_failure(name, &e, send_again);
                    (false, Some(e))
                }
            };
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
            let first_error = error.filter(|_| send_again);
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
                name,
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
        LONG, Run, Slot, Step, command, connected_with_running_command, connecting_actor,
        idle_actor, local, status_and_want, step, task, waiting_commands,
    };
    use crate::device::{DeviceAddr, DeviceMsg, VoiceStart, VoiceToken};
    use crate::entities::command::EntityCommand;
    use crate::test_support::until_async_within;
    use ratv::mrp::NowPlaying;
    use serde_json::Value;
    use std::sync::atomic::Ordering;

    /// A key press: check the command and plan its calls.
    #[tokio::test]
    async fn alloc_command_parse_and_plan() {
        local(async {
            let actor = idle_actor("alloc-command");
            let play = EntityCommand::of(EntityKind::MediaPlayer, "play_pause", Value::Null);
            let key = EntityCommand::of(
                EntityKind::Remote,
                "send_cmd",
                serde_json::json!({ "command": "CURSOR_UP" }),
            );
            let counts = actor
                .send(Run(move |act: &mut AppleTvActor| {
                    act.s.power = Power::On;
                    let mut count = |cmd: &EntityCommand| {
                        // Each run needs its own command, as the library gives it. The clones
                        // are made before the count: the warm-up run and the counted runs.
                        let runs = crate::util::alloc_count::RUNS as usize + 1;
                        let mut cmds = vec![cmd.clone(); runs];
                        let (calls, allocs) = crate::util::alloc_count::measure(|| {
                            let cmd = cmds.pop().expect("a command for each run");
                            let (_, run) = cmd.parse().expect("a run");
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

    /// A sequence with a repeat count sends the whole sequence that many times.
    /// With a delay, a sleep comes before each press except the first.
    #[tokio::test]
    async fn a_repeat_sends_the_whole_sequence_again() {
        local(async {
            let actor = idle_actor("sequence-order");
            let plan = |delay: u64| {
                let params = serde_json::json!({
                    "sequence": ["CURSOR_UP", "CURSOR_DOWN"],
                    "repeat": 2,
                    "delay": delay,
                });
                let run = command(EntityKind::Remote, "send_cmd_sequence", params).run;
                actor.send(Run(move |act: &mut AppleTvActor| {
                    act.s.power = Power::On;
                    act.plan(&run).expect("plan")
                }))
            };
            let (up, down) = (Call::Press(Key::Up), Call::Press(Key::Down));
            let order = vec![up.clone(), down.clone(), up, down];
            assert_eq!(order, plan(0).await.expect("send"));
            let sleep = Call::Sleep(Duration::from_millis(100));
            let mut with_delay = Vec::with_capacity(7);
            for call in order {
                if !with_delay.is_empty() {
                    with_delay.push(sleep.clone());
                }
                with_delay.push(call);
            }
            assert_eq!(with_delay, plan(100).await.expect("send"));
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
            let actor = idle_actor("unlisted");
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
                    .map(|msg| act.refuse_unlisted(&msg.run))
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
            until_stop: None,
            hold: None,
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
            let actor = idle_actor("send-again");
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
            let actor = idle_actor("disconnect-skip");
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
            actor.send(DeviceMsg::Disconnect).await.unwrap();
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
            let actor = idle_actor("disconnect-same-run");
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
            // Queued at once. The answer is not read.
            drop(actor.send(cmd));
            actor.do_send(DeviceMsg::Disconnect);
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
            let actor = idle_actor("disconnect-resend");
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
            actor.send(DeviceMsg::Disconnect).await.unwrap();
            actor.send(DeviceMsg::Connect).await.unwrap();
            // Without a real connection the command fails and waits to be sent again.
            actor
                .send(Run(|act: &mut AppleTvActor| act.end_mrp_join()))
                .await
                .unwrap();
            // Part of the time check: the failed command waits `SEND_AGAIN_DELAY` to be sent again.
            tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
            // Like a lost connection.
            let connects = actor
                .send(Run(|act: &mut AppleTvActor| {
                    act.set_status(DeviceStatus::Disconnected);
                    act.connects
                }))
                .await
                .unwrap();
            until_async_within(
                "the connect of the second try",
                SEND_AGAIN_DELAY,
                async || {
                    actor
                        .send(Run(|act: &mut AppleTvActor| act.connects))
                        .await
                        .unwrap()
                },
                |&now| now > connects,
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
            let actor = idle_actor("disconnect-waited");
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
            actor.send(DeviceMsg::Disconnect).await.unwrap();
            actor.send(DeviceMsg::Connect).await.unwrap();
            // Like a lost connection.
            let connects = actor
                .send(Run(|act: &mut AppleTvActor| {
                    act.set_status(DeviceStatus::Disconnected);
                    act.connects
                }))
                .await
                .unwrap();
            until_async_within(
                "the connect of the second try",
                SEND_AGAIN_DELAY,
                async || {
                    actor
                        .send(Run(|act: &mut AppleTvActor| act.connects))
                        .await
                        .unwrap()
                },
                |&now| now > connects,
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
            let actor = idle_actor("disconnect-reconnect");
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
            actor.do_send(DeviceMsg::Disconnect);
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
            let actor = idle_actor("command-order");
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
        let actor = idle_actor(name);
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
            let actor = idle_actor("fast-order");
            joining(&actor).await;
            // Queued at once. The answers are not read.
            drop(actor.send(key()));
            drop(actor.send(command(EntityKind::MediaPlayer, "play_pause", Value::Null)));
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
            let actor = idle_actor("new-ends-waiting");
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

    #[tokio::test(start_paused = true)]
    async fn voice_command_does_not_end_a_run() {
        local(async {
            let actor = idle_actor("voice-keeps-run");
            joining(&actor).await;
            actor.send(sequence()).await.unwrap().expect("accepted");
            let voice = VoiceStart {
                token: VoiceToken::next(),
                session_id: 1,
                events: tokio::sync::mpsc::unbounded_channel().0,
            };
            actor.send(voice).await.unwrap().expect("accepted");
            // Time for a stop of the run that must not come.
            tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
            assert_eq!((0, false), queue(&actor).await, "the run holds the lock");
        })
        .await;
    }

    /// A new command ends a long run that waits to be sent again.
    #[tokio::test(start_paused = true)]
    async fn new_command_ends_a_run_that_waits_to_be_sent_again() {
        local(async {
            let actor = idle_actor("new-ends-send-again");
            joining(&actor).await;
            actor.send(sequence()).await.unwrap().expect("accepted");
            actor
                .send(Run(|act: &mut AppleTvActor| act.end_mrp_join()))
                .await
                .unwrap();
            // Part of the time check: without a real connection the run fails and waits
            // `SEND_AGAIN_DELAY` to be sent again.
            tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
            assert_eq!((0, false), queue(&actor).await, "waits to be sent again");
            // A new join lets the new command wait.
            joining(&actor).await;
            actor.send(key()).await.unwrap().expect("accepted");
            // Part of the time check: the new command ends the wait before `SEND_AGAIN_DELAY` is
            // over.
            tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
            assert_eq!((1, true), queue(&actor).await, "ended before the delay");
        })
        .await;
    }

    /// A new command ends a long run that waits for the reconnect to be sent again.
    #[tokio::test(start_paused = true)]
    async fn new_command_ends_a_run_that_waits_for_the_reconnect() {
        local(async {
            let actor = idle_actor("new-ends-reconnect");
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
            actor.send(key()).await.unwrap().expect("accepted");
            // Part of the time check: the new command ends the wait long before the join ends.
            tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
            assert_eq!((1, true), queue(&actor).await, "ended before the join");
        })
        .await;
    }

    /// Without a connection and without a connect, the command fails at once.
    #[tokio::test]
    async fn command_without_a_connection_fails_at_once() {
        local(async {
            let actor = idle_actor("no-connection");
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
            let actor = idle_actor("config-reconnect");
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
                until_stop: None,
                hold: None,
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
            actor.send(DeviceMsg::UpdateConfig(cfg)).await.unwrap();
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
            let actor = idle_actor("disconnect-reason");
            let reasons = actor
                .send(Run(|act: &mut AppleTvActor| {
                    let start = Start {
                        queued: Instant::now(),
                        epoch: None,
                        until_stop: None,
                        hold: None,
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

    /// Sends a press-and-hold command and returns the answer of the actor.
    async fn press_and_hold(actor: &DeviceAddr, command: PressAndHold) -> Result<(), ServiceError> {
        let name = "send_cmd";
        actor
            .send(HoldCommand { name, command })
            .await
            .expect("send")
    }

    async fn hold(actor: &DeviceAddr, action: Action) -> Result<(), ServiceError> {
        press_and_hold(actor, PressAndHold::Hold(action)).await
    }

    /// What the actor keeps for the release, and its stop count.
    async fn hold_state(actor: &DeviceAddr) -> (Option<Held>, u64) {
        actor
            .send(Run(|act: &mut AppleTvActor| {
                (act.held.clone(), *act.stop.borrow())
            }))
            .await
            .unwrap()
    }

    /// The queue reaches `state` at once: before a wait of the actor ends.
    async fn queue_becomes(what: &str, actor: &DeviceAddr, state: (usize, bool)) {
        until_async_within(
            what,
            SEND_AGAIN_DELAY,
            async || queue(actor).await,
            |&now| now == state,
        )
        .await;
    }

    /// A hold of a command that runs once runs as a tap: the release has nothing to end, and it
    /// stops no run. The screensaver key is such a command.
    #[tokio::test(start_paused = true)]
    async fn hold_that_runs_once_keeps_nothing_for_the_release() {
        local(async {
            for (name, action) in [
                ("hold-once", Action::Play),
                ("hold-once-key", Action::Press(Key::Screensaver)),
            ] {
                let actor = idle_actor(name);
                joining(&actor).await;
                hold(&actor, action).await.expect("accepted");
                assert_eq!(
                    (0, false),
                    queue(&actor).await,
                    "{name}: the run has the lock"
                );
                let (held, stops) = hold_state(&actor).await;
                assert_eq!(None, held, "{name}");
                press_and_hold(&actor, PressAndHold::Release)
                    .await
                    .expect("ok");
                // Time for a stop of the run that must not come.
                tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
                assert_eq!((0, false), queue(&actor).await, "{name}: the run goes on");
                assert_eq!((None, stops), hold_state(&actor).await, "{name}");
            }
        })
        .await;
    }

    /// A hold of fast forward or rewind keeps the end action. The release runs it after the
    /// begin: it waits for the command lock.
    #[tokio::test(start_paused = true)]
    async fn release_ends_the_seek_of_a_hold() {
        local(async {
            for (name, begin, end) in [
                ("hold-ff", Action::FastForwardBegin, Action::FastForwardEnd),
                ("hold-rewind", Action::RewindBegin, Action::RewindEnd),
            ] {
                let actor = idle_actor(name);
                joining(&actor).await;
                hold(&actor, begin).await.expect("accepted");
                assert_eq!((0, false), queue(&actor).await, "{name}: the begin runs");
                let (held, _) = hold_state(&actor).await;
                assert_eq!(Some(Held::Seek { end }), held, "{name}");
                press_and_hold(&actor, PressAndHold::Release)
                    .await
                    .expect("ok");
                assert_eq!((1, false), queue(&actor).await, "{name}: the end waits");
                assert_eq!(None, hold_state(&actor).await.0, "{name}");
                // One release for each hold: a second one runs nothing.
                press_and_hold(&actor, PressAndHold::Release)
                    .await
                    .expect("ok");
                assert_eq!((1, false), queue(&actor).await, "{name}: no second end");
            }
        })
        .await;
    }

    /// A hold of a volume step or a skip starts a run that repeats. The release stops the
    /// repeat with a stop count. A run that has not sent its calls yet goes on, as a tap. A
    /// second release stops nothing.
    #[tokio::test(start_paused = true)]
    async fn release_stops_the_repeat_of_a_hold_and_not_its_first_calls() {
        local(async {
            for (name, action) in [
                ("hold-volume-up", Action::VolumeUp),
                ("hold-volume-down", Action::VolumeDown),
                ("hold-skip", Action::Skip(true)),
            ] {
                let actor = idle_actor(name);
                joining(&actor).await;
                hold(&actor, action).await.expect("accepted");
                assert_eq!(
                    (0, false),
                    queue(&actor).await,
                    "{name}: the run has the lock"
                );
                let (held, epoch) = hold_state(&actor).await;
                assert_eq!(Some(Held::Repeat { epoch }), held, "{name}");
                press_and_hold(&actor, PressAndHold::Release)
                    .await
                    .expect("ok");
                assert_eq!((None, epoch + 1), hold_state(&actor).await, "{name}");
                // Time for a stop of the run that must not come.
                tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
                assert_eq!((0, false), queue(&actor).await, "{name}: the run goes on");
                press_and_hold(&actor, PressAndHold::Release)
                    .await
                    .expect("ok");
                assert_eq!((None, epoch + 1), hold_state(&actor).await, "{name}");
            }
        })
        .await;
    }

    /// A hold of a key with a long press keeps the stop count of its run. The release adds one
    /// stop and keeps nothing. The run, which has not sent its calls yet, goes on. A second
    /// release adds no stop. That the run sends the key up at a stop is checked in
    /// `key_up_comes_at_the_stop_after_the_key_down`.
    #[tokio::test(start_paused = true)]
    async fn release_stops_the_run_of_a_key_hold() {
        local(async {
            for (name, action) in [
                ("hold-key", Action::Press(Key::Up)),
                ("hold-key-play-pause", Action::PlayPauseKey),
            ] {
                let actor = idle_actor(name);
                joining(&actor).await;
                hold(&actor, action).await.expect("accepted");
                assert_eq!(
                    (0, false),
                    queue(&actor).await,
                    "{name}: the run has the lock"
                );
                let (held, epoch) = hold_state(&actor).await;
                assert_eq!(Some(Held::Key { epoch }), held, "{name}");
                press_and_hold(&actor, PressAndHold::Release)
                    .await
                    .expect("ok");
                assert_eq!((None, epoch + 1), hold_state(&actor).await, "{name}");
                // Time for a stop of the run that must not come.
                tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
                assert_eq!((0, false), queue(&actor).await, "{name}: the run goes on");
                press_and_hold(&actor, PressAndHold::Release)
                    .await
                    .expect("ok");
                assert_eq!((None, epoch + 1), hold_state(&actor).await, "{name}");
            }
        })
        .await;
    }

    /// A new command while a key is held adds one stop and waits for the command lock, which
    /// the run of the hold still has. The release that comes later adds no stop. That the run
    /// sends the key up at a stop is checked in `key_up_comes_at_the_stop_after_the_key_down`.
    #[tokio::test(start_paused = true)]
    async fn new_command_ends_a_key_hold() {
        local(async {
            let actor = idle_actor("hold-key-then-command");
            joining(&actor).await;
            hold(&actor, Action::Press(Key::Select))
                .await
                .expect("accepted");
            let (held, epoch) = hold_state(&actor).await;
            assert_eq!(Some(Held::Key { epoch }), held);
            actor.send(key()).await.unwrap().expect("accepted");
            assert_eq!((1, false), queue(&actor).await, "the new command waits");
            assert_eq!((held, epoch + 1), hold_state(&actor).await);
            press_and_hold(&actor, PressAndHold::Release)
                .await
                .expect("ok");
            assert_eq!((None, epoch + 1), hold_state(&actor).await);
        })
        .await;
    }

    /// A key hold while another key is held: the first hold is ended with one stop, and the
    /// new run adds its own stop. The new hold keeps the stop count after both, and its run
    /// waits for the command lock, which the run of the first hold still has.
    #[tokio::test(start_paused = true)]
    async fn key_hold_after_a_key_hold_ends_the_first_one() {
        local(async {
            let actor = idle_actor("hold-key-twice");
            joining(&actor).await;
            hold(&actor, Action::Press(Key::Up))
                .await
                .expect("accepted");
            let (held, epoch) = hold_state(&actor).await;
            assert_eq!(Some(Held::Key { epoch }), held);
            assert_eq!(
                (0, false),
                queue(&actor).await,
                "the first run has the lock"
            );
            hold(&actor, Action::Press(Key::Down))
                .await
                .expect("accepted");
            let epoch = epoch + 2;
            assert_eq!((Some(Held::Key { epoch }), epoch), hold_state(&actor).await);
            assert_eq!((1, false), queue(&actor).await, "the second run waits");
        })
        .await;
    }

    /// The release of a repeat hold whose repeat was stopped by a new command does not stop
    /// the long run that came by then.
    #[tokio::test(start_paused = true)]
    async fn release_does_not_stop_a_later_long_run() {
        local(async {
            let actor = idle_actor("hold-then-sequence");
            joining(&actor).await;
            hold(&actor, Action::VolumeUp).await.expect("accepted");
            actor.send(sequence()).await.unwrap().expect("accepted");
            // The run of the hold has not sent its calls: it keeps the lock.
            assert_eq!((1, false), queue(&actor).await, "the sequence waits");
            let (_, stops) = hold_state(&actor).await;
            press_and_hold(&actor, PressAndHold::Release)
                .await
                .expect("ok");
            // Time for a stop of the sequence that must not come.
            tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
            assert_eq!((1, false), queue(&actor).await, "the sequence still waits");
            assert_eq!((None, stops), hold_state(&actor).await);
        })
        .await;
    }

    /// A hold that fails keeps nothing: its release is answered OK and runs nothing.
    #[tokio::test]
    async fn release_after_a_failed_hold_runs_nothing() {
        local(async {
            let actor = idle_actor("hold-failed");
            // Looks connected, without a handle: a command fails at once.
            actor
                .send(Run(|act: &mut AppleTvActor| {
                    act.want = true;
                    act.set_status(DeviceStatus::Connected);
                }))
                .await
                .unwrap();
            for action in [
                Action::FastForwardBegin,
                Action::VolumeUp,
                Action::Press(Key::Up),
                Action::Play,
            ] {
                let what = format!("{action:?}");
                assert_eq!(
                    Err(ServiceError::NotConnected),
                    hold(&actor, action).await,
                    "{what}"
                );
                let state = hold_state(&actor).await;
                assert_eq!(None, state.0, "{what}");
                assert_eq!(
                    Ok(()),
                    press_and_hold(&actor, PressAndHold::Release).await,
                    "{what}"
                );
                assert_eq!((0, true), queue(&actor).await, "{what}");
                assert_eq!(state, hold_state(&actor).await, "{what}");
            }
        })
        .await;
    }

    /// A new hold while a hold is kept ends the kept one first.
    #[tokio::test(start_paused = true)]
    async fn new_hold_ends_the_hold_before() {
        local(async {
            let actor = idle_actor("hold-twice");
            joining(&actor).await;
            hold(&actor, Action::FastForwardBegin)
                .await
                .expect("accepted");
            hold(&actor, Action::VolumeUp).await.expect("accepted");
            // The begin has the lock. The end and the volume run wait.
            assert_eq!((2, false), queue(&actor).await);
            let (held, epoch) = hold_state(&actor).await;
            assert_eq!(Some(Held::Repeat { epoch }), held);
        })
        .await;
    }

    /// When the connection closes, the hold is forgotten, and its repeat or its held key is
    /// stopped.
    #[tokio::test(start_paused = true)]
    async fn close_drops_the_hold_and_stops_its_repeat_or_key() {
        local(async {
            let actor = idle_actor("hold-close");
            for action in [Action::VolumeUp, Action::Press(Key::Up)] {
                joining(&actor).await;
                let what = format!("{action:?}");
                hold(&actor, action).await.expect("accepted");
                let (_, epoch) = hold_state(&actor).await;
                step(&actor, Step::Close).await;
                assert_eq!((None, epoch + 1), hold_state(&actor).await, "{what}");
            }

            joining(&actor).await;
            hold(&actor, Action::RewindBegin).await.expect("accepted");
            step(&actor, Step::Close).await;
            assert_eq!(None, hold_state(&actor).await.0);
        })
        .await;
    }

    /// The queue a short time after now: a run that was skipped has freed the command lock, and
    /// a run that waits to be sent again still holds it.
    async fn queue_soon(actor: &DeviceAddr) -> (usize, bool) {
        // Part of the time check: a run that is sent again holds the lock for
        // `SEND_AGAIN_DELAY` at least.
        tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
        queue(actor).await
    }

    /// A hold while a connect runs, and the connect fails: the hold is forgotten, and its run is
    /// not sent on a later connection. The release then has nothing to end.
    #[tokio::test(start_paused = true)]
    async fn run_of_a_hold_is_not_sent_after_a_failed_connect() {
        local(async {
            for (name, action) in [
                ("hold-connect-failed-seek", Action::FastForwardBegin),
                ("hold-connect-failed-repeat", Action::VolumeUp),
                ("hold-connect-failed-key", Action::Press(Key::Up)),
            ] {
                let actor = connecting_actor(name).await;
                hold(&actor, action).await.expect("accepted");
                assert_eq!(1, waiting_commands(&actor).await, "{name}: waits");
                assert!(hold_state(&actor).await.0.is_some(), "{name}");
                step(&actor, Step::ConnectFailed).await;
                assert_eq!(None, hold_state(&actor).await.0, "{name}");
                assert_eq!(
                    (0, true),
                    queue_soon(&actor).await,
                    "{name}: not sent again"
                );
                let release = press_and_hold(&actor, PressAndHold::Release).await;
                assert_eq!(Ok(()), release, "{name}");
                assert_eq!((0, true), queue(&actor).await, "{name}: no end");
            }
        })
        .await;
    }

    /// A tap while a connect runs, and the connect fails: it waits to be sent again. This is
    /// the difference to the run of a hold.
    #[tokio::test(start_paused = true)]
    async fn tap_is_sent_again_after_a_failed_connect() {
        local(async {
            let actor = connecting_actor("tap-connect-failed").await;
            actor.send(key()).await.unwrap().expect("accepted");
            step(&actor, Step::ConnectFailed).await;
            assert_eq!(
                (0, false),
                queue_soon(&actor).await,
                "waits to be sent again"
            );
        })
        .await;
    }

    /// The run of a hold waits behind another command, and the connection closes meanwhile:
    /// the run is not sent when it gets the lock.
    #[tokio::test(start_paused = true)]
    async fn run_of_a_hold_is_not_sent_after_a_close_while_it_waited() {
        local(async {
            let actor = idle_actor("hold-close-waiting");
            let guard = connected_with_running_command(&actor).await;
            joining(&actor).await;
            hold(&actor, Action::RewindBegin).await.expect("accepted");
            step(&actor, Step::Close).await;
            assert_eq!(None, hold_state(&actor).await.0);
            assert_eq!((1, false), queue(&actor).await, "waits for the lock");
            drop(guard);
            assert_eq!((0, true), queue_soon(&actor).await, "not sent again");

            // A hold after the close has a new id: its run is not skipped.
            joining(&actor).await;
            hold(&actor, Action::RewindBegin).await.expect("accepted");
            actor
                .send(Run(|act: &mut AppleTvActor| act.end_mrp_join()))
                .await
                .unwrap();
            assert_eq!(
                (0, false),
                queue_soon(&actor).await,
                "waits to be sent again"
            );
        })
        .await;
    }

    /// The run of a hold failed with nothing sent and waits [`SEND_AGAIN_DELAY`] to be sent
    /// again. The hold is dropped in that wait: the run is not sent again and frees the command
    /// lock, also while an MRP join runs. The run of a tap waits for that join.
    ///
    /// This reaches only the check after [`SEND_AGAIN_DELAY`]. The check after the wait for the
    /// connect is not reached: without a handle, a tap and the run of a hold free the lock
    /// there in the same way.
    #[tokio::test(start_paused = true)]
    async fn run_of_a_hold_is_not_sent_again_after_its_hold_was_dropped() {
        local(async {
            for (name, of_hold) in [("hold-dropped-send-again", true), ("tap-send-again", false)] {
                let actor = idle_actor(name);
                joining(&actor).await;
                if of_hold {
                    hold(&actor, Action::Press(Key::Up))
                        .await
                        .expect("accepted");
                } else {
                    actor.send(key()).await.unwrap().expect("accepted");
                }
                actor
                    .send(Run(|act: &mut AppleTvActor| act.end_mrp_join()))
                    .await
                    .unwrap();
                assert_eq!(
                    (0, false),
                    queue_soon(&actor).await,
                    "{name}: waits to be sent again"
                );
                // A new join: a run that is sent again waits for it.
                joining(&actor).await;
                actor
                    .send(Run(|act: &mut AppleTvActor| act.drop_hold()))
                    .await
                    .unwrap();
                // Part of the time check: the wait to be sent again is over.
                tokio::time::sleep(SEND_AGAIN_DELAY).await;
                assert_eq!((0, of_hold), queue(&actor).await, "{name}");
            }
        })
        .await;
    }

    /// A release while the begin of a seek hold still waits: the begin is still sent, and the
    /// end waits behind it. A close then drops only the begin, which carries the hold id.
    #[tokio::test(start_paused = true)]
    async fn release_before_the_begin_keeps_the_order_begin_then_end() {
        local(async {
            let actor = idle_actor("hold-release-waiting");
            let guard = connected_with_running_command(&actor).await;
            joining(&actor).await;
            hold(&actor, Action::FastForwardBegin)
                .await
                .expect("accepted");
            press_and_hold(&actor, PressAndHold::Release)
                .await
                .expect("ok");
            assert_eq!((2, false), queue(&actor).await, "begin and end wait");
            let skipped = actor
                .send(Run(|act: &mut AppleTvActor| {
                    let begin = Start {
                        hold: Some(act.last_hold),
                        ..Start::queued(None, act.disconnect_count())
                    };
                    let end = Start::queued(None, act.disconnect_count());
                    let released = (act.skip_reason(begin), act.skip_reason(end));
                    act.drop_hold();
                    (released, act.skip_reason(begin), act.skip_reason(end))
                }))
                .await
                .unwrap();
            assert_eq!(((None, None), Some(Skip::HoldDropped), None), skipped);
            drop(guard);
        })
        .await;
    }

    /// A run with a repeat pause gets a repeat phase with the pause and the stop count. A run
    /// that ends with a key down gets a key phase. Another run has no phase after its calls.
    #[test]
    fn phase_after_the_calls_of_a_run() {
        let pause = Duration::from_millis(300);
        let mut run = remote::RemoteRun::once(Action::VolumeUp);
        assert_eq!(None, UntilStop::of(&run, 7));
        run.repeat_pause = Some(pause);
        let phase = Phase::Repeat { pause };
        assert_eq!(Some(UntilStop { phase, epoch: 7 }), UntilStop::of(&run, 7));

        let run = remote::RemoteRun::once(Action::KeyDown(Key::Select));
        let phase = Phase::KeyDown;
        assert_eq!(Some(UntilStop { phase, epoch: 7 }), UntilStop::of(&run, 7));
        let run = remote::RemoteRun::once(Action::Press(Key::Select));
        assert_eq!(None, UntilStop::of(&run, 7));
    }

    /// A stop ends a long run that runs. It is answered OK also when nothing runs, and it does
    /// not end a single command.
    #[tokio::test(start_paused = true)]
    async fn stop_ends_a_long_run_only() {
        local(async {
            let actor = idle_actor("stop-send");
            let stop = || press_and_hold(&actor, PressAndHold::Stop);
            assert_eq!(Ok(()), stop().await, "nothing runs, not connected");
            assert_eq!((0, true), queue(&actor).await);

            joining(&actor).await;
            actor.send(sequence()).await.unwrap().expect("accepted");
            assert_eq!((0, false), queue(&actor).await, "the sequence has the lock");
            assert_eq!(Ok(()), stop().await);
            queue_becomes("the end of the sequence", &actor, (0, true)).await;

            actor.send(key()).await.unwrap().expect("accepted");
            assert_eq!(Ok(()), stop().await);
            // Time for a stop of the key that must not come.
            tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
            assert_eq!((0, false), queue(&actor).await, "the key goes on");
        })
        .await;
    }

    /// The pause starts when the step has returned, and the first step comes after a pause. A
    /// failed step ends the repeat.
    #[tokio::test(start_paused = true)]
    async fn repeat_pauses_after_each_step_and_ends_at_a_failed_step() {
        let pause = Duration::from_millis(300);
        let work = Duration::from_millis(100);
        let start = Instant::now();
        let mut times = Vec::new();
        let step = async || {
            times.push(start.elapsed().as_millis());
            // Fake delay: the time of one step.
            tokio::time::sleep(work).await;
            if times.len() == 3 {
                Err("failed")
            } else {
                Ok(())
            }
        };
        assert_eq!("failed", repeat_until_error(step, pause).await);
        assert_eq!(vec![300, 700, 1100], times);
        assert_eq!(
            1200,
            start.elapsed().as_millis(),
            "no pause after the error"
        );
    }

    /// The calls of a run, recorded by the fake step of [`exec_run`].
    type Calls = std::cell::RefCell<Vec<Call>>;

    /// The calls of a hold of a volume key while the Apple TV is off.
    fn on_and_press() -> Vec<Call> {
        vec![Call::TurnOn, Call::Press(Key::VolumeUp)]
    }

    const REPEAT: Option<UntilStop> = Some(UntilStop {
        phase: Phase::Repeat {
            pause: Duration::from_millis(300),
        },
        epoch: 0,
    });

    /// The calls of a hold of the Select key while the Apple TV is off.
    fn on_and_key_down() -> Vec<Call> {
        vec![Call::TurnOn, Call::KeyDown(Key::Select)]
    }

    /// The calls of [`on_and_key_down`] and the key up.
    fn on_key_down_and_up() -> Vec<Call> {
        vec![Call::TurnOn, Call::KeyDown(Key::Select), Call::KeyUp]
    }

    const KEY_DOWN: Option<UntilStop> = Some(UntilStop {
        phase: Phase::KeyDown,
        epoch: 0,
    });

    /// All calls run once, in order, and the key down is the last one. Then the run waits. At
    /// a stop it sends the key up and ends as done.
    #[tokio::test(start_paused = true)]
    async fn key_up_comes_at_the_stop_after_the_key_down() {
        let tx = watch::Sender::new(0u64);
        let calls = Calls::default();
        let step = async |call| {
            // Fake delay: the time of one call.
            tokio::time::sleep(Duration::from_millis(100)).await;
            calls.borrow_mut().push(call);
            Ok(())
        };
        let mut run = std::pin::pin!(exec_run(
            on_and_key_down(),
            KEY_DOWN,
            tx.subscribe(),
            None,
            step
        ));
        // Own limit: a time after the calls, in which the run must not end.
        let early = tokio::time::timeout(Duration::from_secs(60), &mut run);
        assert!(early.await.is_err(), "the key stays down");
        assert_eq!(on_and_key_down(), *calls.borrow());
        tx.send_modify(|n| *n += 1);
        let start = Instant::now();
        assert!(matches!(run.await, Ok(true)), "the end of a key hold is ok");
        assert_eq!(on_key_down_and_up(), *calls.borrow());
        assert_eq!(
            Duration::from_millis(100),
            start.elapsed(),
            "the run ends after the key up"
        );
    }

    /// A stop while the calls of a key hold run for the first time does not end them: the key
    /// down is sent, and the key up follows at once.
    #[tokio::test(start_paused = true)]
    async fn stop_before_the_key_down_gives_key_down_and_then_key_up() {
        let tx = watch::Sender::new(0u64);
        let calls = Calls::default();
        let step = async |call| {
            // Fake delay: the time of one call.
            tokio::time::sleep(Duration::from_millis(100)).await;
            calls.borrow_mut().push(call);
            Ok(())
        };
        let release = async {
            // Only orders the steps: the stop comes while the first call runs.
            tokio::time::sleep(Duration::from_millis(50)).await;
            tx.send_modify(|n| *n += 1);
        };
        let start = Instant::now();
        let run = exec_run(on_and_key_down(), KEY_DOWN, tx.subscribe(), None, step);
        let (end, ()) = tokio::join!(run, release);
        assert!(matches!(end, Ok(true)), "{end:?}");
        assert_eq!(on_key_down_and_up(), *calls.borrow());
        assert_eq!(Duration::from_millis(300), start.elapsed(), "no wait");

        // A stop from before the run: the same.
        calls.borrow_mut().clear();
        let step = async |call| {
            calls.borrow_mut().push(call);
            Ok(())
        };
        let end = exec_run(on_and_key_down(), KEY_DOWN, tx.subscribe(), None, step).await;
        assert!(matches!(end, Ok(true)), "{end:?}");
        assert_eq!(on_key_down_and_up(), *calls.borrow());
    }

    /// A failed key down ends the run: no key up is sent. A failed key up ends the run as an
    /// error of which something was sent, so the run is not sent again.
    #[tokio::test(start_paused = true)]
    async fn failed_key_down_or_key_up_ends_the_run() {
        // The stop has come, so the run does not wait after the key down.
        let tx = watch::Sender::new(1u64);
        let calls = Calls::default();
        let fails = |failing: Call| {
            let calls = &calls;
            async move |call: Call| {
                calls.borrow_mut().push(call.clone());
                if call == failing {
                    Err(ratv::Error::Closed)
                } else {
                    Ok(())
                }
            }
        };
        let step = fails(Call::KeyDown(Key::Select));
        let end = exec_run(on_and_key_down(), KEY_DOWN, tx.subscribe(), None, step).await;
        let error = end.expect_err("the key down fails");
        assert!(!error.unsent, "the power on was sent");
        assert_eq!(on_and_key_down(), *calls.borrow());

        // The key down is the first call: nothing was sent.
        calls.borrow_mut().clear();
        let step = fails(Call::KeyDown(Key::Select));
        let only_key = vec![Call::KeyDown(Key::Select)];
        let end = exec_run(only_key.clone(), KEY_DOWN, tx.subscribe(), None, step).await;
        assert!(end.expect_err("the key down fails").unsent);
        assert_eq!(only_key, *calls.borrow());

        calls.borrow_mut().clear();
        let step = fails(Call::KeyUp);
        let end = exec_run(only_key, KEY_DOWN, tx.subscribe(), None, step).await;
        let error = end.expect_err("the key up fails");
        assert!(!error.unsent, "the key down was sent");
        assert!(matches!(error.error, ratv::Error::Closed));
        assert_eq!(
            vec![Call::KeyDown(Key::Select), Call::KeyUp],
            *calls.borrow()
        );
    }

    /// All calls run once, in order. Then only the last call repeats, until a stop: the run
    /// ends as done.
    #[tokio::test(start_paused = true)]
    async fn repeat_sends_all_calls_once_and_then_the_last_call() {
        let tx = watch::Sender::new(0u64);
        let calls = Calls::default();
        let step = async |call| {
            calls.borrow_mut().push(call);
            Ok(())
        };
        let mut run = std::pin::pin!(exec_run(on_and_press(), REPEAT, tx.subscribe(), None, step));
        // Own limit: the time of two steps of the repeat, in which the run must not end.
        let early = tokio::time::timeout(Duration::from_millis(700), &mut run);
        assert!(early.await.is_err(), "the repeat goes on");
        let press = Call::Press(Key::VolumeUp);
        assert_eq!(
            vec![Call::TurnOn, press.clone(), press.clone(), press],
            *calls.borrow()
        );
        tx.send_modify(|n| *n += 1);
        assert!(matches!(run.await, Ok(true)), "a stop of the repeat is ok");
        assert_eq!(4, calls.borrow().len());
    }

    /// A stop while the calls of a hold run for the first time does not end them: all calls
    /// run, nothing repeats, and the run ends as done.
    #[tokio::test(start_paused = true)]
    async fn stop_before_the_repeat_does_not_end_the_first_calls() {
        let tx = watch::Sender::new(0u64);
        let calls = Calls::default();
        let step = async |call| {
            // Fake delay: the time of one call.
            tokio::time::sleep(Duration::from_millis(100)).await;
            calls.borrow_mut().push(call);
            Ok(())
        };
        let release = async {
            // Only orders the steps: the stop comes while the first call runs.
            tokio::time::sleep(Duration::from_millis(50)).await;
            tx.send_modify(|n| *n += 1);
        };
        let run = exec_run(on_and_press(), REPEAT, tx.subscribe(), None, step);
        let (end, ()) = tokio::join!(run, release);
        assert!(matches!(end, Ok(true)), "{end:?}");
        assert_eq!(on_and_press(), *calls.borrow());

        // A stop from before the run: the same.
        calls.borrow_mut().clear();
        let step = async |call| {
            calls.borrow_mut().push(call);
            Ok(())
        };
        let end = exec_run(on_and_press(), REPEAT, tx.subscribe(), None, step).await;
        assert!(matches!(end, Ok(true)), "{end:?}");
        assert_eq!(on_and_press(), *calls.borrow());
    }

    /// A long run without a repeat ends at a stop before all calls ran, as not done.
    #[tokio::test(start_paused = true)]
    async fn stop_ends_the_calls_of_a_long_run() {
        let tx = watch::Sender::new(1u64);
        let calls = Calls::default();
        let step = async |call| {
            calls.borrow_mut().push(call);
            Ok(())
        };
        let end = exec_run(on_and_press(), None, tx.subscribe(), Some(0), step).await;
        assert!(matches!(end, Ok(false)), "{end:?}");
        assert!(calls.borrow().is_empty());
    }

    /// An error in the repeat ends the run. Something was sent, so it is not sent again.
    #[tokio::test(start_paused = true)]
    async fn error_in_the_repeat_ends_the_run() {
        let tx = watch::Sender::new(0u64);
        let calls = Calls::default();
        let step = async |call| {
            calls.borrow_mut().push(call);
            if calls.borrow().len() == 4 {
                Err(ratv::Error::NotConnected(Protocol::Mrp))
            } else {
                Ok(())
            }
        };
        let end = exec_run(on_and_press(), REPEAT, tx.subscribe(), None, step).await;
        let error = end.expect_err("the fourth call fails");
        assert!(!error.unsent);
        assert!(matches!(error.error, ratv::Error::NotConnected(_)));
        assert_eq!(4, calls.borrow().len());

        // The same error at the first call: nothing was sent.
        let step = async |_| Err(ratv::Error::NotConnected(Protocol::Mrp));
        let end = exec_run(on_and_press(), REPEAT, tx.subscribe(), None, step).await;
        assert!(end.expect_err("the first call fails").unsent);
    }

    /// A run without calls ends at once, also with a repeat.
    #[tokio::test(start_paused = true)]
    async fn repeat_without_calls_ends_at_once() {
        let tx = watch::Sender::new(0u64);
        let step =
            async |call: Call| -> Result<(), ratv::Error> { panic!("no call to run: {call:?}") };
        let start = Instant::now();
        let end = exec_run(Vec::new(), REPEAT, tx.subscribe(), None, step).await;
        assert!(matches!(end, Ok(true)), "{end:?}");
        assert_eq!(Duration::ZERO, start.elapsed());
    }

    /// A stop ends a repeat, in a pause or in a step, and no step runs after it.
    #[tokio::test(start_paused = true)]
    async fn stop_ends_a_repeat() {
        let pause = Duration::from_millis(300);
        let tx = watch::Sender::new(0u64);
        let steps = std::cell::Cell::new(0u32);
        let step = async || {
            steps.set(steps.get() + 1);
            Ok::<(), ()>(())
        };
        let mut run = std::pin::pin!(until_stopped(
            repeat_until_error(step, pause),
            tx.subscribe(),
            Some(0)
        ));
        // Own limit: the time of two steps, in which the repeat must not end. The third pause
        // runs at its end.
        let early = tokio::time::timeout(Duration::from_millis(700), &mut run);
        assert!(early.await.is_err(), "the repeat goes on");
        assert_eq!(2, steps.get());
        tx.send_modify(|n| *n += 1);
        assert_eq!(None, run.await, "stopped in the pause");
        // Time for a step that must not come.
        tokio::time::sleep(pause * 3).await;
        assert_eq!(2, steps.get());

        // A stop in a step: the step is dropped before its end.
        let (started, ended) = (std::cell::Cell::new(0u32), std::cell::Cell::new(0u32));
        let slow = async || {
            started.set(started.get() + 1);
            // Fake delay: the time of one step.
            tokio::time::sleep(Duration::from_millis(100)).await;
            ended.set(ended.get() + 1);
            Ok::<(), ()>(())
        };
        let mut run = std::pin::pin!(until_stopped(
            repeat_until_error(slow, pause),
            tx.subscribe(),
            Some(1)
        ));
        // Own limit: the first pause and half of the first step, in which the repeat must not
        // end.
        let early = tokio::time::timeout(Duration::from_millis(350), &mut run);
        assert!(early.await.is_err(), "the step runs");
        assert_eq!((1, 0), (started.get(), ended.get()));
        tx.send_modify(|n| *n += 1);
        assert_eq!(None, run.await, "stopped in the step");
        // Time for the end of the step or a new step that must not come.
        tokio::time::sleep(pause * 3).await;
        assert_eq!((1, 0), (started.get(), ended.get()));
    }
}
