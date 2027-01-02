// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Commands of the Remote: checks, the command queue, the run and the retry.

use super::connect::{FIRST_STATE_WAIT, connect_ended};
use super::holds::{
    Held, HoldExit, HoldId, LostEnd, LostEnds, PowerRead, WakeEnds, releases_on_newer_handle,
};
use super::{AppleTvActor, COMMAND_MAX_WAIT, Ctx, IntoSpan, PAIRING_INVALID, SEND_AGAIN_DELAY};
use crate::apple_music::browse::{Learned, SessionStart};
use crate::device::commands::{Call, CallError, Planner, RunError, Seek, Sender, exec_all};
use crate::device::state::{Dirty, Power};
use crate::device::{Command, DeviceStatus, HoldCommand};
use crate::entities::media_player::Action;
use crate::entities::remote::{HoldKind, PressAndHold};
use crate::entities::{EntityKind, remote};
use crate::errors::ServiceError;
use log::{Level, debug, info, log, warn};
use ratv::{AppleTv, Key};
use std::convert::Infallible;
use std::time::Duration;
use tokio::sync::{oneshot, watch};
use tokio::time::Instant;

impl AppleTvActor {
    /// Turn checked command parameters into calls, with the current device state. The whole
    /// list of actions is planned `run.repeat` times, see [`remote::RemoteRun::repeat`].
    /// A plan that fails for an app that is not in the app list sets [`Self::app_missing`].
    fn plan(&mut self, run: &remote::RemoteRun) -> Result<Vec<Call>, ServiceError> {
        // Kept only if the plan succeeds.
        let mut seek = self.seek;
        let mut planner = Planner {
            s: &self.s,
            seek: &mut seek,
            power: self.expected_power.unwrap_or(self.s.power),
            muted: self.expected_mute.or(self.s.muted),
            volume_due: self.volume_due(),
            app_missing: false,
            music: self.play_tokens(),
        };
        self.app_missing = false;
        let capacity = plan_capacity(run.actions.len(), run.repeat as usize, !run.delay.is_zero());
        let mut calls = Vec::with_capacity(capacity);
        for i in 0..run.repeat {
            for (j, action) in run.actions.iter().enumerate() {
                if !run.delay.is_zero() && (i > 0 || j > 0) {
                    calls.push(Call::Sleep(run.delay));
                }
                if let Err(e) = planner.plan(action, &mut calls) {
                    self.app_missing = planner.app_missing;
                    return Err(e);
                }
            }
        }
        self.seek = seek;
        let channel_keys = calls.iter().filter(|call| is_channel_key(call)).count();
        if channel_keys > 0 {
            self.s.channel_keys_sent(channel_keys);
        }
        Ok(calls)
    }
}

/// True if the call presses or holds a channel key.
const fn is_channel_key(call: &Call) -> bool {
    matches!(
        call,
        Call::Press(Key::PageUp | Key::PageDown)
            | Call::KeyDown(Key::PageUp | Key::PageDown)
            | Call::Hold(Key::PageUp | Key::PageDown, _)
    )
}

impl AppleTvActor {
    /// MRP is open and its volume channel is younger than [`FIRST_STATE_WAIT`]: the first
    /// volume capabilities of the connection can still come.
    fn volume_due(&self) -> bool {
        self.volume.is_some()
            && self
                .volume_at
                .is_some_and(|at| at.elapsed() < FIRST_STATE_WAIT)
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
    /// [`Action::ClearImageCache`] runs here, at once and one time, and leaves the run: a
    /// command with other actions runs as without it.
    // Answered when this returns. A future answer can be lost when a `Stop` comes in the same
    // mailbox run.
    pub(super) fn command(
        &mut self,
        mut msg: Command,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), ServiceError> {
        if take_clear_image_cache(&mut msg.run) {
            self.clear_image_cache(msg.name, ctx);
            // With no other action, no command is sent: no connect and no run start.
            if msg.run.actions.is_empty() {
                return Ok(());
            }
        }
        self.queue_command(msg, Queued::Command, ctx).map(drop)
    }
}

/// Remove each [`Action::ClearImageCache`] from the run. Returns `true` if there was one.
fn take_clear_image_cache(run: &mut remote::RemoteRun) -> bool {
    let before = run.actions.len();
    run.actions.retain(|a| *a != Action::ClearImageCache);
    run.actions.len() != before
}

impl AppleTvActor {
    /// [`Self::command`], also for the begin of a hold that is kept ([`Queued::HoldBegin`]).
    /// Gives the start values of the run.
    fn queue_command(
        &mut self,
        msg: Command,
        queued: Queued,
        ctx: &mut Ctx<Self>,
    ) -> Result<Start, ServiceError> {
        let Command { kind, name, run } = msg;
        // A command for a full queue is answered before a connect starts.
        if let Err(e) = self.holds.admit() {
            // This command gets an OK answer, so this line is the only warning.
            warn!("[{}] {} not sent: {e}", self.cfg.name, name);
            return Err(e);
        }
        self.connect_for_command(ctx);
        // After the start of a connect, which can close an old connection first.
        let hold = match queued {
            Queued::Command => None,
            Queued::HoldBegin => Some(self.holds.new_hold()),
        };
        self.start_run(kind, name, run, hold, ctx)
    }

    /// Stop the long remote runs that run or wait, and the repeat or the held key of the run of
    /// a hold: raise [`Stops::all`]. Each new command does this, and also the release of a repeat
    /// hold or a key hold, a `Stop` of the Remote, a `Disconnect`, and a close of the connection
    /// with a repeat hold or a key hold kept. A close for a failed connect that the driver retries
    /// at once does not, while the run of the hold has not started.
    ///
    /// A `Disconnect` stops them so that a long run sends nothing while the Remote sleeps. A
    /// close without such a hold does not: after a lost connection, a long run of which nothing
    /// was sent is sent again, see [`Self::send_again`]. A standby found with its end stops only
    /// the runs that send, see [`Self::stop_sends`].
    pub(super) fn stop_runs(&self) {
        self.stop.send_modify(|s| s.all = s.all.wrapping_add(1));
    }

    /// Stop the long remote runs that send, and the repeat or the held key of a run of a hold
    /// that started: raise [`Stops::sends`]. A [`StandbyEnded`] does this. A long run that waits
    /// for the connect, for the command lock or to be sent once more is not stopped: when it
    /// starts, it reads the new count.
    ///
    /// [`StandbyEnded`]: crate::device::DeviceMsg::StandbyEnded
    pub(super) fn stop_sends(&self) {
        self.stop.send_modify(|s| s.sends = s.sends.wrapping_add(1));
    }

    /// Runs a press-and-hold command of the remote entity or the media player. A hold of each
    /// of them is a run of the remote entity.
    pub(super) fn hold_command(
        &mut self,
        msg: HoldCommand,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), ServiceError> {
        let HoldCommand { name, command } = msg;
        match command {
            PressAndHold::Hold(action) => self.hold(name, action, ctx),
            PressAndHold::Release => {
                self.release(ctx);
                Ok(())
            }
            PressAndHold::Stop => {
                self.stop_runs();
                Ok(())
            }
        }
    }

    /// Start the hold of a button with `action`, see [`HoldKind`]. [`Self::holds`] keeps what
    /// the release must end, if the hold started. A hold that is kept gets an id, and its run
    /// carries the id: the run is not sent after a close of the connection, see
    /// [`Self::end_hold`]. A close for a failed connect that the driver retries at once is no
    /// such close.
    fn hold(
        &mut self,
        name: &'static str,
        action: Action,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), ServiceError> {
        // The library sends the release of a hold before the next hold. A hold that is still
        // kept is ended here, so that it cannot run on.
        self.release(ctx);
        let kind = HoldKind::of(&action);
        match kind {
            HoldKind::Once => {
                let run = remote::RemoteRun::once(action);
                self.command(Command::remote(name, run), ctx)
            }
            HoldKind::Key(key) => self.hold_key(name, key, ctx),
            HoldKind::Seek(seek) => {
                let run = remote::RemoteRun::once(action);
                self.queue_command(Command::remote(name, run), Queued::HoldBegin, ctx)?;
                self.holds.keep(Held::Seek(seek));
                Ok(())
            }
            HoldKind::Repeat { pause } => {
                let mut run = remote::RemoteRun::once(action);
                run.repeat_pause = Some(pause);
                let start =
                    self.queue_command(Command::remote(name, run), Queued::HoldBegin, ctx)?;
                // The epoch of the repeat of the run itself: the next stop ends the repeat.
                if let Some(UntilStop { epoch, .. }) = start.until_stop {
                    self.holds.keep(Held::Repeat { epoch });
                }
                Ok(())
            }
        }
    }

    /// Start the hold of a key with a long press, see [`HoldKind::Key`]. The run sends the key
    /// down, waits for the next stop, sends the key up and then frees the command lock, see
    /// [`Phase::KeyDown`]. The run owns the held key, so [`Self::holds`] keeps only its epoch
    /// and the key.
    fn hold_key(
        &mut self,
        name: &'static str,
        key: Key,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), ServiceError> {
        let run = remote::RemoteRun::once(Action::KeyDown(key));
        let start = self.queue_command(Command::remote(name, run), Queued::HoldBegin, ctx)?;
        // The epoch of the run itself: the next stop releases the key.
        if let Some(UntilStop { epoch, .. }) = start.until_stop {
            self.holds.keep(Held::Key { epoch, key });
        }
        Ok(())
    }

    /// The release of the library: end what the hold of a button started, see
    /// [`Self::end_hold`] with [`HoldExit::Release`].
    fn release(&mut self, ctx: &mut Ctx<Self>) {
        self.end_hold(HoldExit::Release, ctx);
    }

    /// End the kept hold of a button, see [`Held`], at `exit`. Each exit of a hold goes through
    /// here, and nothing else ends the kept hold of [`Self::holds`]: this runs what
    /// [`HoldBook::end`] gives. Does nothing to the hold when nothing is kept: the hold ran once,
    /// it did not start, or it ended before.
    ///
    /// Each end that a hold leaves on the device, the key up of a key hold and the end of a
    /// fast forward or rewind, goes out through the lost ends ([`HoldBook::lost`]) when the run of
    /// the hold cannot send it. The end of a seek hold always goes this way.
    ///
    /// While connected or connecting ([`HoldExit::Release`], [`HoldExit::Disconnect`]):
    /// - Repeat or key hold: its run is stopped, see [`HoldEnd::stop_run`]. The run stops its
    ///   repeat, or sends the key up. A [`Disconnect`] stops all long runs before it ends the hold,
    ///   and that stop also stops this run.
    /// - Seek hold: its end waits behind the begin, see [`Self::queue_seek_end`], and then goes
    ///   into the lost ends, which are sent at once. So the end is never skipped, it is not planned
    ///   and does not turn the Apple TV on, and an end that may not have reached the Apple TV stays
    ///   in the set. When the begin was not sent, the end does nothing on the device. As the
    ///   planner does for an end action, it clears [`Self::seek`] when that is the same seek, see
    ///   [`Self::seek_end_waited`].
    ///
    /// It starts no connect, and it does not change whether a connection is wanted: the release
    /// also comes when the Remote is gone. A [`Disconnect`] while connected ends the hold before
    /// its wait for the command lock, because the release of the library can come after the
    /// close. The seek end then waits for the lock before the [`Disconnect`] does.
    ///
    /// At a standby found with its end ([`HoldExit::StandbyEnded`]), the hold ends as at a
    /// [`Disconnect`], but only when the run of the hold has started, see [`HoldBook::end`].
    /// [`Self::stop_sends`] runs before it and stops the repeat or the held key of that run, so
    /// [`HoldEnd::stop_run`] is `false`. A hold whose begin waits, or whose run waits to be sent
    /// once more, stays kept: the button that woke the Remote goes on, and its release ends it.
    ///
    /// At a close ([`HoldExit::Close`]: lost connection, failed connect, [`Disconnect`] while a
    /// connect runs, reconnect for a new configuration), the hold is forgotten (the close for a
    /// failed connect that the driver retries at once keeps a hold whose run has not started, see
    /// below):
    /// - The begin of each hold up to now is not sent after this, see [`Skip::HoldDropped`]: a run
    ///   that still waits for a connect or for the command before it, and a run that waits to be
    ///   sent again. So no fast forward or rewind begins after its hold was forgotten.
    /// - A kept fast forward or rewind can still run on the Apple TV after the close. Its end goes
    ///   into the lost ends, so the next connection sends it. So do the seek ends that still wait
    ///   behind their begin, see [`HoldBook::queued`].
    /// - The repeat of a kept run is stopped. That run holds a clone of the handle, which keeps the
    ///   connection open.
    /// - The run of a kept key hold is stopped too: it holds the key of ratv, which also keeps the
    ///   connection of its protocol open. The run then sends the key up. After a lost connection
    ///   that fails, and the run ends with one line in the log. At a reconnect for a new
    ///   configuration, the run still has its clone of the handle: the key up is sent on that
    ///   connection, which closes after the run. In both cases the key goes into the lost ends, so
    ///   the next connection sends its key up once more. An extra key up does nothing on the
    ///   device.
    ///
    /// At the close for a failed connect that the driver retries at once
    /// ([`HoldExit::ConnectRetry`], a Remote asked for the device while it ran), a hold whose run
    /// has not started stays kept: no id is dropped, no stop comes, and the seek ends stay behind
    /// their begin. The begin waits on and is sent after the next connect, and the release ends
    /// the hold. A begin whose wait ends before that connect has ended is skipped as `waited too
    /// long`, see [`Skip::TooLate`]. A run that has started ends as at a close; the driver does
    /// not reach this fallback, because no begin runs while a connect runs with no handle.
    ///
    /// Over MRP, ratv gives `Ok` for the key up when it is only queued. After a silent loss of
    /// the connection, the run then ends with `Ok`, the key is not kept, and it can stay down
    /// after the reconnect. ratv sends keys over Companion when it is open, so this happens only
    /// without Companion.
    ///
    /// At the stop of the actor ([`HoldExit::Stop`]: the device is removed, the driver stops, or
    /// its link panicked), the actor and its futures are dropped, so no queued run and no later
    /// connection sends anything. The hold ends as at a close. The ends that the run with the
    /// command lock may be sending, see [`HoldBook::sending`], go into the lost ends too: the
    /// stop drops that run, for example the run of a key hold that was released just before and has
    /// not sent its key up yet. With a handle, all of the lost ends are sent once in a task of
    /// its own, see [`send_lost_ends_at_stop`]: also the end of a seek hold that was released just
    /// before. Its clone of the handle keeps the connection open until it ends. Each call has the
    /// timeout of ratv. The result is only logged. The `done` channel of the stop message ends with
    /// that task, so the driver stop can wait for it. In standby, or while the power state is read,
    /// the ends that can wake the Apple TV are not sent and are lost, see
    /// [`HoldEnd::send_at_stop`]: a wake at the stop would turn the Apple TV on for no reason.
    ///
    /// A send of lost ends stops after the first call that timed out, see [`send_lost_ends`].
    /// A command waits at most one request timeout for its own send of lost ends. The first
    /// command after a connect can also wait for the send at the connect.
    ///
    /// [`Disconnect`]: crate::device::DeviceMsg::Disconnect
    /// [`HoldBook::end`]: super::holds::HoldBook::end
    /// [`HoldBook::lost`]: super::holds::HoldBook::lost
    /// [`HoldBook::queued`]: super::holds::HoldBook::queued
    /// [`HoldBook::sending`]: super::holds::HoldBook::sending
    /// [`HoldEnd::stop_run`]: super::holds::HoldEnd::stop_run
    /// [`HoldEnd::send_at_stop`]: super::holds::HoldEnd::send_at_stop
    pub(super) fn end_hold(&mut self, exit: HoldExit, ctx: &mut Ctx<Self>) {
        // The stop count before the end: the stop of the run of the hold comes after it.
        let stops = self.stop.borrow().all;
        let wake = self.wake_ends();
        let end = self.holds.end(exit, stops, wake, self.tv.is_some());
        if end.stop_run {
            self.stop_runs();
        }
        if let Some((hold, seek)) = end.seek_end {
            self.queue_seek_end(hold, seek, ctx);
        }
        if let Some(lost) = end.send_at_stop.and_then(|ends| self.lost_send(ends)) {
            send_lost_ends_at_stop(lost, self.stop_done.take());
        }
    }

    /// Send the end of `seek`, the seek of the last hold `hold`, after the begin of that hold.
    /// It waits for the connect and then for the command lock, as a command does, so it comes
    /// after the begin and after the commands before it. It counts as a waiting command, but it
    /// is never refused, see [`MAX_WAITING_CMDS`]. Until then it is in [`HoldBook::queued`], not
    /// in the lost ends: so no run sends it before the begin. Then it goes into the lost ends,
    /// and all lost ends are sent, see [`Self::send_lost_ends_locked`]. After a close it is
    /// already there; not after the close for a failed connect that the driver retries at once
    /// while the run of the hold has not started: the end stays in [`HoldBook::queued`].
    ///
    /// [`HoldBook::queued`]: super::holds::HoldBook::queued
    /// [`MAX_WAITING_CMDS`]: super::MAX_WAITING_CMDS
    fn queue_seek_end(&self, hold: HoldId, seek: Seek, ctx: &mut Ctx<Self>) {
        let connecting = self.running_connect();
        let lock = self.cmd_lock.clone();
        let wait = async move {
            connect_ended(connecting).await;
            lock.lock_owned().await
        };
        ctx.spawn(wait, move |guard, act, ctx| {
            act.seek_end_waited(hold, seek);
            act.send_lost_ends_locked(guard, ctx);
        });
    }

    /// The end of `seek` of the hold with the id `hold` has waited behind its begin: move it
    /// from [`HoldBook::queued`] into the lost ends, see [`HoldBook::seek_end_waited`].
    ///
    /// The end is not planned, so it clears [`Self::seek`] here when that is the same seek, as
    /// the planner does for an end action. Otherwise the retry of a missing protocol sees a
    /// busy device, and the next playback command plans one more end.
    ///
    /// [`HoldBook::queued`]: super::holds::HoldBook::queued
    /// [`HoldBook::seek_end_waited`]: super::holds::HoldBook::seek_end_waited
    fn seek_end_waited(&mut self, hold: HoldId, seek: Seek) {
        if self.holds.seek_end_waited(hold, seek) && self.seek == Some(seek) {
            self.seek = None;
        }
    }

    /// Send the lost ends under the command lock: at a connect, on a newer handle, or when the
    /// hold of the wake ends ends. It waits for the command lock. A command that gets the lock
    /// first sends the ends before its own calls, see [`Self::run_command`]. Without ends to send
    /// it does nothing. A timeout counts as one of a command, see [`Self::command_timed_out`].
    /// The ends that can wake the Apple TV are left out while they are held, see
    /// [`Self::take_lost_ends`].
    pub(super) fn release_lost_ends(&self, ctx: &mut Ctx<Self>) {
        if !self.holds.has_to_send(self.wake_ends()) {
            return;
        }
        let lock = self.cmd_lock.clone();
        ctx.spawn(lock.lock_owned(), |guard, act, ctx| {
            act.send_lost_ends_locked(guard, ctx);
        });
    }

    /// Send the lost ends with the command lock in `guard`, which is freed after the kept ends
    /// are back, see [`LostSent::kept`]. Without lost ends or without a handle it does nothing: a
    /// command sent them already, or the connection closed. It also does nothing when all of
    /// them are held, see [`Self::take_lost_ends`].
    fn send_lost_ends_locked(
        &mut self,
        guard: tokio::sync::OwnedMutexGuard<()>,
        ctx: &mut Ctx<Self>,
    ) {
        let generation = self.generation;
        let Some(lost) = self.take_lost_ends() else {
            return;
        };
        let send = async move { (send_lost_ends(Some(lost)).await, guard) };
        ctx.spawn(send, move |(sent, _guard), act, ctx| {
            act.lost_ends_sent(sent, generation, ctx);
        });
    }

    /// At the end of a run or send with the command lock: add `ends` to the lost ends, and clear
    /// [`HoldBook::sending`], see [`HoldBook::sent`]. Each add goes through here, except the ones
    /// at a close, at a stop and of a seek end after its begin, see [`Self::end_hold`].
    /// `generation` is the [`Self::generation`] of the handle that did not send the ends, or that
    /// took the key down.
    ///
    /// A connect after that handle may have found the set without these ends and sent nothing.
    /// So with a newer handle, the ends are sent now, see [`Self::release_lost_ends`]. On the
    /// same handle, or without a handle, they wait for the next command or connect: an end that
    /// failed on a live handle is not tried again at once, which would repeat without end.
    ///
    /// [`HoldBook::sending`]: super::holds::HoldBook::sending
    /// [`HoldBook::sent`]: super::holds::HoldBook::sent
    fn keep_lost_ends(&mut self, ends: LostEnds, generation: u64, ctx: &mut Ctx<Self>) {
        let newer = releases_on_newer_handle(self.tv.is_some(), self.generation, generation);
        if self.holds.sent(ends, newer) {
            self.release_lost_ends(ctx);
        }
    }

    /// After [`send_lost_ends`] on the handle of `generation`, at the end of a run or send with
    /// the command lock: count a timeout as one of a command when the handle is still the current
    /// one, as at the end of a run, and put back the ends that are kept, see [`LostSent::kept`]
    /// and [`Self::keep_lost_ends`].
    fn lost_ends_sent(&mut self, sent: LostSent, generation: u64, ctx: &mut Ctx<Self>) {
        if sent.timed_out && self.generation == generation {
            self.command_timed_out(ctx);
        }
        // The run or send with the command lock has ended.
        self.keep_lost_ends(sent.kept, generation, ctx);
    }

    /// What sending the lost ends with the command lock needs, see [`HoldBook::take_for_send`].
    /// The ends are then taken from the set. In standby, or while the power state is read, the
    /// ends that can wake the Apple TV stay in the set, see [`Self::wake_ends`]. `None` without
    /// ends to send, or without a handle: the ends are then kept. A run takes them with
    /// [`HoldBook::take_for_run`], the stop of the actor with [`HoldBook::end`], each other send
    /// of lost ends through here.
    ///
    /// [`HoldBook::take_for_send`]: super::holds::HoldBook::take_for_send
    /// [`HoldBook::take_for_run`]: super::holds::HoldBook::take_for_run
    /// [`HoldBook::end`]: super::holds::HoldBook::end
    fn take_lost_ends(&mut self) -> Option<LostSend> {
        let wake = self.wake_ends();
        let ends = self.holds.take_for_send(wake, self.tv.is_some())?;
        self.lost_send(ends)
    }

    /// What sending `ends` needs: the handle and the device name. `None` without a handle.
    fn lost_send(&self, ends: LostEnds) -> Option<LostSend> {
        // The book takes ends only with a handle: without one, they would be lost.
        debug_assert!(self.tv.is_some(), "ends taken without a handle");
        Some(LostSend {
            tv: self.tv.clone()?,
            ends,
            name: self.cfg.name.clone(),
        })
    }

    /// Whether the lost ends that can wake the Apple TV go out now, see [`WakeEnds::of`]. The
    /// power state counts only when the current Companion connection reported it: the state
    /// of an older connection, which stays in the UI state after a reconnect, is unknown here.
    fn wake_ends(&self) -> WakeEnds {
        let power = self
            .attention
            .filter(|&(g, _)| g == self.companion_gen)
            .map_or(Power::Unknown, |(_, state)| state.into());
        let read = if self.power_pending == Some(self.companion_gen) {
            PowerRead::Pending
        } else {
            PowerRead::Done
        };
        WakeEnds::of(power, read)
    }

    /// Run `change`, which changes an input of [`Self::wake_ends`], and send the held lost ends
    /// when the change ends the hold, see [`WakeEnds::ends_hold`] and
    /// [`Self::release_lost_ends`]: the power state left standby, or its read ended. A command
    /// that wakes the Apple TV holds the command lock, so these ends go out after its calls.
    pub(super) fn with_wake_rule<R>(
        &mut self,
        ctx: &mut Ctx<Self>,
        change: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let before = self.wake_ends();
        let result = change(self);
        if before.ends_hold(self.wake_ends()) {
            self.release_lost_ends(ctx);
        }
        result
    }

    /// At the end of a run on the handle of `generation`: handle the lost ends that the run sent
    /// at its start (`sent`), see [`Self::lost_ends_sent`], and keep the end of the run itself
    /// (`held`) when what it started can go on, see [`may_go_on`]. `held` is the key of a key
    /// hold, see [`run_end`].
    fn lost_ends_after_run(
        &mut self,
        mut sent: LostSent,
        held: Option<LostEnd>,
        exec: &ExecEnd,
        generation: u64,
        ctx: &mut Ctx<Self>,
    ) {
        // A key that was not sent down is not down.
        let start_unsent = matches!(held, Some(LostEnd::Key(_))) && exec.unsent;
        if let Some(end) = held.filter(|_| may_go_on(&exec.result, start_unsent)) {
            sent.kept.add(end);
        }
        self.lost_ends_sent(sent, generation, ctx);
    }

    /// Start a connect for a command if there is no connection and no connect runs. The core
    /// can send a command before `exit_standby`. It also starts the connect at once during the
    /// wait before the next reconnect: the user pressed a button now, and the press must not be
    /// lost or run late. While a [`Disconnect`] waits for a running command, the connection is
    /// kept.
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
    /// `hold_id`: the id of the kept hold that the run begins, see [`Start::hold`]. Gives the start
    /// values of the run.
    fn start_run(
        &mut self,
        kind: EntityKind,
        name: &'static str,
        run: remote::RemoteRun,
        hold_id: Option<HoldId>,
        ctx: &mut Ctx<Self>,
    ) -> Result<Start, ServiceError> {
        // A command can come right after the Remote wakes up, while the connect still runs.
        let connecting = self.running_connect();
        if !self.has_handle() && connecting.is_none() {
            let e = not_connected(self.status);
            // This command gets an OK answer, so this line is the only one above debug level.
            // It is info: an Apple TV that is off or not reachable is a normal case.
            if e.answers_ok() {
                log!(
                    failure_level(&e),
                    "[{}] {} not sent: {e}",
                    self.cfg.name,
                    name
                );
            }
            return Err(e);
        }
        self.stop_runs();
        // A stop ends only long remote runs, so a single press is never lost. The epoch is read
        // after the stop of this command: the command does not stop itself.
        let all = self.stop.borrow().all;
        let epoch = (kind == EntityKind::Remote && run.is_long()).then_some(all);
        let start = Start {
            until_stop: UntilStop::of(&run, all),
            hold: hold_id,
            ..Start::queued(epoch, self.disconnect_count())
        };
        // The Remote core waits at most 10 s for the answer, so the command runs in the
        // background. Later errors are only logged.
        // Plan after the command before has ended, so toggles see its result.
        // A command that gets the lock here, while connected, counts as running: a later
        // `Disconnect` waits for it. Only when no command waits, so the order stays.
        let held = if self.holds.waiting() == 0 && self.status == DeviceStatus::Connected {
            self.cmd_lock.clone().try_lock_owned().ok()
        } else {
            None
        };
        let at_once = held.is_some();
        if !at_once {
            self.holds.wait_started();
        }
        let lock = self.cmd_lock.clone();
        let stop = self.stop.subscribe();
        // A stop ends the wait of a long run and frees the lock that it holds. A standby found
        // with its end does not: the run has not sent anything yet.
        let fut = until_stopped(
            async move {
                connect_ended(connecting).await;
                match held {
                    Some(guard) => guard,
                    None => lock.lock_owned().await,
                }
            },
            stop,
            epoch.map(StopAt::wait),
        );
        ctx.spawn(fut, move |guard, act, ctx| {
            if !at_once {
                act.holds.wait_ended();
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
    ///
    /// A command that waited before a `Disconnect` is not sent ([`Skip::Disconnect`]): a press
    /// from before the Remote went to sleep must not run when the Remote wakes up.
    fn skip_reason(&self, start: Start) -> Option<Skip> {
        if start.epoch.is_some_and(|e| self.stop.borrow().all != e) {
            Some(Skip::Stopped)
        } else if start.hold.is_some_and(|id| self.holds.is_dropped(id)) {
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
    /// reconnect. A stop ends both waits of a long run; a standby found with its end does not,
    /// because nothing was sent. Only a new connection can help: without a connect and with the
    /// handle of the first try (`generation`), it is not sent again. `error` is the error of the
    /// first try, for the log. The run of a hold that waits here does not count as started, see
    /// [`HoldBook::run_waits_again`]. The run of a repeat hold or a key hold that a standby found
    /// with its end ended while the first try ran is not sent again: that end moves no
    /// [`Stops::all`], so the repeat or the held key of the second try would not end, and the
    /// release of the library finds no kept hold. The other exits of a hold move
    /// [`Stops::all`], so such a second try ends its phase at once.
    ///
    /// [`HoldBook::run_waits_again`]: super::holds::HoldBook::run_waits_again
    fn send_again(
        &mut self,
        end: RunEnd,
        error: ServiceError,
        start: Start,
        generation: u64,
        ctx: &mut Ctx<Self>,
    ) {
        let RunEnd {
            guard, name, run, ..
        } = end;
        if let Some(id) = start.hold {
            self.holds.run_waits_again(id);
            let all = self.stop.borrow().all;
            if start.until_stop.is_some_and(|u| u.epoch == all) && !self.holds.is_kept(id) {
                log!(
                    failure_level(&error),
                    "[{}] {} failed: {error} (hold ended)",
                    self.cfg.name,
                    name
                );
                return;
            }
        }
        let start = Start {
            again: true,
            ..start
        };
        let stop = self.stop.subscribe();
        // After a stop, `skip_reason` gives `Skip::Stopped`.
        let wait = start.epoch.map(StopAt::wait);
        let delay = until_stopped(tokio::time::sleep(SEND_AGAIN_DELAY), stop, wait);
        ctx.spawn(delay, move |_, act, ctx| {
            if let Some(reason @ (Skip::Stopped | Skip::HoldDropped | Skip::Disconnect)) =
                act.skip_reason(start)
            {
                info!("[{}] {} not sent: {reason}", act.cfg.name, name);
                return;
            }
            // The Remote does not want the device now.
            if !act.want {
                log!(
                    failure_level(&error),
                    "[{}] {} failed: {error} (device not wanted)",
                    act.cfg.name,
                    name
                );
                return;
            }
            act.connect_for_command(ctx);
            let connecting = act.running_connect();
            if connecting.is_none() {
                // No connect starts after a pairing error.
                if !act.has_handle() {
                    let e = not_connected(act.status);
                    log!(failure_level(&e), "[{}] {} failed: {e}", act.cfg.name, name);
                    return;
                }
                if act.generation == generation {
                    log!(
                        failure_level(&error),
                        "[{}] {} failed: {error} (no new connection)",
                        act.cfg.name,
                        name
                    );
                    return;
                }
            }
            info!("[{}] {} not sent, sending again", act.cfg.name, name);
            let wait = connect_ended(connecting);
            let wait = until_stopped(wait, act.stop.subscribe(), start.epoch.map(StopAt::wait));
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
                        log!(
                            failure_level(&error),
                            "[{}] {} failed: {error} (device not wanted)",
                            act.cfg.name,
                            name
                        );
                        return;
                    }
                    Some(reason @ Skip::TooLate) => {
                        log!(
                            failure_level(&error),
                            "[{}] {} failed: {error} ({reason})",
                            act.cfg.name,
                            name
                        );
                        return;
                    }
                    None => {}
                }
                act.run_command(name, run, guard, start, ctx, |_, _, _| {});
            });
        });
    }

    /// Log the error of a command. `send_again`: it is sent once more, so it is only info.
    /// Without it, the level is the one of [`failure_level`].
    fn log_failure(&self, name: &str, e: &ServiceError, send_again: bool) {
        // The error text can hold text from the Remote. `Display` cuts and escapes it.
        if e.is_refusal() {
            // The device refused it in its current state, or the item is gone, for example
            // from Up Next.
            info!("[{}] {name} not run: {e}", self.cfg.name);
        } else if send_again {
            info!("[{}] {name} failed: {e}", self.cfg.name);
        } else {
            log!(failure_level(e), "[{}] {name} failed: {e}", self.cfg.name);
        }
    }
}

/// The log level of a command that was not sent or failed with `e`, and that is not sent once
/// more. Info for [`ServiceError::NotConnected`]: an Apple TV that is off or not reachable is a
/// normal case. Warn for each other error, for example a timeout or a pairing error.
const fn failure_level(e: &ServiceError) -> Level {
    if matches!(e, ServiceError::NotConnected) {
        Level::Info
    } else {
        Level::Warn
    }
}

/// What a queued run is, see [`AppleTvActor::queue_command`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Queued {
    /// A command.
    Command,
    /// The begin of a hold that is kept. It gets a new hold id, see [`Start::hold`] and
    /// [`HoldBook::new_hold`].
    ///
    /// [`HoldBook::new_hold`]: super::holds::HoldBook::new_hold
    HoldBegin,
}

/// What sending lost ends needs, see [`AppleTvActor::lost_send`].
struct LostSend {
    tv: AppleTv,
    ends: LostEnds,
    /// The device name, for the log.
    name: String,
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
    /// The run is the begin of a hold, and a close that drops the holds came after the hold
    /// started: the hold is forgotten, see [`AppleTvActor::end_hold`]. The close for a failed
    /// connect that the driver retries at once does not drop a hold whose run has not started.
    HoldDropped,
    /// A [`Disconnect`] or a reconnect for a new configuration came after the command, and the
    /// command is not [`Start::running`].
    ///
    /// [`Disconnect`]: crate::device::DeviceMsg::Disconnect
    Disconnect,
    /// The command waited longer than [`COMMAND_MAX_WAIT`].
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

/// The key that the run of a key hold keeps down: its last action is a key down, and the run
/// waits after it, see [`Phase::KeyDown`].
fn held_key(run: &remote::RemoteRun, until_stop: Option<UntilStop>) -> Option<Key> {
    match (until_stop?.phase, run.actions.last()?) {
        (Phase::KeyDown, Action::KeyDown(key)) => Some(*key),
        _ => None,
    }
}

/// What the run of a hold leaves running when it fails: the key of a key hold. The key counts
/// only when the plan succeeded (`planned`): otherwise the key down was not sent. See
/// [`AppleTvActor::lost_ends_after_run`].
fn run_end(run: &remote::RemoteRun, start: Start, planned: bool) -> Option<LostEnd> {
    held_key(run, start.until_stop)
        .filter(|_| planned)
        .map(LostEnd::Key)
}

/// The end of [`send_lost_ends`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct LostSent {
    /// The ends that failed, see [`may_go_on`], and the ends that were not sent after a
    /// timeout, see [`send_each_lost_end`].
    kept: LostEnds,
    /// A call got no answer, or the Apple TV does not read, see [`ExecEnd::timed_out`].
    timed_out: bool,
}

/// Send each lost end, in the order of [`LostEnds::iter`]. Gives the ends that are kept and
/// whether a call timed out. Stops after the first timeout, see [`send_each_lost_end`].
///
/// The key up takes the protocol that is open at the time of the call (`key` of ratv). The key
/// down took the route of `key_down`. When after a reconnect only the other protocol is open, it
/// is not known if tvOS ends the key. Over MRP, ratv gives `Ok` for the key up when it is only
/// queued, as for the key up of a key hold, see [`AppleTvActor::end_hold`].
async fn send_lost_ends(lost: Option<LostSend>) -> LostSent {
    let Some(LostSend { tv, ends, name }) = lost else {
        return LostSent::default();
    };
    send_each_lost_end(ends, |end| send_lost_end(&tv, &name, end)).await
}

/// Send one lost end on `tv` and log the result.
async fn send_lost_end(tv: &AppleTv, name: &str, end: LostEnd) -> Result<(), ratv::Error> {
    let result = match end {
        LostEnd::Key(key) => tv.key(key, false).await,
        LostEnd::FastForward => tv.end_fast_forward().await,
        LostEnd::Rewind => tv.end_rewind().await,
    };
    log_lost_end(name, end, &result);
    result
}

/// Send each of `ends` with `call`, in the order of [`LostEnds::iter`]. Keeps each end that
/// may not have reached the Apple TV, see [`may_go_on`].
///
/// Stops after the first call that timed out ([`crate::errors::timed_out`]), and keeps the
/// ends after it unsent: the connection is then likely dead, and each further call would make
/// the next command wait one more request timeout. The next command or connect sends them.
// A plain closure that gives a future: the future of an async closure is not `Send` for the
// spawn at the stop.
async fn send_each_lost_end<F>(ends: LostEnds, mut call: impl FnMut(LostEnd) -> F) -> LostSent
where
    F: Future<Output = Result<(), ratv::Error>>,
{
    let mut sent = LostSent::default();
    let mut rest = ends.iter();
    for end in rest.by_ref() {
        let result = call(end).await;
        if let Err(e) = &result {
            sent.timed_out = crate::errors::timed_out(e);
        }
        // The key down or the begin of a lost end may have been sent.
        if may_go_on(&result.map_err(ServiceError::from), false) {
            sent.kept.add(end);
        }
        if sent.timed_out {
            break;
        }
    }
    rest.for_each(|end| sent.kept.add(end));
    sent
}

/// Send `lost` at the stop of the actor, in a task of its own, see [`AppleTvActor::end_hold`].
/// The ends that fail are only logged: no actor is left to keep them. `done` is dropped when the
/// task ends, see [`crate::device::DeviceMsg::Stop`].
fn send_lost_ends_at_stop(lost: LostSend, done: Option<oneshot::Sender<Infallible>>) {
    tokio::spawn(async move {
        send_lost_ends(Some(lost)).await;
        drop(done);
    });
}

/// Log the result of sending a lost end. After most errors the end stays in the set, see
/// [`may_go_on`].
fn log_lost_end(name: &str, end: LostEnd, result: &Result<(), ratv::Error>) {
    match result {
        Ok(()) => debug!("[{name}] {end} sent"),
        Err(e) => debug!("[{name}] {end} failed: {e}"),
    }
}

/// Whether a key can still be down, or a seek can still run, on the device after a call that
/// ended with `result`. The call is the run of a key hold, which may have sent the key down, or
/// the send of a lost end. Each path that keeps an end in the lost ends ([`HoldBook::lost`])
/// decides with this.
///
/// The error decides, through its [`ServiceError`] (see `From<ratv::Error>`):
/// - Kept: an error after which the request may not have reached the Apple TV: not sent, connection
///   closed or lost, not connected, timeout, no answer, and each other error that maps to
///   `NotConnected`, `Timeout` or `ServiceUnavailable`. The next command or connect sends the end
///   again.
/// - Not kept: a refusal ([`ServiceError::is_refusal`]). The Apple TV got the request and answered
///   with an error, or ratv did not send it because the Apple TV said it cannot run it (not listed
///   by the app, no volume control), or the request is not valid. Sending it again gives the same
///   answer.
///
/// Also not kept when the key down was not sent (`start_unsent`, see [`ExecEnd::unsent`]): the
/// key is then not down.
///
/// [`HoldBook::lost`]: super::holds::HoldBook::lost
const fn may_go_on<T>(result: &Result<T, ServiceError>, start_unsent: bool) -> bool {
    match result {
        Err(e) => !e.is_refusal() && !start_unsent,
        Ok(_) => false,
    }
}

/// Send a first try of which nothing was sent (`unsent`) once more, if a new connection can
/// help and `waited` since the key press is less than [`COMMAND_MAX_WAIT`].
fn sends_again(unsent: bool, stays_missing: bool, start: Start, waited: Duration) -> bool {
    unsent && !stays_missing && !start.again && waited < COMMAND_MAX_WAIT
}

/// When a command was queued, its stop epoch, the [`AppleTvActor::disconnects`] count then, and
/// whether it is sent again. The count of [`Stops::sends`] is read later, when the run starts,
/// see [`AppleTvActor::run_command`].
#[derive(Clone, Copy)]
struct Start {
    queued: Instant,
    /// [`Stops::all`] when a long remote run was queued. `None` for each other run: its wait and
    /// its calls cannot be stopped.
    epoch: Option<u64>,
    /// What the run does after its calls, for the run of a repeat hold or a key hold, see
    /// [`UntilStop::of`].
    until_stop: Option<UntilStop>,
    /// The id of the kept hold that the run begins, see [`HoldBook::new_hold`]. `None` for a run
    /// that begins no kept hold.
    ///
    /// [`HoldBook::new_hold`]: super::holds::HoldBook::new_hold
    hold: Option<HoldId>,
    disconnects: u64,
    again: bool,
    /// Its run started while connected. A [`Disconnect`] waits for it and does not skip it:
    /// `want` decides about a second try. A command that took the command lock while connected
    /// is not skipped before its run either. A long run is ended by the [`Disconnect`], see
    /// [`AppleTvActor::stop_runs`].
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

    /// The stops that the run watches from its start, where `sends` is the count of
    /// [`Stops::sends`] then: the stops of its calls, and its phase after them. A single command
    /// (no epoch) gets no stops for its calls: it is never ended.
    fn stops_at_run(self, sends: u64) -> (Option<StopAt>, Option<RunPhase>) {
        let at = self.epoch.map(|all| StopAt::send(all, sends));
        (at, self.until_stop.map(|u| u.at_start(sends)))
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

/// The stop counts of the actor, in [`AppleTvActor::stop`]. Both wrap.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Stops {
    /// Raised by [`AppleTvActor::stop_runs`]: ends the long remote runs that run or wait, and the
    /// repeat or the held key of the run of a hold.
    pub(super) all: u64,
    /// Raised by [`AppleTvActor::stop_sends`]: ends the long remote runs that send, and the
    /// repeat or the held key of a run of a hold, when they started before.
    pub(super) sends: u64,
}

/// The stop counts that a wait or a phase of a run watches: a change of [`Stops::all`] from
/// `all` ends it, and with `sends`, a change of [`Stops::sends`] from that value too.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct StopAt {
    all: u64,
    sends: Option<u64>,
}

impl StopAt {
    /// A wait of a long run for the connect, the command lock or a second try: only
    /// [`AppleTvActor::stop_runs`] ends it.
    const fn wait(all: u64) -> Self {
        Self { all, sends: None }
    }

    /// A run that sends, with the count of [`Stops::sends`] at its start: both stops end it.
    const fn send(all: u64, sends: u64) -> Self {
        Self {
            all,
            sends: Some(sends),
        }
    }

    /// Whether `now` has a stop after these counts.
    fn ended(self, now: &Stops) -> bool {
        now.all != self.all || self.sends.is_some_and(|sends| now.sends != sends)
    }
}

/// Resolves when a stop came after `at`, see [`StopAt`]: a new command, the release of a repeat
/// hold or a key hold, a `Stop` of the Remote, a `Disconnect`, or a close of the connection with
/// such a hold kept (not the close for a failed connect that the driver retries at once while the
/// run of the hold has not started), see [`AppleTvActor::stop_runs`], and with [`StopAt::sends`]
/// also a standby found with its end, see [`AppleTvActor::stop_sends`]. Without `at` it never
/// resolves.
async fn stopped(mut rx: watch::Receiver<Stops>, at: Option<StopAt>) {
    let Some(at) = at else {
        return std::future::pending().await;
    };
    if rx.wait_for(|now| at.ended(now)).await.is_err() {
        // The actor is gone, and its futures with it.
        std::future::pending::<()>().await;
    }
}

/// Runs `fut` until a stop comes after `at`, see [`stopped`]. `None`: the stop came first, and
/// `fut` is dropped.
async fn until_stopped<T>(
    fut: impl Future<Output = T>,
    stop: watch::Receiver<Stops>,
    at: Option<StopAt>,
) -> Option<T> {
    tokio::select! {
        biased;
        () = stopped(stop, at) => None,
        out = fut => Some(out),
    }
}

/// The end of [`exec_prepared`].
struct ExecEnd {
    /// `Ok(false)` after a stop before all calls ran. A stop of the repeat or of the held key
    /// of a run is `Ok(true)`, see [`exec_run`].
    result: Result<bool, ServiceError>,
    /// Nothing was sent. `false` for a run that a stop ended, also before its first call.
    unsent: bool,
    /// The handle has no client for the protocol of the call.
    missing: bool,
    /// No answer, or the Apple TV does not read. An error of Apple Music is none.
    timed_out: bool,
    /// What the song read of an Apple Music play learned about the Music User Token.
    learned: Option<Learned>,
}

impl ExecEnd {
    const fn of(result: Result<bool, ServiceError>, unsent: bool) -> Self {
        Self {
            result,
            unsent,
            missing: false,
            timed_out: false,
            learned: None,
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

/// The phase of a run after its calls, which a stop after `epoch` ends. A change of
/// [`Stops::sends`] from its count at the start of the run ends it too, see [`Self::at_start`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct UntilStop {
    phase: Phase,
    /// A stop after this count of [`Stops::all`] ends the phase.
    epoch: u64,
}

impl UntilStop {
    /// The phase after the calls of `run`, which is queued at the count `stops` of
    /// [`Stops::all`]. `None` for a run without a repeat pause that does not end with a key down.
    fn of(run: &remote::RemoteRun, stops: u64) -> Option<Self> {
        debug_assert!(
            !run.actions
                .iter()
                .rev()
                .skip(1)
                .any(|a| matches!(a, Action::KeyDown(_))),
            "a key down must be the last action"
        );
        debug_assert!(
            run.repeat == 1 || !matches!(run.actions.last(), Some(Action::KeyDown(_))),
            "a run that ends with a key down must be sent once"
        );
        debug_assert!(
            run.repeat_pause.is_none()
                || (run.repeat == 1 && !matches!(run.actions.last(), Some(Action::KeyDown(_)))),
            "a repeat pause needs a run sent once that does not end with a key down"
        );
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

    /// The phase for a run that starts at the count `sends` of [`Stops::sends`].
    const fn at_start(self, sends: u64) -> RunPhase {
        RunPhase {
            phase: self.phase,
            at: StopAt::send(self.epoch, sends),
        }
    }
}

/// The phase of a run after its calls, as the run has it once it starts, see
/// [`UntilStop::at_start`]. A stop after `at` ends it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RunPhase {
    phase: Phase,
    at: StopAt,
}

/// Run the calls in order with `send`, see [`exec_all`], until a stop after `at`, see
/// [`StopAt::send`]. `Ok(false)`: stopped before all calls ran. Without `at`, as for a single
/// command, the calls cannot be stopped.
///
/// With `phase`, the run then has one more phase, which a stop after [`RunPhase::at`] ends, also
/// a stop that came while the calls ran. The calls have all run then, so the end is `Ok(true)`.
/// An error in this phase has `unsent: false`.
/// - [`Phase::Repeat`]: the last call is sent again and again, see [`repeat_until_error`]. The
///   calls before the last one prepare it, for example a power on, and run once.
/// - [`Phase::KeyDown`]: the run waits for the stop and then sends [`Call::KeyUp`]. After a stop
///   that came while the calls ran, the key up follows the key down at once.
async fn exec_run(
    calls: Vec<Call>,
    phase: Option<RunPhase>,
    stop: watch::Receiver<Stops>,
    at: Option<StopAt>,
    mut send: impl AsyncFnMut(Call) -> Result<(), CallError>,
) -> Result<bool, RunError> {
    let later = phase.map(|RunPhase { phase, at }| {
        let again = match phase {
            Phase::Repeat { .. } => calls.last().cloned(),
            Phase::KeyDown => None,
        };
        (phase, at, again, stop.clone())
    });
    let first = exec_all(calls, async |call| send(call).await);
    match until_stopped(first, stop, at).await {
        Some(result) => result?,
        None => return Ok(false),
    }
    let Some((phase, at, again, stop)) = later else {
        return Ok(true);
    };
    let error = match (phase, again) {
        (Phase::Repeat { pause }, Some(call)) => {
            let steps = repeat_until_error(async || send(call.clone()).await, pause);
            until_stopped(steps, stop, Some(at)).await
        }
        // No call to send again.
        (Phase::Repeat { .. }, None) => None,
        (Phase::KeyDown, _) => {
            stopped(stop, Some(at)).await;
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

/// Where the calls of a run go: the Apple TV. In tests also a fake, see
/// `tests::FakeLane` of the actor.
enum Handle {
    Tv(AppleTv),
    #[cfg(test)]
    Fake(std::rc::Rc<super::tests::FakeLane>),
}

/// The handle, the planned calls and the start of the song read of a run, see
/// [`AppleTvActor::prepare`].
type Prepared = (Handle, Vec<Call>, Option<SessionStart>);

/// Run the planned calls of a command until a stop, see [`exec_run`] for `phase` and `at`.
/// `no_tv`: nothing was sent when the calls could not be planned.
async fn exec_prepared(
    prepared: Result<Prepared, ServiceError>,
    no_tv: bool,
    phase: Option<RunPhase>,
    stop: watch::Receiver<Stops>,
    at: Option<StopAt>,
) -> ExecEnd {
    match prepared {
        // Dropping the run releases held keys.
        Ok((Handle::Tv(tv), calls, music)) => {
            let mut sender = Sender::new(tv, music);
            let send = async |call| sender.exec(call).await;
            let end = exec_run(calls, phase, stop, at, send).await;
            exec_end(end, sender.take_learned())
        }
        #[cfg(test)]
        Ok((Handle::Fake(fake), calls, mut music)) => {
            let mut learned = None;
            let send = async |call| fake.exec(call, &mut music, &mut learned).await;
            let end = exec_run(calls, phase, stop, at, send).await;
            exec_end(end, learned)
        }
        Err(e) => ExecEnd::of(Err(e), no_tv),
    }
}

/// The end of a run that ended with `end`, see [`exec_run`]. `learned`: what its song read
/// learned about the Music User Token.
fn exec_end(end: Result<bool, RunError>, learned: Option<Learned>) -> ExecEnd {
    match end {
        Ok(done) => ExecEnd {
            learned,
            ..ExecEnd::of(Ok(done), false)
        },
        Err(e) => ExecEnd {
            missing: e.error.missing(),
            timed_out: e.error.timed_out(),
            unsent: e.unsent,
            result: Err(ServiceError::from(e.error)),
            learned,
        },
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
    /// The Home key is pressed, which opens the Home Screen. A hold of a set length can open
    /// Control Center and does not count.
    home: bool,
    /// The channel keys of the calls, which [`AppleTvActor::plan`] counted.
    channel_keys: usize,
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
                // After a press of the Mute key the value is not read: the Mute key rule is on
                // then, and each volume report clears the value.
                Call::Mute(m) | Call::MuteToggle(m) => e.mute = Some(*m),
                Call::TurnOn => e.power = Some(Power::On),
                Call::TurnOff => e.power = Some(Power::Off),
                Call::BeginFastForward | Call::BeginRewind => e.begins_seek = true,
                Call::Press(Key::Home) | Call::KeyDown(Key::Home) => e.home = true,
                call if is_channel_key(call) => e.channel_keys += 1,
                _ => {}
            }
        }
        e
    }
}

impl AppleTvActor {
    /// A run on the Companion connection `companion_gen` ended. If it pressed Home (`pressed`),
    /// the screen counts as changed: the Apple TV can open the Home Screen without a screen
    /// event.
    fn home_pressed(&mut self, ctx: &mut Ctx<Self>, pressed: bool, companion_gen: u64) {
        if pressed && self.companion_gen == companion_gen {
            self.screen_changed(ctx);
        }
    }

    /// A run ended that counted `keys` channel keys at its plan. If nothing of it was sent
    /// (`unsent`), the keys leave the count: no item change can come from them, and a second
    /// try of the run counts them at its own plan.
    /// A run that a stop ended is not `unsent`, also when the stop came before its first call:
    /// its keys stay in the count.
    fn channel_keys_after_run(&mut self, keys: usize, unsent: bool) {
        if unsent && keys > 0 {
            self.s.channel_keys_unsent(keys);
        }
    }

    /// Where the calls of a run go, see [`Handle`]. `None` without a connection.
    fn handle(&self) -> Option<Handle> {
        #[cfg(test)]
        if let Some(fake) = &self.fake_lane {
            return Some(Handle::Fake(fake.clone()));
        }
        self.tv.clone().map(Handle::Tv)
    }

    /// The actor has a handle for the calls of a run, see [`Self::handle`].
    const fn has_handle(&self) -> bool {
        #[cfg(test)]
        if self.fake_lane.is_some() {
            return true;
        }
        self.tv.is_some()
    }

    /// The handle, the planned calls of `run` and the start of the song read of an Apple Music
    /// play, or the error of the plan or for no connection. After a plan that fails for an app
    /// that is not in the app list, the list is read, see [`Self::read_apps_for_missing_app`].
    fn prepare(
        &mut self,
        run: &remote::RemoteRun,
        ctx: &mut Ctx<Self>,
    ) -> Result<Prepared, ServiceError> {
        // Plan only when connected: the plan changes the seek state.
        let tv = self.handle().ok_or_else(|| not_connected(self.status))?;
        let planned = self.plan(run);
        if std::mem::take(&mut self.app_missing) {
            self.read_apps_for_missing_app(ctx);
        }
        planned.map(|calls| {
            let reads = calls
                .iter()
                .any(|c| matches!(c, Call::PlayMusic(p) if p.reads_songs()));
            let music = if reads { self.music_start() } else { None };
            (tv, calls, music)
        })
    }

    /// Plan and run a command, then run `then` with the end of the run. `guard` is held until
    /// the results are applied, and goes to `then`.
    /// A stop after `start.epoch` stops the run; without it the run cannot be stopped.
    /// The phase in `start.until_stop` ends at each stop after its own epoch, see
    /// [`Self::stop_runs`]. The run starts here: it reads [`Stops::sends`] now, so a run with
    /// `start.epoch` and the phase in `start.until_stop` also end at [`Self::stop_sends`] after
    /// this. The run of a hold counts as started, see [`HoldBook::run_started`].
    /// A run of which nothing was sent takes its channel keys out of the count, but not a run
    /// that a stop ended, see [`Self::channel_keys_after_run`].
    /// Sets [`RunEnd::first_error`] if nothing of a first try was sent (no connection, or see
    /// [`exec_all`]), a new connection can help and there is time left. That error is then
    /// logged at info, not warn.
    /// With a handle, the lost ends are sent before the calls, except the ones that are held,
    /// see [`HoldBook::take_for_run`]. A timeout of these sends counts like one of the calls, see
    /// [`Self::command_timed_out`]. A key hold that fails after it may have sent the key down
    /// adds its key to the lost ends, see [`run_end`] and [`may_go_on`]. That key and the kept
    /// lost ends, see [`LostSent::kept`], are added at the end of the run, see
    /// [`Self::keep_lost_ends`].
    ///
    /// [`HoldBook::take_for_run`]: super::holds::HoldBook::take_for_run
    /// [`HoldBook::run_started`]: super::holds::HoldBook::run_started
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
        let (generation, music_version) = (self.generation, self.music_version());
        // The power state comes from Companion, so an MRP join keeps the expected power.
        let companion_gen = self.companion_gen;
        let stop = self.stop.subscribe();
        let (at, phase) = start.stops_at_run(stop.borrow().sends);
        if let Some(id) = start.hold {
            self.holds.run_started(id);
        }
        // Without a connection nothing was sent. A pairing error needs a new pairing.
        let no_tv = !self.has_handle() && self.status != DeviceStatus::AuthError;
        let prepared = self.prepare(&run, ctx);
        let Expect {
            account,
            launched,
            mute,
            power,
            begins_seek,
            home,
            channel_keys,
        } = match &prepared {
            Ok((_, calls, _)) => {
                debug!("[{}] {} -> {calls:?}", self.cfg.name, name);
                Expect::from_calls(calls)
            }
            Err(_) => Expect::default(),
        };
        let held = run_end(&run, start, prepared.is_ok());
        let wake = self.wake_ends();
        let lost = self
            .holds
            .take_for_run(wake, self.tv.is_some(), held)
            .and_then(|ends| self.lost_send(ends));
        let fut = async move {
            let sent = send_lost_ends(lost).await;
            let end = exec_prepared(prepared, no_tv, phase, stop, at).await;
            (end, guard, sent)
        };
        ctx.spawn(fut.into_span(self), move |(exec, guard, sent), act, ctx| {
            act.lost_ends_after_run(sent, held, &exec, generation, ctx);
            let ExecEnd {
                result,
                unsent,
                missing,
                timed_out,
                learned,
            } = exec;
            act.music_learned(music_version, learned);
            let stays_missing = stays_missing(
                missing,
                act.generation == generation && act.has_handle(),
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
            act.home_pressed(ctx, ok && home, companion_gen);
            act.channel_keys_after_run(channel_keys, unsent);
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
    use super::super::holds::HoldBook;
    use super::super::holds::tests::{ends, lost};
    use super::super::{COMMAND_TIMEOUT_WINDOW, DISCONNECT_WAIT, MAX_WAITING_CMDS};
    use super::*;
    use crate::apple_music::fake::{FakeApple, Gate, Reply};
    use crate::apple_music::play::Queue;
    use crate::apple_music::play::fake::FakeTv;
    use crate::device::actor::tests::{
        LONG, Run, RunCtx, Slot, Step, command, connected_with_running_command, connecting_actor,
        end_connect, fake_lane_actor, fake_lane_got, idle_actor, local, status_and_want, step,
        task, waiting_commands,
    };
    use crate::device::{DeviceAddr, DeviceMsg, VoiceStart, VoiceToken};
    use crate::entities::command::EntityCommand;
    use crate::test_support::{keep_logs, take_logs, until, until_async, until_async_within};
    use ratv::Protocol;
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

    /// A mute toggle waits for the volume capabilities only while MRP is open and its volume
    /// channel is younger than `FIRST_STATE_WAIT`.
    #[tokio::test]
    async fn mute_toggle_waits_only_on_a_new_volume_channel() {
        local(async {
            let actor = idle_actor("mute-wait");
            let run = command(EntityKind::MediaPlayer, "mute_toggle", Value::Null).run;
            let plans = actor
                .send(Run(move |act: &mut AppleTvActor| {
                    act.s.power = Power::On;
                    let (_tx, rx) = watch::channel(ratv::mrp::Volume::default());
                    let now = Instant::now();
                    let old = now.checked_sub(FIRST_STATE_WAIT);
                    let cases = [
                        (Some(rx.clone()), Some(now)),
                        (Some(rx), old),
                        (None, Some(now)),
                    ];
                    let plans = cases.map(|(volume, at)| {
                        act.volume = volume;
                        act.volume_at = at;
                        act.plan(&run).expect("plan")
                    });
                    act.volume_at = None;
                    plans
                }))
                .await
                .expect("send");
            assert_eq!(
                [
                    vec![Call::MuteToggle(true)],
                    vec![Call::Mute(true)],
                    vec![Call::Mute(true)],
                ],
                plans
            );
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

    /// Only a command for an Apple TV that is not connected is logged at info.
    #[test]
    fn not_connected_is_logged_at_info() {
        assert_eq!(Level::Info, failure_level(&ServiceError::NotConnected));
        for e in [
            ServiceError::Timeout,
            ServiceError::TooManyWaiting,
            not_connected(DeviceStatus::AuthError),
            ServiceError::ServiceUnavailable("MRP not connected".into()),
        ] {
            assert_eq!(Level::Warn, failure_level(&e), "{e}");
        }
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
                    act.holds.waiting(),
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
                    act.holds.waiting(),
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

    /// A `play_media` of the Apple Music id `id`.
    fn play_music(id: &str) -> Command {
        let params = serde_json::json!({ "media_id": id });
        command(EntityKind::MediaPlayer, "play_media", params)
    }

    fn pause() -> Command {
        command(EntityKind::MediaPlayer, "PAUSE", Value::Null)
    }

    /// A page of the catalog songs `ids`, as Apple answers a song read.
    fn songs_page(ids: impl IntoIterator<Item = u64>) -> Reply {
        let data: Vec<Value> = ids
            .into_iter()
            .map(|id| {
                let id = id.to_string();
                serde_json::json!({
                    "id": id, "type": "songs", "attributes": { "playParams": { "id": id } }
                })
            })
            .collect();
        Reply::Json(200, serde_json::json!({ "data": data }))
    }

    /// The queue of the catalog songs `songs` without an album, from the first song.
    fn queue_of(songs: &[u64]) -> Queue {
        Queue {
            songs: songs.to_vec(),
            album: None,
            start: 0,
        }
    }

    /// Wait with paused time until no command runs or waits, less than `within` after the start
    /// of the wait.
    async fn lane_idle_within(what: &str, actor: &DeviceAddr, within: Duration) {
        until_async_within(
            what,
            within,
            async || queue(actor).await,
            |&q| q == (0, true),
        )
        .await;
    }

    /// Three plays in 60 s whose song read ends after 8 s keep the connection: an error of Apple
    /// is no command timeout of the Apple TV. A ratv timeout after them counts.
    #[tokio::test(start_paused = true)]
    async fn hanging_song_reads_do_not_reconnect() {
        local(async {
            let fake = FakeApple::start(|_| Reply::Hang).await;
            let tv = FakeTv {
                answer: || Err(ratv::Error::Timeout),
                ..FakeTv::new()
            };
            let (actor, _token) = fake_lane_actor("play-hangs", fake.paused_api(), tv);
            let begin = Instant::now();
            // Own limit: the read ends at its deadline, see `the_read_ends_after_8_s`.
            let read_end = crate::apple_music::api::DEADLINE + Duration::from_secs(1);
            for _ in 0..3 {
                let play = play_music("am:album:1");
                actor.send(play).await.unwrap().expect("accepted");
                lane_idle_within("the end of the song read", &actor, read_end).await;
            }
            assert!(begin.elapsed() < COMMAND_TIMEOUT_WINDOW);
            let counts = || {
                actor.send(Run(|act: &mut AppleTvActor| {
                    (act.command_timeouts.len(), act.connects, act.status)
                }))
            };
            assert_eq!((0, 0, DeviceStatus::Connected), counts().await.unwrap());
            assert_eq!(3, fake.paths().len());
            let (_, got) = fake_lane_got(&actor).await;
            assert_eq!(Vec::<Queue>::new(), got, "no read gave a song");
            // A ratv call that times out counts.
            actor
                .send(play_music("am:song:1"))
                .await
                .unwrap()
                .expect("accepted");
            lane_idle_within("the end of the play", &actor, read_end).await;
            assert_eq!(1, counts().await.unwrap().0);
            assert_eq!(vec![queue_of(&[1])], fake_lane_got(&actor).await.1);
        })
        .await;
    }

    /// A `pause` that comes while a play reads its songs runs after the play.
    #[tokio::test]
    async fn a_pause_runs_after_the_play() {
        local(async {
            let gate = Gate::new();
            let held = gate.clone();
            let fake =
                FakeApple::start(move |_| Reply::Gated(held.clone(), Box::new(songs_page([1, 2]))))
                    .await;
            let (actor, _token) = fake_lane_actor("play-pause", fake.api(), FakeTv::new());
            actor
                .send(play_music("am:playlist:pl.1"))
                .await
                .unwrap()
                .expect("accepted");
            let mut seen = Vec::new();
            until("the song read", || {
                seen.extend(fake.take());
                !seen.is_empty()
            })
            .await;
            actor.send(pause()).await.unwrap().expect("accepted");
            assert_eq!((1, false), queue(&actor).await, "the pause waits");
            assert_eq!((Vec::new(), Vec::new()), fake_lane_got(&actor).await);
            gate.open();
            let mut calls = Vec::new();
            until_async(
                "the pause",
                async || {
                    calls.extend(fake_lane_got(&actor).await.0);
                    calls.len()
                },
                |&n| n == 2,
            )
            .await;
            assert!(
                matches!(calls.as_slice(), [Call::PlayMusic(_), Call::Pause]),
                "{calls:?}"
            );
            assert_eq!(1, seen.len(), "{seen:?}");
        })
        .await;
    }

    /// A `pause` that waits longer than 10 s behind a slow play is dropped. The play runs.
    #[tokio::test(start_paused = true)]
    async fn a_pause_behind_a_slow_play_is_dropped() {
        local(async {
            keep_logs();
            let fake = FakeApple::start(|_| Reply::Status(500)).await;
            let tv = FakeTv {
                // Own limit: a ratv call longer than the wait of the pause.
                delay: COMMAND_MAX_WAIT + Duration::from_secs(1),
                ..FakeTv::new()
            };
            let (actor, _token) = fake_lane_actor("play-slow", fake.paused_api(), tv);
            actor
                .send(play_music("am:song:1"))
                .await
                .unwrap()
                .expect("accepted");
            actor.send(pause()).await.unwrap().expect("accepted");
            // Own limit: the ratv call of the fake and a little more.
            let within = COMMAND_MAX_WAIT + Duration::from_secs(2);
            lane_idle_within("the end of the play", &actor, within).await;
            let (calls, got) = fake_lane_got(&actor).await;
            assert!(
                matches!(calls.as_slice(), [Call::PlayMusic(_)]),
                "{calls:?}"
            );
            assert_eq!(vec![queue_of(&[1])], got);
            let logs = take_logs();
            assert!(
                logs.iter()
                    .any(|(_, line)| line.ends_with("not sent: waited too long")),
                "{logs:?}"
            );
            assert_eq!(Vec::<String>::new(), fake.paths(), "a song needs no read");
        })
        .await;
    }

    /// A play whose first try finds no MRP while an MRP join runs is sent once more. The first try
    /// sends no request to Apple; the second try reads the songs in its own run and plays them.
    #[tokio::test]
    async fn the_send_once_more_reads_the_songs() {
        local(async {
            keep_logs();
            let fake = FakeApple::start(|_| songs_page([1, 2])).await;
            let tv = FakeTv {
                mrp: std::cell::Cell::new(false),
                joins: true,
                ..FakeTv::new()
            };
            let (actor, _token) = fake_lane_actor("play-again", fake.api(), tv);
            actor
                .send(Run(|act: &mut AppleTvActor| {
                    // A join whose deadline has come: the runs do not wait for it, and it still
                    // counts as running at the end of the first try.
                    act.mrp_join.send_replace(Some(Instant::now()));
                }))
                .await
                .unwrap();
            actor
                .send(play_music("am:playlist:pl.1"))
                .await
                .unwrap()
                .expect("accepted");
            let mut got = Vec::new();
            let mut calls = Vec::new();
            // The lane keeps a call when it ends, after its queue reached ratv: wait for both.
            until_async(
                "the play of the second try",
                async || {
                    let (c, g) = fake_lane_got(&actor).await;
                    calls.extend(c);
                    got.extend(g);
                    (calls.len(), got.len())
                },
                |&(c, g)| c >= 2 && g > 0,
            )
            .await;
            assert_eq!(vec![queue_of(&[1, 2])], got);
            assert!(
                matches!(calls.as_slice(), [Call::PlayMusic(_), Call::PlayMusic(_)]),
                "{calls:?}"
            );
            assert_eq!(1, fake.paths().len(), "one read, in the second try");
            let logs = take_logs();
            assert!(
                logs.iter()
                    .any(|(_, line)| line.ends_with("play_media not sent, sending again")),
                "{logs:?}"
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
                ends: None,
            };
            actor.send(voice).await.unwrap().expect("accepted");
            // Time for a stop of the run that must not come.
            tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
            assert_eq!((0, false), queue(&actor).await, "the run holds the lock");
        })
        .await;
    }

    /// A `Disconnect` ends a long run, which frees the command lock, so the close comes at
    /// once. A single command is not ended: the `Disconnect` waits for it.
    #[tokio::test(start_paused = true)]
    async fn disconnect_ends_a_long_run_and_waits_for_a_single_command() {
        local(async {
            let actor = idle_actor("disconnect-ends-sequence");
            joining(&actor).await;
            actor.send(sequence()).await.unwrap().expect("accepted");
            assert_eq!((0, false), queue(&actor).await, "the run holds the lock");
            actor.send(DeviceMsg::Disconnect).await.unwrap();
            // The wait of the `Disconnect` ends later than the limit of this check.
            until_async_within(
                "the close after the end of the run",
                DISCONNECT_WAIT / 4,
                async || status_and_want(&actor).await,
                |&state| state == (DeviceStatus::Disconnected, false),
            )
            .await;
            assert_eq!((0, true), queue(&actor).await, "the run has ended");

            let actor = idle_actor("disconnect-keeps-key");
            joining(&actor).await;
            actor.send(key()).await.unwrap().expect("accepted");
            actor.send(DeviceMsg::Disconnect).await.unwrap();
            // Time for a stop of the single command that must not come.
            tokio::time::sleep(DISCONNECT_WAIT / 4).await;
            assert_eq!((0, false), queue(&actor).await, "the key holds the lock");
            assert_eq!(
                (DeviceStatus::Connected, false),
                status_and_want(&actor).await,
                "the wait keeps the connection"
            );
        })
        .await;
    }

    /// A `Connect` in the wait of a `Disconnect` keeps the connection. The long run that the
    /// `Disconnect` ended stays ended.
    #[tokio::test(start_paused = true)]
    async fn connect_in_the_disconnect_wait_does_not_bring_back_a_long_run() {
        local(async {
            let actor = idle_actor("disconnect-connect-sequence");
            joining(&actor).await;
            actor.send(sequence()).await.unwrap().expect("accepted");
            assert_eq!((0, false), queue(&actor).await, "the run holds the lock");
            // Queued together, so the `Connect` comes in the wait of the `Disconnect`.
            actor.do_send(DeviceMsg::Disconnect);
            actor.send(DeviceMsg::Connect).await.unwrap();
            // The wait for the join ends later than the limit of this check.
            until_async_within(
                "the end of the sequence",
                SEND_AGAIN_DELAY,
                async || queue(&actor).await,
                |&state| state == (0, true),
            )
            .await;
            assert_eq!(
                (DeviceStatus::Connected, true),
                status_and_want(&actor).await,
                "the connection is kept"
            );
        })
        .await;
    }

    /// A close of the connection does not end a long run: a run that waits to be sent again
    /// starts a connect after the close.
    #[tokio::test(start_paused = true)]
    async fn close_does_not_end_a_long_run_that_waits_to_be_sent_again() {
        local(async {
            // The connect at the end is the only IO. Paused time keeps the order of the steps.
            let actor = idle_actor("close-keeps-sequence");
            joining(&actor).await;
            actor.send(sequence()).await.unwrap().expect("accepted");
            // Without a real connection the run fails and waits to be sent again.
            actor
                .send(Run(|act: &mut AppleTvActor| act.end_mrp_join()))
                .await
                .unwrap();
            // Part of the time check: the failed run waits `SEND_AGAIN_DELAY` to be sent again.
            tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
            // A lost connection: the close, and no reconnect timer.
            let (stops, connects) = actor
                .send(RunCtx(|act: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                    let stops = *act.stop.borrow();
                    act.close(ctx);
                    act.set_status(DeviceStatus::Disconnected);
                    (*act.stop.borrow() == stops, act.connects)
                }))
                .await
                .unwrap();
            assert!(stops, "the close stops no run");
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

    /// A `Disconnect` without a connection ends a long run that waits to be sent again, so a
    /// `Connect` right after it does not send the run.
    #[tokio::test(start_paused = true)]
    async fn disconnect_without_a_connection_ends_a_run_that_waits_to_be_sent_again() {
        local(async {
            let actor = idle_actor("disconnect-ends-send-again");
            joining(&actor).await;
            actor.send(sequence()).await.unwrap().expect("accepted");
            // Without a real connection the run fails and waits to be sent again.
            actor
                .send(Run(|act: &mut AppleTvActor| act.end_mrp_join()))
                .await
                .unwrap();
            // Part of the time check: the failed run waits `SEND_AGAIN_DELAY` to be sent again.
            tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
            let connects = actor
                .send(RunCtx(|act: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                    act.close(ctx);
                    act.set_status(DeviceStatus::Disconnected);
                    act.connects
                }))
                .await
                .unwrap();
            assert_eq!((0, false), queue(&actor).await, "waits to be sent again");
            // Queued together, so no pass of the actor runs between them.
            actor.do_send(DeviceMsg::Disconnect);
            actor.do_send(DeviceMsg::Connect);
            let after = actor
                .send(Run(|act: &mut AppleTvActor| act.connects))
                .await
                .unwrap();
            assert_eq!(connects + 1, after, "only the `Connect` starts a connect");
            // The run would hold the lock until `SEND_AGAIN_DELAY` is over, and then for its
            // second try.
            until_async_within(
                "the end of the run",
                SEND_AGAIN_DELAY / 4,
                async || queue(&actor).await,
                |&state| state == (0, true),
            )
            .await;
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

    /// The press that woke the Remote and the standby that came with it, in one mailbox batch:
    /// the `send_cmd` with `repeat: 5` waits for the MRP join, so the standby end does not stop
    /// it, and it runs after the join. Without a device the run fails and waits to be sent
    /// again, so it holds the command lock.
    #[tokio::test(start_paused = true)]
    async fn standby_end_keeps_a_long_run_of_the_same_batch() {
        local(async {
            let actor = idle_actor("standby-end-same-batch");
            joining(&actor).await;
            let repeat = command(
                EntityKind::Remote,
                "send_cmd",
                serde_json::json!({ "command": "CURSOR_UP", "repeat": 5 }),
            );
            // Queued together, so the actor handles both before the wait of the run is polled.
            // The answer is not read.
            drop(actor.send(repeat));
            actor.do_send(DeviceMsg::StandbyEnded);
            // Time for a stop of the run that must not come.
            tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
            assert_eq!((0, false), queue(&actor).await, "the run holds the lock");
            actor
                .send(Run(|act: &mut AppleTvActor| act.end_mrp_join()))
                .await
                .unwrap();
            // Part of the time check: the run fails, waits `SEND_AGAIN_DELAY` to be sent again,
            // and its second try ends at once without a connection. A stopped run frees the lock
            // without that wait.
            tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
            assert_eq!((0, false), queue(&actor).await, "waits to be sent again");
            queue_becomes("the end of the second try", &actor, (0, true)).await;
            assert_eq!(
                (DeviceStatus::Connected, true),
                status_and_want(&actor).await
            );
        })
        .await;
    }

    /// A long run that waits for the MRP join and for the command lock of a single command is
    /// kept at a standby end: it runs when the lock is free.
    #[tokio::test(start_paused = true)]
    async fn standby_end_keeps_a_waiting_long_run() {
        local(async {
            let actor = idle_actor("standby-end-waiting-run");
            let guard = connected_with_running_command(&actor).await;
            joining(&actor).await;
            actor.send(sequence()).await.unwrap().expect("accepted");
            actor.send(DeviceMsg::StandbyEnded).await.unwrap();
            // Time for a stop of the wait that must not come.
            tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
            assert_eq!((1, false), queue(&actor).await, "the sequence waits");
            actor
                .send(Run(|act: &mut AppleTvActor| act.end_mrp_join()))
                .await
                .unwrap();
            drop(guard);
            // Without a real connection the sequence fails and waits to be sent again.
            queue_becomes("the run of the sequence", &actor, (0, false)).await;
        })
        .await;
    }

    /// A long run that sent nothing and waits to be sent once more is kept at a standby end.
    #[tokio::test(start_paused = true)]
    async fn standby_end_keeps_a_run_that_waits_to_be_sent_again() {
        local(async {
            let actor = idle_actor("standby-end-send-again");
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
            actor.send(DeviceMsg::StandbyEnded).await.unwrap();
            // Part of the time check: a stop would end the wait before `SEND_AGAIN_DELAY` is over.
            tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
            assert_eq!(
                (0, false),
                queue(&actor).await,
                "still waits to be sent again"
            );
        })
        .await;
    }

    /// A single command that waits for the MRP join and for the command lock is sent after a
    /// standby end: the end does not count as a disconnect.
    #[tokio::test(start_paused = true)]
    async fn standby_end_sends_a_waiting_single_command() {
        local(async {
            let actor = idle_actor("standby-end-waiting-key");
            let guard = connected_with_running_command(&actor).await;
            joining(&actor).await;
            actor.send(key()).await.unwrap().expect("accepted");
            actor.send(DeviceMsg::StandbyEnded).await.unwrap();
            assert_eq!((1, false), queue(&actor).await, "the key waits");
            actor
                .send(Run(|act: &mut AppleTvActor| act.end_mrp_join()))
                .await
                .unwrap();
            drop(guard);
            // Without a real connection the key fails and waits to be sent again.
            queue_becomes("the run of the key", &actor, (0, false)).await;
        })
        .await;
    }

    /// The run of the last hold has started, as [`AppleTvActor::run_command`] marks it. Without
    /// a device a run of the actor sends nothing and waits to be sent again, so a test that
    /// needs a run that sends marks it by hand.
    async fn hold_run_started(actor: &DeviceAddr) {
        actor
            .send(Run(|act: &mut AppleTvActor| {
                let id = act.holds.last_hold();
                act.holds.run_started(id);
            }))
            .await
            .unwrap();
    }

    /// A key hold whose run started ends at a standby end without a stop of all runs: the run
    /// itself sends the key up, see `standby_end_releases_a_held_key_that_sends`. A later
    /// release ends nothing.
    #[tokio::test(start_paused = true)]
    async fn standby_end_ends_a_started_key_hold() {
        local(async {
            let actor = idle_actor("standby-end-key");
            joining(&actor).await;
            hold(&actor, Action::Press(Key::Select))
                .await
                .expect("accepted");
            let (held, stops) = hold_state(&actor).await;
            assert_eq!(
                Some(Held::Key {
                    epoch: stops,
                    key: Key::Select
                }),
                held
            );
            hold_run_started(&actor).await;
            actor.send(DeviceMsg::StandbyEnded).await.unwrap();
            assert_eq!((None, stops), hold_state(&actor).await, "ended, no stop");
            press_and_hold(&actor, PressAndHold::Release)
                .await
                .expect("ok");
            assert_eq!(
                (None, stops),
                hold_state(&actor).await,
                "the release ends nothing"
            );
        })
        .await;
    }

    /// Starts the run of a kept volume hold with `run_command`, as `start_run` does once the run
    /// has the command lock, and then runs `then` in the same handler, before the first try
    /// ends. Without a device the first try sends nothing, so it goes to `send_again`, as in
    /// `start_run`. The actor connects, as in `connecting_actor`, so that a connect asked in
    /// `then` keeps that connect and does no IO.
    async fn run_volume_hold_then(
        actor: &DeviceAddr,
        then: impl FnOnce(&mut AppleTvActor, &mut Ctx<AppleTvActor>) + Send + 'static,
    ) {
        actor
            .send(RunCtx(move |act: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                act.want = true;
                act.set_status(DeviceStatus::Connecting);
                let HoldKind::Repeat { pause } = HoldKind::of(&Action::VolumeUp) else {
                    panic!("volume up is a repeat hold");
                };
                let mut run = remote::RemoteRun::once(Action::VolumeUp);
                run.repeat_pause = Some(pause);
                let all = act.stop.borrow().all;
                let id = act.holds.new_hold();
                act.holds.keep(Held::Repeat { epoch: all });
                let start = Start {
                    until_stop: UntilStop::of(&run, all),
                    hold: Some(id),
                    ..Start::queued(run.is_long().then_some(all), act.disconnect_count())
                }
                .at_run(true);
                let guard = act.cmd_lock.clone().try_lock_owned().expect("a free lock");
                let generation = act.generation;
                act.run_command(
                    "volume_up",
                    run,
                    guard,
                    start,
                    ctx,
                    move |mut end, act, ctx| {
                        if let Some(e) = end.first_error.take() {
                            act.send_again(end, e, start, generation, ctx);
                        }
                    },
                );
                then(act, ctx);
            }))
            .await
            .unwrap();
    }

    /// A standby found with its end, in [`run_volume_hold_then`].
    fn standby_end(act: &mut AppleTvActor, ctx: &mut Ctx<AppleTvActor>) {
        act.dispatch(DeviceMsg::StandbyEnded, ctx);
    }

    /// `run_command` marks the run of a hold as started: a standby end then ends the kept hold.
    #[tokio::test(start_paused = true)]
    async fn run_command_marks_the_run_of_a_hold_started() {
        local(async {
            let actor = idle_actor("run-marks-hold");
            run_volume_hold_then(&actor, standby_end).await;
            assert_eq!(None, hold_state(&actor).await.0, "ended");
        })
        .await;
    }

    /// A repeat hold that a standby end ended while its first try ran is not sent again when
    /// that try sent nothing: its repeat would not end, because the release of the library
    /// finds no kept hold. The lock is free at once, without the wait of `send_again`.
    #[tokio::test(start_paused = true)]
    async fn standby_end_drops_the_retry_of_an_ended_hold() {
        local(async {
            let actor = idle_actor("standby-end-no-retry");
            run_volume_hold_then(&actor, standby_end).await;
            // Part of the time check: a retry holds the lock for `SEND_AGAIN_DELAY` first.
            tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
            assert_eq!((0, true), queue(&actor).await, "no retry");
        })
        .await;
    }

    /// A long run watches both counts in its calls, from its epoch and the count of
    /// [`Stops::sends`] at its start. A single command watches none. The phase of a hold watches
    /// both, from its own epoch.
    #[test]
    fn stops_at_run_of_each_kind_of_run() {
        let long = Start::queued(Some(5), 0);
        assert_eq!((Some(StopAt::send(5, 3)), None), long.stops_at_run(3));
        let single = Start::queued(None, 0);
        assert_eq!((None, None), single.stops_at_run(3));
        let hold = Start {
            until_stop: Some(UntilStop {
                phase: Phase::KeyDown,
                epoch: 4,
            }),
            ..Start::queued(None, 0)
        };
        let phase = RunPhase {
            phase: Phase::KeyDown,
            at: StopAt::send(4, 3),
        };
        assert_eq!((None, Some(phase)), hold.stops_at_run(3));
    }

    /// The control of `standby_end_drops_the_retry_of_an_ended_hold`: without the standby end,
    /// the first try that sent nothing goes to `send_again`, which holds the lock.
    #[tokio::test(start_paused = true)]
    async fn kept_hold_whose_first_try_failed_waits_to_be_sent_again() {
        local(async {
            let actor = idle_actor("hold-retry-kept");
            run_volume_hold_then(&actor, |_, _| {}).await;
            // Part of the time check: the retry holds the lock for `SEND_AGAIN_DELAY` first.
            tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
            assert_eq!((0, false), queue(&actor).await, "waits to be sent again");
        })
        .await;
    }

    /// A repeat hold that its release ended while its first try ran is still sent once more
    /// when that try sent nothing: the first step is sent also when the release comes before it.
    /// The release moves [`Stops::all`], so the repeat of the second try ends at once.
    #[tokio::test(start_paused = true)]
    async fn released_hold_whose_first_try_failed_is_sent_again() {
        local(async {
            let actor = idle_actor("hold-retry-released");
            run_volume_hold_then(&actor, AppleTvActor::release).await;
            assert_eq!(
                None,
                hold_state(&actor).await.0,
                "the release ends the hold"
            );
            // Part of the time check: the retry holds the lock for `SEND_AGAIN_DELAY` first.
            tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
            assert_eq!((0, false), queue(&actor).await, "waits to be sent again");
        })
        .await;
    }

    /// A fast forward whose begin ran ends at a standby end, as at a `Disconnect`: its end waits
    /// behind the begin and then goes into the lost ends, which a connection sends at once.
    #[tokio::test(start_paused = true)]
    async fn standby_end_ends_a_seek_whose_begin_ran() {
        local(async {
            let actor = idle_actor("standby-end-seek");
            joining(&actor).await;
            hold(&actor, Action::FastForwardBegin)
                .await
                .expect("accepted");
            hold_run_started(&actor).await;
            actor.send(DeviceMsg::StandbyEnded).await.unwrap();
            assert_eq!(None, hold_state(&actor).await.0, "ended");
            let none = LostEnds::default();
            let fast_forward = ends(&[LostEnd::FastForward]);
            assert_eq!(
                (fast_forward, none),
                seek_ends(&actor).await,
                "the end waits behind the begin"
            );
            actor
                .send(Run(|act: &mut AppleTvActor| act.end_mrp_join()))
                .await
                .unwrap();
            // Without a device the begin fails, and its second try frees the lock after
            // `SEND_AGAIN_DELAY`.
            until_async_within(
                "the end in the lost ends",
                SEND_AGAIN_DELAY * 2,
                async || seek_ends(&actor).await,
                |&state| state == (none, fast_forward),
            )
            .await;
        })
        .await;
    }

    /// A volume hold whose begin waits, as the hold of the button that woke the Remote: a
    /// standby end keeps it and does not stop its run. The release then stops the repeat.
    #[tokio::test(start_paused = true)]
    async fn standby_end_keeps_a_hold_whose_begin_waits() {
        local(async {
            let actor = idle_actor("standby-end-hold-waits");
            joining(&actor).await;
            hold(&actor, Action::VolumeUp).await.expect("accepted");
            let (held, epoch) = hold_state(&actor).await;
            assert_eq!(Some(Held::Repeat { epoch }), held);
            actor.send(DeviceMsg::StandbyEnded).await.unwrap();
            assert_eq!((held, epoch), hold_state(&actor).await, "kept, no stop");
            assert_eq!(
                (0, false),
                queue(&actor).await,
                "the begin waits for the join"
            );
            press_and_hold(&actor, PressAndHold::Release)
                .await
                .expect("ok");
            assert_eq!(
                (None, epoch + 1),
                hold_state(&actor).await,
                "the release stops the repeat"
            );
        })
        .await;
    }

    /// A volume hold whose first try sent nothing and waits to be sent once more does not count
    /// as started: a standby end keeps it, and the release then stops the repeat.
    #[tokio::test(start_paused = true)]
    async fn standby_end_keeps_a_hold_that_waits_to_be_sent_again() {
        local(async {
            let actor = idle_actor("standby-end-hold-again");
            joining(&actor).await;
            hold(&actor, Action::VolumeUp).await.expect("accepted");
            let (held, epoch) = hold_state(&actor).await;
            actor
                .send(Run(|act: &mut AppleTvActor| act.end_mrp_join()))
                .await
                .unwrap();
            // Part of the time check: without a real connection the run fails and waits
            // `SEND_AGAIN_DELAY` to be sent again.
            tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
            assert_eq!((0, false), queue(&actor).await, "waits to be sent again");
            actor.send(DeviceMsg::StandbyEnded).await.unwrap();
            assert_eq!((held, epoch), hold_state(&actor).await, "kept, no stop");
            press_and_hold(&actor, PressAndHold::Release)
                .await
                .expect("ok");
            assert_eq!(
                (None, epoch + 1),
                hold_state(&actor).await,
                "the release stops the repeat"
            );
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

    /// `CLEAR_IMAGE_CACHE` without a connection is answered OK and forgets the images. It
    /// starts no connect and no run, and ends no long run. In a sequence, the other names run
    /// as without it.
    #[tokio::test]
    async fn clear_image_cache_needs_no_connection() {
        local(async {
            let actor = idle_actor("clear-images");
            let image = crate::test_support::artwork("art").await;
            let remember = || {
                let image = image.clone();
                actor.send(Run(move |act: &mut AppleTvActor| {
                    act.s.title = Some("Movie".into());
                    act.item_art.remember(act.s.item_key(), image);
                }))
            };
            let state = || {
                actor.send(Run(|act: &mut AppleTvActor| {
                    (
                        act.item_art.get(act.s.item_key()).is_some(),
                        act.timers.connect.is_some(),
                        act.status,
                        act.stop.borrow().all,
                    )
                }))
            };
            let stops = state().await.expect("send").3;
            let idle = (false, false, DeviceStatus::Disconnected, stops);
            let clear = serde_json::json!({ "command": "CLEAR_IMAGE_CACHE" });
            for cmd in [
                command(EntityKind::Remote, "send_cmd", clear),
                command(EntityKind::MediaPlayer, "CLEAR_IMAGE_CACHE", Value::Null),
            ] {
                remember().await.expect("send");
                assert_eq!(Ok(()), actor.send(cmd).await.expect("send"));
                assert_eq!(idle, state().await.expect("send"));
                assert_eq!((0, true), queue(&actor).await);
            }

            let params = serde_json::json!({ "sequence": ["CLEAR_IMAGE_CACHE", "CURSOR_UP"] });
            let sequence = || command(EntityKind::Remote, "send_cmd_sequence", params.clone());
            let mut run = sequence().run;
            assert!(take_clear_image_cache(&mut run));
            assert_eq!(vec![Action::Press(Key::Up)], run.actions);
            let planned = Run(move |act: &mut AppleTvActor| {
                act.want = true;
                act.set_status(DeviceStatus::Connected);
                act.s.power = Power::Off;
                act.plan(&run).expect("plan")
            });
            let calls = actor.send(planned).await.expect("send");
            assert_eq!(vec![Call::TurnOn, Call::Press(Key::Up)], calls);
            remember().await.expect("send");
            assert_eq!(
                Err(ServiceError::NotConnected),
                actor.send(sequence()).await.expect("send")
            );
            assert!(!state().await.expect("send").0);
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
        let tx = watch::Sender::new(Stops::default());
        // Own limit: the time in which no stop must come. With paused time, a stop that comes
        // is seen before this time.
        let wait =
            |epoch| tokio::time::timeout(Duration::from_millis(50), stopped(tx.subscribe(), epoch));
        assert!(wait(Some(StopAt::wait(0))).await.is_err(), "no stop yet");
        tx.send_modify(|s| s.all += 1);
        assert!(
            wait(Some(StopAt::wait(0))).await.is_ok(),
            "stop after the epoch"
        );
        assert!(wait(None).await.is_err(), "a short run cannot be stopped");
    }

    #[tokio::test(start_paused = true)]
    async fn until_stopped_ends_a_long_run_at_a_stop() {
        let tx = watch::Sender::new(Stops::default());
        let done = until_stopped(async { 1 }, tx.subscribe(), Some(StopAt::wait(0)));
        assert_eq!(Some(1), done.await, "no stop");
        let mut run = std::pin::pin!(until_stopped(
            std::future::pending::<()>(),
            tx.subscribe(),
            Some(StopAt::wait(0))
        ));
        // Own limit: the time in which the run must not end. With paused time, an end that
        // comes is seen before this time.
        let early = tokio::time::timeout(Duration::from_millis(50), &mut run);
        assert!(early.await.is_err(), "the run goes on");
        tx.send_modify(|s| s.all += 1);
        assert_eq!(None, run.await, "stopped in the run");
        let late = until_stopped(async { 1 }, tx.subscribe(), Some(StopAt::wait(0)));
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
                (act.holds.held(), act.stop.borrow().all)
            }))
            .await
            .unwrap()
    }

    /// The seek ends that wait behind their begin, and the lost ends.
    async fn seek_ends(actor: &DeviceAddr) -> (LostEnds, LostEnds) {
        actor
            .send(Run(|act: &mut AppleTvActor| {
                (act.holds.queued_ends(), act.holds.lost())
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

    /// A hold of fast forward or rewind keeps the end action. The release queues the end
    /// behind the begin: it waits for the command lock, outside of the lost ends.
    #[tokio::test(start_paused = true)]
    async fn release_ends_the_seek_of_a_hold() {
        local(async {
            for (name, begin, seek, lost_end) in [
                (
                    "hold-ff",
                    Action::FastForwardBegin,
                    Seek::FastForward,
                    LostEnd::FastForward,
                ),
                (
                    "hold-rewind",
                    Action::RewindBegin,
                    Seek::Rewind,
                    LostEnd::Rewind,
                ),
            ] {
                let actor = idle_actor(name);
                joining(&actor).await;
                hold(&actor, begin).await.expect("accepted");
                assert_eq!((0, false), queue(&actor).await, "{name}: the begin runs");
                let (held, _) = hold_state(&actor).await;
                assert_eq!(Some(Held::Seek(seek)), held, "{name}");
                press_and_hold(&actor, PressAndHold::Release)
                    .await
                    .expect("ok");
                assert_eq!((1, false), queue(&actor).await, "{name}: the end waits");
                assert_eq!(None, hold_state(&actor).await.0, "{name}");
                let waiting = (ends(&[lost_end]), LostEnds::default());
                assert_eq!(waiting, seek_ends(&actor).await, "{name}");
                // One release for each hold: a second one runs nothing.
                press_and_hold(&actor, PressAndHold::Release)
                    .await
                    .expect("ok");
                assert_eq!((1, false), queue(&actor).await, "{name}: no second end");
                assert_eq!(waiting, seek_ends(&actor).await, "{name}");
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
            for (name, action, key) in [
                ("hold-key", Action::Press(Key::Up), Key::Up),
                ("hold-key-play-pause", Action::PlayPauseKey, Key::PlayPause),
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
                assert_eq!(Some(Held::Key { epoch, key }), held, "{name}");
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
            let key_held = Held::Key {
                epoch,
                key: Key::Select,
            };
            assert_eq!(Some(key_held), held);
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
            assert_eq!(
                Some(Held::Key {
                    epoch,
                    key: Key::Up
                }),
                held
            );
            assert_eq!(
                (0, false),
                queue(&actor).await,
                "the first run has the lock"
            );
            hold(&actor, Action::Press(Key::Down))
                .await
                .expect("accepted");
            let epoch = epoch + 2;
            let held = Held::Key {
                epoch,
                key: Key::Down,
            };
            assert_eq!((Some(held), epoch), hold_state(&actor).await);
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

    /// A `Disconnect` ends a kept repeat or key hold at once, before its wait for the command
    /// lock: the run gets its stop while the connection is still open.
    #[tokio::test(start_paused = true)]
    async fn disconnect_stops_the_repeat_or_key_of_a_hold() {
        local(async {
            for (name, action) in [
                ("hold-disconnect-repeat", Action::VolumeUp),
                ("hold-disconnect-key", Action::Press(Key::Up)),
            ] {
                let actor = idle_actor(name);
                joining(&actor).await;
                hold(&actor, action).await.expect("accepted");
                let (_, epoch) = hold_state(&actor).await;
                actor.send(DeviceMsg::Disconnect).await.unwrap();
                assert_eq!((None, epoch + 1), hold_state(&actor).await, "{name}");
                assert_eq!(
                    DeviceStatus::Connected,
                    status_and_want(&actor).await.0,
                    "{name}: the run still has the lock"
                );
            }
        })
        .await;
    }

    /// A `Disconnect` with a kept seek hold does not skip the end: it waits for the lock before
    /// the `Disconnect`. The begin, which still waits, is skipped.
    #[tokio::test(start_paused = true)]
    async fn disconnect_with_a_seek_hold_kept_does_not_skip_the_end() {
        local(async {
            let actor = idle_actor("hold-disconnect-seek");
            let guard = connected_with_running_command(&actor).await;
            // A join that has ended its wait lets the runs go on to the lock.
            actor
                .send(Run(|act: &mut AppleTvActor| {
                    act.mrp_join.send_replace(Some(Instant::now()));
                }))
                .await
                .unwrap();
            hold(&actor, Action::FastForwardBegin)
                .await
                .expect("accepted");
            // Only orders the steps: with paused time, the begin waits for the lock before the
            // `Disconnect`.
            tokio::time::sleep(Duration::from_millis(10)).await;
            actor.send(DeviceMsg::Disconnect).await.unwrap();
            assert_eq!(None, hold_state(&actor).await.0);
            assert_eq!((2, false), queue(&actor).await, "begin and end wait");
            drop(guard);
            // Without a handle, the end stays in the lost ends for the next connection. The
            // close follows at once.
            assert_eq!(
                (DeviceStatus::Disconnected, false),
                closed_with_lost_ends(&actor).await.0
            );
            assert_eq!(
                ends(&[LostEnd::FastForward]),
                closed_with_lost_ends(&actor).await.1,
                "the end ran"
            );
            // The release of the library after the close finds nothing to end.
            press_and_hold(&actor, PressAndHold::Release)
                .await
                .expect("ok");
            assert_eq!((0, true), queue(&actor).await, "no second end");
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

    /// Whether the release of the library follows the hold in [`hold_through_connect_at_once`].
    #[derive(Clone, Copy)]
    enum Release {
        No,
        BeforeTheFailure,
    }

    /// A hold of `action` on a new [`idle_actor`], which starts connect A, and the release when
    /// `release` says so. In the same handler, a Remote asks for the device, connect A fails and
    /// connect B starts at once. Both connects are stopped before their first poll, so the test
    /// does no IO. Then two passes of the actor poll the wait of the begin. Gives the actor, the
    /// stop count after the hold, and the setup: whether the ask set the connect at once, the
    /// number of connects started after connect A, and the status.
    async fn hold_through_connect_at_once(
        name: &str,
        action: Action,
        release: Release,
    ) -> (DeviceAddr, u64, (bool, u64, DeviceStatus)) {
        let actor = idle_actor(name);
        let setup = actor
            .send(RunCtx(move |act: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                let name = "send_cmd";
                let hold = HoldCommand {
                    name,
                    command: PressAndHold::Hold(action),
                };
                act.hold_command(hold, ctx).expect("accepted");
                let stops = act.stop.borrow().all;
                let connects = act.connects;
                if matches!(release, Release::BeforeTheFailure) {
                    let release = HoldCommand {
                        name,
                        command: PressAndHold::Release,
                    };
                    act.hold_command(release, ctx).expect("ok");
                }
                end_connect(act, ctx);
                act.dispatch(DeviceMsg::Connect, ctx);
                let at_once = act.retry.at_once();
                act.connect_failed(Instant::now(), ctx);
                end_connect(act, ctx);
                (stops, (at_once, act.connects - connects, act.status))
            }))
            .await
            .unwrap();
        // A wait that a handler starts is polled two passes later.
        for _ in 0..2 {
            step(&actor, Step::Nothing).await;
        }
        (actor, setup.0, setup.1)
    }

    /// A held button wakes the Remote while a connect runs, and that connect fails: the driver
    /// connects again at once, and the hold stays kept. Its id is not dropped, no stop comes, no
    /// end is lost, and the begin waits for the next connect. When that connect fails too, the
    /// begin is not sent: the queue is empty and the lock is free.
    #[tokio::test(start_paused = true)]
    async fn hold_begin_waits_for_the_connect_at_once() {
        local(async {
            let mut got = Vec::new();
            for (name, action) in [
                ("hold-at-once-repeat", Action::VolumeUp),
                ("hold-at-once-key", Action::Press(Key::Up)),
                ("hold-at-once-seek", Action::FastForwardBegin),
            ] {
                let (actor, stops, setup) =
                    hold_through_connect_at_once(name, action, Release::No).await;
                let kept = actor
                    .send(Run(move |act: &mut AppleTvActor| {
                        (
                            act.holds.held().is_some(),
                            act.stop.borrow().all == stops,
                            act.holds.is_dropped(act.holds.last_hold()),
                            act.holds.waiting(),
                            act.holds.lost().is_empty(),
                        )
                    }))
                    .await
                    .unwrap();
                step(&actor, Step::ConnectFailed).await;
                got.push((name, setup, kept, queue_soon(&actor).await));
            }
            let want = |name| {
                (
                    name,
                    (true, 1, DeviceStatus::Connecting),
                    (true, true, false, 1, true),
                    (0, true),
                )
            };
            assert_eq!(
                vec![
                    want("hold-at-once-repeat"),
                    want("hold-at-once-key"),
                    want("hold-at-once-seek")
                ],
                got
            );
        })
        .await;
    }

    /// The release of a held fast forward before the connect fails: through the connect at once,
    /// the end stays behind its begin. A plain failure of the next connect moves it into the lost
    /// ends.
    #[tokio::test(start_paused = true)]
    async fn seek_end_stays_behind_its_begin_through_the_connect_at_once() {
        local(async {
            let (actor, _, setup) = hold_through_connect_at_once(
                "hold-at-once-seek-end",
                Action::FastForwardBegin,
                Release::BeforeTheFailure,
            )
            .await;
            let dropped = actor
                .send(Run(|act: &mut AppleTvActor| {
                    act.holds.is_dropped(act.holds.last_hold())
                }))
                .await
                .unwrap();
            let fast_forward = ends(&[LostEnd::FastForward]);
            let none = LostEnds::default();
            assert_eq!(
                (
                    (true, 1, DeviceStatus::Connecting),
                    (fast_forward, none),
                    false,
                    2
                ),
                (
                    setup,
                    seek_ends(&actor).await,
                    dropped,
                    waiting_commands(&actor).await
                )
            );
            step(&actor, Step::ConnectFailed).await;
            assert_eq!((none, fast_forward), seek_ends(&actor).await);
        })
        .await;
    }

    /// A command while [`MAX_WAITING_CMDS`] commands wait is refused, also the begin of a hold.
    /// The refusal is answered OK. The commands that wait stay, and the refused one stops no run.
    #[tokio::test(start_paused = true)]
    async fn command_is_refused_when_the_queue_is_full() {
        local(async {
            let actor = connecting_actor("queue-full").await;
            for i in 0..MAX_WAITING_CMDS {
                actor.send(key()).await.unwrap().expect("accepted");
                assert_eq!(i + 1, waiting_commands(&actor).await);
            }
            let (_, stops) = hold_state(&actor).await;
            let refused = Err(ServiceError::TooManyWaiting);
            assert!(ServiceError::TooManyWaiting.answers_ok(), "answered OK");
            assert_eq!(refused, actor.send(key()).await.unwrap());
            assert_eq!(refused, hold(&actor, Action::FastForwardBegin).await);
            assert_eq!(refused, hold(&actor, Action::Press(Key::Up)).await);
            assert_eq!(refused, hold(&actor, Action::VolumeUp).await);
            assert_eq!((None, stops), hold_state(&actor).await, "no hold, no stop");
            assert_eq!((MAX_WAITING_CMDS, true), queue(&actor).await);
        })
        .await;
    }

    /// The end of a seek hold is never refused: it waits behind its begin, also when that fills
    /// the queue.
    #[tokio::test(start_paused = true)]
    async fn seek_end_waits_beyond_a_full_queue() {
        local(async {
            let actor = connecting_actor("queue-full-seek-end").await;
            for _ in 1..MAX_WAITING_CMDS {
                actor.send(key()).await.unwrap().expect("accepted");
            }
            hold(&actor, Action::FastForwardBegin)
                .await
                .expect("accepted");
            assert_eq!(MAX_WAITING_CMDS, waiting_commands(&actor).await);
            let release = press_and_hold(&actor, PressAndHold::Release).await;
            assert_eq!(Ok(()), release);
            assert_eq!(MAX_WAITING_CMDS + 1, waiting_commands(&actor).await);
            let (queued, _) = seek_ends(&actor).await;
            assert!(!queued.is_empty(), "the end waits");
            let refused = Err(ServiceError::TooManyWaiting);
            assert_eq!(refused, actor.send(key()).await.unwrap());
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
                actor.send(RunCtx(close_hold)).await.unwrap();
                // Part of the time check: the wait to be sent again is over.
                tokio::time::sleep(SEND_AGAIN_DELAY).await;
                assert_eq!((0, of_hold), queue(&actor).await, "{name}");
            }
        })
        .await;
    }

    /// End the kept hold as a close of the connection does.
    fn close_hold(act: &mut AppleTvActor, ctx: &mut Ctx<AppleTvActor>) {
        act.end_hold(HoldExit::Close, ctx);
    }

    /// The status and the wish for a connection when the close has come, and the lost ends then.
    async fn closed_with_lost_ends(actor: &DeviceAddr) -> ((DeviceStatus, bool), LostEnds) {
        let state = async || {
            let status = status_and_want(actor).await;
            let lost = actor
                .send(Run(|act: &mut AppleTvActor| act.holds.lost()))
                .await
                .unwrap();
            (status, lost)
        };
        until_async_within("the close", SEND_AGAIN_DELAY / 4, state, |(status, _)| {
            status.0 == DeviceStatus::Disconnected
        })
        .await
    }

    /// The start values of the begin of the last hold, as `start_run` gives them.
    fn begin_start(act: &AppleTvActor) -> Start {
        Start {
            hold: Some(act.holds.last_hold()),
            ..Start::queued(None, act.disconnect_count())
        }
    }

    /// A release while the begin of a seek hold still waits: the begin is still sent, and the
    /// end waits behind it, outside of the lost ends, so no run before the begin sends it. A
    /// close then drops only the begin, and moves the end into the lost ends for the next
    /// connection. The end that waited then adds nothing.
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
            let ff = ends(&[LostEnd::FastForward]);
            let waiting = (ff, LostEnds::default());
            assert_eq!(waiting, seek_ends(&actor).await, "behind the begin");
            let reason = |act: &mut AppleTvActor| act.skip_reason(begin_start(act));
            assert_eq!(None, actor.send(Run(reason)).await.unwrap());
            step(&actor, Step::Close).await;
            let dropped = Some(Skip::HoldDropped);
            assert_eq!(dropped, actor.send(Run(reason)).await.unwrap());
            assert_eq!((LostEnds::default(), ff), seek_ends(&actor).await, "moved");
            drop(guard);
            assert_eq!((0, true), queue_soon(&actor).await, "both done");
            assert_eq!((LostEnds::default(), ff), seek_ends(&actor).await, "kept");
        })
        .await;
    }

    /// The begin of a hold is skipped after a long wait, a `Disconnect` and a close.
    #[tokio::test(start_paused = true)]
    async fn begin_of_a_hold_is_skipped() {
        local(async {
            let actor = idle_actor("hold-begin-skip");
            let begin = actor
                .send(Run(|act: &mut AppleTvActor| {
                    act.holds.new_hold();
                    begin_start(act)
                }))
                .await
                .unwrap();
            tokio::time::advance(COMMAND_MAX_WAIT + Duration::from_millis(1)).await;
            let reasons = actor
                .send(RunCtx(move |act: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                    let late = act.skip_reason(begin);
                    act.disconnects.fetch_add(1, Ordering::Relaxed);
                    let fresh = Start {
                        queued: Instant::now(),
                        ..begin
                    };
                    let disconnect = act.skip_reason(fresh);
                    close_hold(act, ctx);
                    let fresh = Start {
                        disconnects: act.disconnect_count(),
                        ..fresh
                    };
                    (late, disconnect, act.skip_reason(fresh))
                }))
                .await
                .unwrap();
            let skips = (
                Some(Skip::TooLate),
                Some(Skip::Disconnect),
                Some(Skip::HoldDropped),
            );
            assert_eq!(skips, reasons);
        })
        .await;
    }

    /// A seek end that leaves the queue clears the active seek when it is the same seek, as the
    /// planner does for an end action. Another active seek stays.
    #[tokio::test(start_paused = true)]
    async fn seek_end_that_waited_clears_the_same_seek() {
        local(async {
            let actor = idle_actor("seek-end-clears-seek");
            let seeks = actor
                .send(Run(|act: &mut AppleTvActor| {
                    let end_waited = |act: &mut AppleTvActor| {
                        act.holds.new_hold();
                        act.holds.keep(Held::Seek(Seek::Rewind));
                        let end = act.holds.end(HoldExit::Release, 0, WakeEnds::Send, false);
                        let (hold, seek) = end.seek_end.expect("a seek end");
                        act.seek_end_waited(hold, seek);
                    };
                    act.seek = Some(Seek::Rewind);
                    end_waited(act);
                    let same = act.seek;
                    act.seek = Some(Seek::FastForward);
                    end_waited(act);
                    (same, act.seek)
                }))
                .await
                .unwrap();
            assert_eq!((None, Some(Seek::FastForward)), seeks);
        })
        .await;
    }

    /// The release of a seek hold comes while another run holds the command lock, and a
    /// `Disconnect` follows. The end is not skipped. The begin is skipped.
    #[tokio::test(start_paused = true)]
    async fn end_released_before_a_disconnect_is_not_skipped() {
        local(async {
            let actor = idle_actor("hold-release-then-disconnect");
            let guard = connected_with_running_command(&actor).await;
            // A join that has ended its wait lets the runs go on to the lock.
            actor
                .send(Run(|act: &mut AppleTvActor| {
                    act.mrp_join.send_replace(Some(Instant::now()));
                }))
                .await
                .unwrap();
            hold(&actor, Action::FastForwardBegin)
                .await
                .expect("accepted");
            press_and_hold(&actor, PressAndHold::Release)
                .await
                .expect("ok");
            // Only orders the steps: with paused time, the begin and the end wait for the lock
            // before the `Disconnect`.
            tokio::time::sleep(Duration::from_millis(10)).await;
            actor.send(DeviceMsg::Disconnect).await.unwrap();
            assert_eq!((2, false), queue(&actor).await, "begin and end wait");
            drop(guard);
            // Without a handle, the end stays in the lost ends for the next connection.
            let (status, kept) = closed_with_lost_ends(&actor).await;
            assert_eq!((DeviceStatus::Disconnected, false), status);
            assert_eq!(ends(&[LostEnd::FastForward]), kept, "the end ran");
        })
        .await;
    }

    /// Lost ends of which `kept` failed, without a timeout.
    const fn failed(kept: LostEnds) -> LostSent {
        LostSent {
            kept,
            timed_out: false,
        }
    }

    /// The read of the power state counts only for the Companion connection that started it.
    /// An answer, the last failed try and a new Companion connection end it.
    #[tokio::test]
    async fn power_read_holds_until_it_ends() {
        local(async {
            let actor = idle_actor("power-read");
            actor
                .send(RunCtx(
                    |act: &mut AppleTvActor, ctx: &mut Ctx<AppleTvActor>| {
                        use ratv::companion::AttentionState;
                        assert_eq!(WakeEnds::Send, act.wake_ends(), "no read");
                        act.power_pending = Some(act.companion_gen);
                        assert_eq!(WakeEnds::Hold, act.wake_ends(), "read runs");
                        act.set_attention(ctx, AttentionState::Awake);
                        assert_eq!(None, act.power_pending, "answer");
                        assert_eq!(WakeEnds::Send, act.wake_ends(), "awake");
                        act.set_attention(ctx, AttentionState::Asleep);
                        assert_eq!(WakeEnds::Hold, act.wake_ends(), "asleep");

                        act.companion_gen += 1;
                        act.power_pending = Some(act.companion_gen);
                        act.power_read_failed(ctx);
                        assert_eq!(WakeEnds::Send, act.wake_ends(), "read failed");

                        // Without a handle the read cannot start: it ends at once.
                        act.power_pending = Some(act.companion_gen);
                        act.query_power(ctx, 0, false);
                        assert_eq!(WakeEnds::Send, act.wake_ends(), "no Companion");

                        act.power_pending = Some(act.companion_gen);
                        act.companion_gen += 1;
                        assert_eq!(WakeEnds::Send, act.wake_ends(), "new Companion connection");
                    },
                ))
                .await
                .expect("send");
        })
        .await;
    }

    /// The rule takes the power state only from the current Companion connection. The state
    /// of the UI and the attention of an older connection, which stay after a reconnect, do
    /// not count: a stale awake state does not send the ends while the read runs, and a stale
    /// standby does not hold them after the read failed.
    #[tokio::test]
    async fn wake_rule_ignores_the_power_of_an_older_connection() {
        local(async {
            let actor = idle_actor("power-stale");
            actor
                .send(RunCtx(
                    |act: &mut AppleTvActor, ctx: &mut Ctx<AppleTvActor>| {
                        use ratv::companion::AttentionState;
                        act.set_attention(ctx, AttentionState::Awake);
                        act.companion_gen += 1;
                        assert_eq!(Power::On, act.s.power);
                        act.power_pending = Some(act.companion_gen);
                        assert_eq!(WakeEnds::Hold, act.wake_ends(), "stale awake, read runs");

                        act.set_attention(ctx, AttentionState::Asleep);
                        act.companion_gen += 1;
                        assert_eq!(Power::Off, act.s.power);
                        act.power_pending = Some(act.companion_gen);
                        act.power_read_failed(ctx);
                        assert_eq!(
                            WakeEnds::Send,
                            act.wake_ends(),
                            "stale standby, read failed"
                        );
                    },
                ))
                .await
                .expect("send");
        })
        .await;
    }

    /// A close with a kept key hold or seek hold keeps its end, for the next connection. A
    /// close after the release of a key hold, or with a repeat hold, keeps nothing. After the
    /// release of a seek hold, its end waits behind the begin: the close keeps it too.
    #[tokio::test(start_paused = true)]
    async fn close_with_a_key_or_seek_hold_keeps_its_end() {
        local(async {
            for (name, action, release, kept) in [
                ("lost-key", Action::Press(Key::Up), false, lost(&[Key::Up])),
                ("lost-key-released", Action::Press(Key::Up), true, lost(&[])),
                ("lost-key-repeat", Action::VolumeUp, false, lost(&[])),
                (
                    "lost-ff",
                    Action::FastForwardBegin,
                    false,
                    ends(&[LostEnd::FastForward]),
                ),
                (
                    "lost-rewind",
                    Action::RewindBegin,
                    false,
                    ends(&[LostEnd::Rewind]),
                ),
                (
                    "lost-ff-released",
                    Action::FastForwardBegin,
                    true,
                    ends(&[LostEnd::FastForward]),
                ),
            ] {
                let actor = idle_actor(name);
                joining(&actor).await;
                hold(&actor, action).await.expect("accepted");
                if release {
                    press_and_hold(&actor, PressAndHold::Release)
                        .await
                        .expect("ok");
                }
                let after_close = actor
                    .send(RunCtx(|act: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                        close_hold(act, ctx);
                        act.holds.lost()
                    }))
                    .await
                    .unwrap();
                assert_eq!(kept, after_close, "{name}");
            }
        })
        .await;
    }

    /// The release comes first, so the close finds no hold. The key up of the run then fails at
    /// the closed connection, and the end of the run keeps the key.
    #[tokio::test(start_paused = true)]
    async fn failed_key_up_after_the_release_keeps_the_key() {
        local(async {
            let actor = idle_actor("lost-key-after-release");
            joining(&actor).await;
            hold(&actor, Action::Press(Key::Up))
                .await
                .expect("accepted");
            press_and_hold(&actor, PressAndHold::Release)
                .await
                .expect("ok");
            let kept = actor
                .send(RunCtx(
                    |act: &mut AppleTvActor, ctx: &mut Ctx<AppleTvActor>| {
                        close_hold(act, ctx);
                        let after_close = act.holds.lost();
                        let exec = ExecEnd::of(Err(ServiceError::NotConnected), false);
                        let generation = act.generation;
                        act.lost_ends_after_run(
                            LostSent::default(),
                            Some(LostEnd::Key(Key::Up)),
                            &exec,
                            generation,
                            ctx,
                        );
                        (after_close, act.holds.lost())
                    },
                ))
                .await
                .unwrap();
            assert_eq!((LostEnds::default(), lost(&[Key::Up])), kept);
        })
        .await;
    }

    /// Without a handle, lost ends are not sent: they wait for the next connection. The wait
    /// for the command lock frees the lock again.
    #[tokio::test]
    async fn lost_ends_wait_for_a_handle() {
        local(async {
            let actor = idle_actor("lost-key-no-handle");
            let guard = connected_with_running_command(&actor).await;
            actor
                .send(RunCtx(
                    |act: &mut AppleTvActor, ctx: &mut Ctx<AppleTvActor>| {
                        *act.holds.lost_mut() = ends(&[LostEnd::Key(Key::Up), LostEnd::Rewind]);
                        act.release_lost_ends(ctx);
                    },
                ))
                .await
                .unwrap();
            drop(guard);
            let state = async || {
                actor
                    .send(Run(|act: &mut AppleTvActor| {
                        let free = act.cmd_lock.clone().try_lock_owned().is_ok();
                        (free, act.take_lost_ends().is_none(), act.holds.lost())
                    }))
                    .await
                    .unwrap()
            };
            let end = until_async("the lock is free", state, |(free, ..)| *free).await;
            let kept = ends(&[LostEnd::Key(Key::Up), LostEnd::Rewind]);
            assert_eq!((true, true, kept), end);
        })
        .await;
    }

    /// A put back without a handle keeps the ends and holds no command lock: the next connect
    /// sends them.
    #[tokio::test]
    async fn put_back_keys_without_a_handle_wait_for_the_connect() {
        local(async {
            let actor = idle_actor("lost-key-put-back");
            let end = actor
                .send(RunCtx(
                    |act: &mut AppleTvActor, ctx: &mut Ctx<AppleTvActor>| {
                        let older = act.generation;
                        act.generation += 1;
                        act.keep_lost_ends(lost(&[Key::Left]), older, ctx);
                        act.keep_lost_ends(LostEnds::default(), older, ctx);
                        act.holds.lost()
                    },
                ))
                .await
                .unwrap();
            assert_eq!(lost(&[Key::Left]), end);
            assert_eq!((0, true), queue(&actor).await, "lock free");
        })
        .await;
    }

    /// At each exit, with each kind of kept hold and with none, the actor stops the run when the
    /// book says so, and its book ends in the same state as the book alone. Without a seek end,
    /// no command waits after the exit. Other tests cover the wait of a seek
    /// end, see `release_ends_the_seek_of_a_hold` and `stop_covers_a_seek_end_that_waits`.
    #[tokio::test(start_paused = true)]
    async fn end_hold_runs_what_the_book_gives() {
        let exits = [
            HoldExit::Release,
            HoldExit::Disconnect,
            HoldExit::StandbyEnded,
            HoldExit::Close,
            HoldExit::Stop,
            HoldExit::ConnectRetry,
        ];
        local(async {
            for (index, exit) in exits.into_iter().enumerate() {
                for kind in 0..4 {
                    let actor = idle_actor(&format!("end-hold-{index}-{kind}"));
                    joining(&actor).await;
                    let (want, got) = actor
                        .send(RunCtx(
                            move |act: &mut AppleTvActor, ctx: &mut Ctx<AppleTvActor>| {
                                let epoch = act.stop.borrow().all;
                                let id = act.holds.new_hold();
                                // A standby end ends only a hold whose run started.
                                if exit == HoldExit::StandbyEnded {
                                    act.holds.run_started(id);
                                }
                                *act.holds.lost_mut() = lost(&[Key::Left]);
                                let held = match kind {
                                    0 => Some(Held::Key {
                                        epoch,
                                        key: Key::Up,
                                    }),
                                    1 => Some(Held::Repeat { epoch }),
                                    2 => Some(Held::Seek(Seek::Rewind)),
                                    _ => None,
                                };
                                if let Some(held) = held {
                                    act.holds.keep(held);
                                }
                                let mut book = act.holds.clone();
                                let wake = act.wake_ends();
                                let end = book.end(exit, epoch, wake, act.tv.is_some());
                                act.end_hold(exit, ctx);
                                let stops = act.stop.borrow().all - epoch;
                                ((book, u64::from(end.stop_run)), (act.holds.clone(), stops))
                            },
                        ))
                        .await
                        .unwrap();
                    assert_eq!(want, got, "{exit:?}, kind {kind}");
                    let seek_end = kind == 2 && index < 3;
                    if !seek_end {
                        assert_eq!((0, true), queue(&actor).await, "{exit:?}: no run");
                    }
                }
            }
        })
        .await;
    }

    /// A stop right after the release of a seek hold, while the end waits behind the begin:
    /// the end goes into the lost ends, which the stop sends with a handle. Without a handle
    /// they stay in the set.
    #[tokio::test(start_paused = true)]
    async fn stop_covers_a_seek_end_that_waits() {
        local(async {
            let actor = idle_actor("stop-seek-end");
            let guard = connected_with_running_command(&actor).await;
            joining(&actor).await;
            hold(&actor, Action::RewindBegin).await.expect("accepted");
            press_and_hold(&actor, PressAndHold::Release)
                .await
                .expect("ok");
            let rewind = ends(&[LostEnd::Rewind]);
            assert_eq!((rewind, LostEnds::default()), seek_ends(&actor).await);
            actor
                .send(RunCtx(
                    |act: &mut AppleTvActor, ctx: &mut Ctx<AppleTvActor>| {
                        act.end_hold(HoldExit::Stop, ctx);
                    },
                ))
                .await
                .unwrap();
            assert_eq!((LostEnds::default(), rewind), seek_ends(&actor).await);
            drop(guard);
        })
        .await;
    }

    /// A timeout of a lost end counts as a command timeout when the handle is still the one
    /// that sent it, at the end of a run and after the sends of a connect. On an older handle,
    /// or without a timeout, it does not count. The end of the send clears the ends that are
    /// being sent.
    #[tokio::test(start_paused = true)]
    async fn lost_end_timeouts_count_on_the_same_handle() {
        local(async {
            let actor = idle_actor("lost-end-timeout");
            let counts = actor
                .send(RunCtx(
                    |act: &mut AppleTvActor, ctx: &mut Ctx<AppleTvActor>| {
                        let timed_out = LostSent {
                            kept: lost(&[Key::Up]),
                            timed_out: true,
                        };
                        let exec = ExecEnd::of(Ok(true), false);
                        let generation = act.generation;
                        let mut counts = Vec::with_capacity(4);
                        let key = Some(LostEnd::Key(Key::Down));
                        let _ = act.holds.take_for_run(WakeEnds::Send, false, key);
                        act.lost_ends_sent(timed_out, generation, ctx);
                        counts.push(act.command_timeouts.len());
                        let sending = act.holds.sending();
                        act.lost_ends_after_run(timed_out, None, &exec, generation, ctx);
                        counts.push(act.command_timeouts.len());
                        act.lost_ends_after_run(failed(lost(&[])), None, &exec, generation, ctx);
                        counts.push(act.command_timeouts.len());
                        act.generation += 1;
                        act.lost_ends_sent(timed_out, generation, ctx);
                        counts.push(act.command_timeouts.len());
                        (counts, sending)
                    },
                ))
                .await
                .unwrap();
            assert_eq!((vec![1, 2, 2, 2], LostEnds::default()), counts);
        })
        .await;
    }

    /// Lost ends are sent in order, and the ends that may not have reached the Apple TV are
    /// kept. The first timeout stops the send: the ends after it are kept unsent.
    #[tokio::test]
    async fn send_of_lost_ends_stops_after_a_timeout() {
        let all = ends(&[
            LostEnd::Key(Key::Up),
            LostEnd::Key(Key::Down),
            LostEnd::FastForward,
            LostEnd::Rewind,
        ]);
        let mut calls = Vec::new();
        let sent = send_each_lost_end(all, |end| {
            calls.push(end);
            std::future::ready(match end {
                LostEnd::Key(Key::Up) => Ok(()),
                LostEnd::Key(_) => Err(ratv::Error::NotConnected(Protocol::Mrp)),
                _ => Err(ratv::Error::Timeout),
            })
        })
        .await;
        let kept = ends(&[
            LostEnd::Key(Key::Down),
            LostEnd::FastForward,
            LostEnd::Rewind,
        ]);
        assert_eq!(
            LostSent {
                kept,
                timed_out: true
            },
            sent
        );
        let tried = [
            LostEnd::Key(Key::Up),
            LostEnd::Key(Key::Down),
            LostEnd::FastForward,
        ];
        assert_eq!(tried.as_slice(), calls, "no call after the timeout");

        calls.clear();
        let sent = send_each_lost_end(all, |end| {
            calls.push(end);
            std::future::ready(Err(ratv::Error::NotConnected(Protocol::Mrp)))
        })
        .await;
        assert_eq!(failed(all), sent, "no timeout");
        assert_eq!(all.iter().collect::<Vec<_>>(), calls, "each end is tried");
    }

    /// Each key that an advertised command keeps down at a hold has a bit in the set of lost
    /// ends, and each key of the set has such a command.
    #[test]
    fn each_held_key_of_a_command_fits_the_lost_ends() {
        let mut seen = LostEnds::default();
        for key in remote::held_keys() {
            assert!(LostEnds::bit(LostEnd::Key(key)).is_some(), "{key:?}");
            seen.add(LostEnd::Key(key));
        }
        let keys = LostEnds::ALL
            .iter()
            .filter(|end| matches!(end, LostEnd::Key(_)))
            .count();
        assert_eq!(keys, seen.iter().count(), "each key of the set");
    }

    /// The end that a failed run keeps: the key of a key hold whose plan succeeded. A tap and
    /// the begin of a seek keep nothing.
    #[test]
    fn run_end_gives_the_key_of_a_key_hold() {
        let start = Start::queued(None, 0);
        let id = HoldBook::default().new_hold();
        let ff_end = remote::RemoteRun::once(Action::FastForwardEnd);
        let key_down = remote::RemoteRun::once(Action::KeyDown(Key::Up));
        let key_hold = Start {
            until_stop: UntilStop::of(&key_down, 0),
            hold: Some(id),
            ..start
        };
        assert_eq!(
            Some(LostEnd::Key(Key::Up)),
            run_end(&key_down, key_hold, true)
        );
        assert_eq!(None, run_end(&key_down, key_hold, false), "not planned");
        let begin = remote::RemoteRun::once(Action::FastForwardBegin);
        let begin_run = Start {
            hold: Some(id),
            ..start
        };
        assert_eq!(None, run_end(&begin, begin_run, true), "begin");
        assert_eq!(None, run_end(&ff_end, start, true), "tap");
    }

    /// `may_go_on` for the error of a ratv call, as for a lost end.
    fn goes_on(e: ratv::Error) -> bool {
        may_go_on(&Err::<(), _>(ServiceError::from(e)), false)
    }

    /// A lost end stays after each error after which it may not have reached the Apple TV:
    /// not sent, closed, not connected, timeout, no answer.
    #[test]
    fn lost_end_kept_when_it_may_not_have_arrived() {
        assert!(!may_go_on(&Ok::<(), ServiceError>(()), false));
        for e in [
            ratv::Error::NotConnected(Protocol::Companion),
            ratv::Error::Closed,
            ratv::Error::SendTimeout("x"),
            ratv::Error::QueueFull,
            ratv::Error::Disconnected,
            ratv::Error::Timeout,
            ratv::Error::NoAnswer("x"),
            ratv::Error::Protocol("x"),
        ] {
            let what = e.to_string();
            assert!(goes_on(e), "{what}");
        }
        for e in [ServiceError::NotConnected, ServiceError::Timeout] {
            assert!(may_go_on(&Err::<(), _>(e), false));
        }
    }

    /// A lost end is cleared when the Apple TV answered with an error, or when ratv did not
    /// send it because the Apple TV said it cannot run it: sending it again gives the same
    /// answer.
    #[test]
    fn lost_end_cleared_when_the_apple_tv_answered() {
        for e in [
            ratv::Error::CommandFailed {
                send_error: 1,
                handler_status: 0,
            },
            // The answer to a seek end in standby.
            ratv::Error::CommandFailed {
                send_error: 0,
                handler_status: 107,
            },
            ratv::Error::NotListed(ratv::mrp::Command::EndFastForward),
            ratv::Error::VolumeNotAvailable,
            ratv::Error::NoChapter,
        ] {
            let what = e.to_string();
            assert!(!goes_on(e), "{what}");
        }
        let refused = ServiceError::NotSupported("x".into());
        assert!(!may_go_on(&Err::<(), _>(refused), false));
    }

    /// Only a key hold that failed after it may have sent the key down leaves the key down. A
    /// refusal keeps nothing. The key joins the lost ends that the run kept.
    #[tokio::test(start_paused = true)]
    async fn end_kept_after_a_failed_run_of_a_hold() {
        local(async {
            let actor = idle_actor("lost-end-failed-hold");
            let failed = |unsent| ExecEnd::of(Err(ServiceError::NotConnected), unsent);
            let up = Some(LostEnd::Key(Key::Up));
            for (what, held, exec, kept) in [
                ("key up failed", up, failed(false), lost(&[Key::Up])),
                ("released", up, ExecEnd::of(Ok(true), false), lost(&[])),
                ("nothing sent", up, failed(true), lost(&[])),
                ("no key hold", None, failed(false), lost(&[])),
                (
                    "key up refused",
                    up,
                    ExecEnd::of(Err(ServiceError::NotSupported("x".into())), false),
                    lost(&[]),
                ),
            ] {
                let after = actor
                    .send(RunCtx(
                        move |act: &mut AppleTvActor, ctx: &mut Ctx<AppleTvActor>| {
                            let generation = act.generation;
                            act.lost_ends_after_run(
                                LostSent::default(),
                                held,
                                &exec,
                                generation,
                                ctx,
                            );
                            act.holds.lost_mut().take()
                        },
                    ))
                    .await
                    .unwrap();
                assert_eq!(kept, after, "{what}");
            }
            let both = actor
                .send(RunCtx(
                    move |act: &mut AppleTvActor, ctx: &mut Ctx<AppleTvActor>| {
                        let generation = act.generation;
                        let home = LostSent {
                            kept: lost(&[Key::Home]),
                            timed_out: false,
                        };
                        act.lost_ends_after_run(home, up, &failed(false), generation, ctx);
                        act.holds.lost_mut().take()
                    },
                ))
                .await
                .unwrap();
            assert_eq!(lost(&[Key::Up, Key::Home]), both, "with kept ends");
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

    const REPEAT: Option<RunPhase> = Some(RunPhase {
        phase: Phase::Repeat {
            pause: Duration::from_millis(300),
        },
        at: StopAt::send(0, 0),
    });

    /// The calls of a hold of the Select key while the Apple TV is off.
    fn on_and_key_down() -> Vec<Call> {
        vec![Call::TurnOn, Call::KeyDown(Key::Select)]
    }

    /// The calls of [`on_and_key_down`] and the key up.
    fn on_key_down_and_up() -> Vec<Call> {
        vec![Call::TurnOn, Call::KeyDown(Key::Select), Call::KeyUp]
    }

    const KEY_DOWN: Option<RunPhase> = Some(RunPhase {
        phase: Phase::KeyDown,
        at: StopAt::send(0, 0),
    });

    /// The stops that the calls of a long run watch that starts with both counts at 0.
    const STOPS_AT_0: Option<StopAt> = Some(StopAt::send(0, 0));

    /// All calls run once, in order, and the key down is the last one. Then the run waits. At
    /// a stop it sends the key up and ends as done.
    #[tokio::test(start_paused = true)]
    async fn key_up_comes_at_the_stop_after_the_key_down() {
        let tx = watch::Sender::new(Stops::default());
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
        tx.send_modify(|s| s.all += 1);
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
        let tx = watch::Sender::new(Stops::default());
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
            tx.send_modify(|s| s.all += 1);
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
        let tx = watch::Sender::new(Stops { all: 1, sends: 0 });
        let calls = Calls::default();
        let fails = |failing: Call| {
            let calls = &calls;
            async move |call: Call| {
                calls.borrow_mut().push(call.clone());
                if call == failing {
                    Err(CallError::Tv(ratv::Error::Closed))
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
        assert!(matches!(error.error, CallError::Tv(ratv::Error::Closed)));
        assert_eq!(
            vec![Call::KeyDown(Key::Select), Call::KeyUp],
            *calls.borrow()
        );
    }

    /// All calls run once, in order. Then only the last call repeats, until a stop: the run
    /// ends as done.
    #[tokio::test(start_paused = true)]
    async fn repeat_sends_all_calls_once_and_then_the_last_call() {
        let tx = watch::Sender::new(Stops::default());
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
        tx.send_modify(|s| s.all += 1);
        assert!(matches!(run.await, Ok(true)), "a stop of the repeat is ok");
        assert_eq!(4, calls.borrow().len());
    }

    /// A stop while the calls of a hold run for the first time does not end them: all calls
    /// run, nothing repeats, and the run ends as done.
    #[tokio::test(start_paused = true)]
    async fn stop_before_the_repeat_does_not_end_the_first_calls() {
        let tx = watch::Sender::new(Stops::default());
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
            tx.send_modify(|s| s.all += 1);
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
        let tx = watch::Sender::new(Stops { all: 1, sends: 0 });
        let calls = Calls::default();
        let step = async |call| {
            calls.borrow_mut().push(call);
            Ok(())
        };
        let end = exec_run(on_and_press(), None, tx.subscribe(), STOPS_AT_0, step).await;
        assert!(matches!(end, Ok(false)), "{end:?}");
        assert!(calls.borrow().is_empty());
    }

    /// An error in the repeat ends the run. Something was sent, so it is not sent again.
    #[tokio::test(start_paused = true)]
    async fn error_in_the_repeat_ends_the_run() {
        let tx = watch::Sender::new(Stops::default());
        let calls = Calls::default();
        let step = async |call| {
            calls.borrow_mut().push(call);
            if calls.borrow().len() == 4 {
                Err(CallError::Tv(ratv::Error::NotConnected(Protocol::Mrp)))
            } else {
                Ok(())
            }
        };
        let end = exec_run(on_and_press(), REPEAT, tx.subscribe(), None, step).await;
        let error = end.expect_err("the fourth call fails");
        assert!(!error.unsent);
        assert!(matches!(
            error.error,
            CallError::Tv(ratv::Error::NotConnected(_))
        ));
        assert_eq!(4, calls.borrow().len());

        // The same error at the first call: nothing was sent.
        let step = async |_| Err(CallError::Tv(ratv::Error::NotConnected(Protocol::Mrp)));
        let end = exec_run(on_and_press(), REPEAT, tx.subscribe(), None, step).await;
        assert!(end.expect_err("the first call fails").unsent);
    }

    /// A run without calls ends at once, also with a repeat.
    #[tokio::test(start_paused = true)]
    async fn repeat_without_calls_ends_at_once() {
        let tx = watch::Sender::new(Stops::default());
        let step =
            async |call: Call| -> Result<(), CallError> { panic!("no call to run: {call:?}") };
        let start = Instant::now();
        let end = exec_run(Vec::new(), REPEAT, tx.subscribe(), None, step).await;
        assert!(matches!(end, Ok(true)), "{end:?}");
        assert_eq!(Duration::ZERO, start.elapsed());
    }

    /// A stop ends a repeat, in a pause or in a step, and no step runs after it.
    #[tokio::test(start_paused = true)]
    async fn stop_ends_a_repeat() {
        let pause = Duration::from_millis(300);
        let tx = watch::Sender::new(Stops::default());
        let steps = std::cell::Cell::new(0u32);
        let step = async || {
            steps.set(steps.get() + 1);
            Ok::<(), ()>(())
        };
        let mut run = std::pin::pin!(until_stopped(
            repeat_until_error(step, pause),
            tx.subscribe(),
            Some(StopAt::wait(0))
        ));
        // Own limit: the time of two steps, in which the repeat must not end. The third pause
        // runs at its end.
        let early = tokio::time::timeout(Duration::from_millis(700), &mut run);
        assert!(early.await.is_err(), "the repeat goes on");
        assert_eq!(2, steps.get());
        tx.send_modify(|s| s.all += 1);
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
            Some(StopAt::wait(1))
        ));
        // Own limit: the first pause and half of the first step, in which the repeat must not
        // end.
        let early = tokio::time::timeout(Duration::from_millis(350), &mut run);
        assert!(early.await.is_err(), "the step runs");
        assert_eq!((1, 0), (started.get(), ended.get()));
        tx.send_modify(|s| s.all += 1);
        assert_eq!(None, run.await, "stopped in the step");
        // Time for the end of the step or a new step that must not come.
        tokio::time::sleep(pause * 3).await;
        assert_eq!((1, 0), (started.get(), ended.get()));
    }

    /// Three presses of a long run, as a `send_cmd_sequence` plans them.
    fn presses() -> Vec<Call> {
        vec![
            Call::Press(Key::Up),
            Call::Press(Key::Down),
            Call::Press(Key::Left),
        ]
    }

    /// A long run that sends when a standby end comes ends before its next call, as not done:
    /// the actor logs `<command> stopped` for it.
    #[tokio::test(start_paused = true)]
    async fn standby_end_ends_a_long_run_that_sends() {
        let tx = watch::Sender::new(Stops::default());
        let calls = Calls::default();
        let step = async |call| {
            // Fake delay: the time of one call.
            tokio::time::sleep(Duration::from_millis(100)).await;
            calls.borrow_mut().push(call);
            Ok(())
        };
        let standby_end = async {
            // Only orders the steps: the standby end comes while the second call runs.
            tokio::time::sleep(Duration::from_millis(150)).await;
            tx.send_modify(|s| s.sends += 1);
        };
        let run = exec_run(presses(), None, tx.subscribe(), STOPS_AT_0, step);
        let (end, ()) = tokio::join!(run, standby_end);
        assert!(matches!(end, Ok(false)), "{end:?}");
        assert_eq!(vec![Call::Press(Key::Up)], *calls.borrow());
    }

    /// A long run or a repeat hold that started after a standby end has the new count of
    /// [`Stops::sends`]. A new command still ends it, in its calls and in its repeat.
    #[tokio::test(start_paused = true)]
    async fn a_new_command_still_ends_a_run_kept_at_a_standby_end() {
        // The standby end came before the run started.
        let after_standby_end = Stops { all: 0, sends: 1 };
        let tx = watch::Sender::new(after_standby_end);
        let calls = Calls::default();
        let step = async |call| {
            // Fake delay: the time of one call.
            tokio::time::sleep(Duration::from_millis(100)).await;
            calls.borrow_mut().push(call);
            Ok(())
        };
        let new_command = async {
            // Only orders the steps: the new command comes while the second call runs.
            tokio::time::sleep(Duration::from_millis(150)).await;
            tx.send_modify(|s| s.all += 1);
        };
        let run = exec_run(
            presses(),
            None,
            tx.subscribe(),
            Some(StopAt::send(0, 1)),
            step,
        );
        let (end, ()) = tokio::join!(run, new_command);
        assert!(matches!(end, Ok(false)), "calls: {end:?}");
        assert_eq!(vec![Call::Press(Key::Up)], *calls.borrow());

        tx.send_replace(after_standby_end);
        calls.borrow_mut().clear();
        let step = async |call| {
            // Fake delay: the time of one call.
            tokio::time::sleep(Duration::from_millis(100)).await;
            calls.borrow_mut().push(call);
            Ok(())
        };
        let new_command = async {
            // Only orders the steps: the new command comes in the repeat.
            tokio::time::sleep(Duration::from_millis(1000)).await;
            tx.send_modify(|s| s.all += 1);
        };
        let repeat = REPEAT.map(|p| RunPhase {
            at: StopAt::send(0, 1),
            ..p
        });
        let run = exec_run(on_and_press(), repeat, tx.subscribe(), None, step);
        // Own limit: the new command ends the repeat long before this time.
        let run = tokio::time::timeout(Duration::from_secs(60), run);
        let (end, ()) = tokio::join!(run, new_command);
        assert!(matches!(end, Ok(Ok(true))), "repeat: {end:?}");
        let sent = calls.borrow().len();
        assert!((3..6).contains(&sent), "{sent} calls");
    }

    /// A long run and the repeat of a hold that start with the count of a standby end that came
    /// before them are sent in full: the stops that they watch are the counts at their start. The
    /// command handler sends `StandbyEnded` before the press that woke the Remote, so its run
    /// starts with that count. This checks only the counts, not the messages of the actor.
    #[tokio::test(start_paused = true)]
    async fn standby_end_then_long_runs_are_sent_in_full() {
        // The standby end came before the run started.
        let after_standby_end = Stops { all: 0, sends: 1 };
        let tx = watch::Sender::new(after_standby_end);
        let calls = Calls::default();
        let step = async |call| {
            // Fake delay: the time of one call.
            tokio::time::sleep(Duration::from_millis(100)).await;
            calls.borrow_mut().push(call);
            Ok(())
        };
        let run = exec_run(
            presses(),
            None,
            tx.subscribe(),
            Some(StopAt::send(0, 1)),
            step,
        );
        assert!(matches!(run.await, Ok(true)), "the run is done");
        assert_eq!(presses(), *calls.borrow());

        calls.borrow_mut().clear();
        let step = async |call| {
            // Fake delay: the time of one call.
            tokio::time::sleep(Duration::from_millis(100)).await;
            calls.borrow_mut().push(call);
            Ok(())
        };
        let release = async {
            // Only orders the steps: the release comes after many repeats.
            tokio::time::sleep(Duration::from_secs(5)).await;
            tx.send_modify(|s| s.all += 1);
        };
        let repeat = REPEAT.map(|p| RunPhase {
            at: StopAt::send(0, 1),
            ..p
        });
        let run = exec_run(on_and_press(), repeat, tx.subscribe(), None, step);
        // Own limit: the release ends the repeat long before this time.
        let run = tokio::time::timeout(Duration::from_secs(60), run);
        let (end, ()) = tokio::join!(run, release);
        assert!(matches!(end, Ok(Ok(true))), "repeat: {end:?}");
        let sent = calls.borrow().len();
        assert!(sent > 10, "{sent} calls: the repeat ran until the release");
    }

    /// A single command that sends when a standby end comes is sent in full: only a long run
    /// watches the stops in its calls.
    #[tokio::test(start_paused = true)]
    async fn standby_end_keeps_a_running_single_command() {
        let tx = watch::Sender::new(Stops::default());
        let calls = Calls::default();
        let step = async |call| {
            // Fake delay: the time of one call.
            tokio::time::sleep(Duration::from_millis(100)).await;
            calls.borrow_mut().push(call);
            Ok(())
        };
        let standby_end = async {
            // Only orders the steps: the standby end comes while the first call runs.
            tokio::time::sleep(Duration::from_millis(50)).await;
            tx.send_modify(|s| s.sends += 1);
        };
        let run = exec_run(on_and_press(), None, tx.subscribe(), None, step);
        let (end, ()) = tokio::join!(run, standby_end);
        assert!(matches!(end, Ok(true)), "{end:?}");
        assert_eq!(on_and_press(), *calls.borrow());
    }

    /// A held key whose run started before a standby end goes up at the standby end. The actor
    /// side, where the hold ends, is `standby_end_ends_a_started_key_hold`.
    #[tokio::test(start_paused = true)]
    async fn standby_end_releases_a_held_key_that_sends() {
        let tx = watch::Sender::new(Stops::default());
        let calls = Calls::default();
        let step = async |call| {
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
        tx.send_modify(|s| s.sends += 1);
        // Own limit: the key up comes at once.
        let end = tokio::time::timeout(Duration::from_secs(60), run).await;
        assert!(matches!(end, Ok(Ok(true))), "the end of a key hold is ok");
        assert_eq!(on_key_down_and_up(), *calls.borrow());
    }

    /// A press of the Home key counts as a screen change. A hold of a set length, other keys
    /// and other calls do not.
    #[test]
    fn home_key_counts_as_a_screen_change() {
        let hold = Duration::from_millis(500);
        for call in [Call::Press(Key::Home), Call::KeyDown(Key::Home)] {
            let calls = [Call::TurnOn, call];
            assert!(Expect::from_calls(&calls).home, "{calls:?}");
        }
        for call in [
            Call::Press(Key::Menu),
            Call::Hold(Key::Home, hold),
            Call::Hold(Key::Select, hold),
            Call::KeyDown(Key::Up),
            Call::KeyUp,
            Call::AppSwitcher,
            Call::ControlCenter,
        ] {
            assert!(
                !Expect::from_calls(std::slice::from_ref(&call)).home,
                "{call:?}"
            );
        }
    }

    /// The plan of a command counts its channel keys in the snapshot, also the ones of a
    /// repeat. A run that sent nothing takes them out of the count, so a second try of the run
    /// counts them once.
    #[tokio::test]
    async fn plan_counts_the_channel_keys() {
        local(async {
            let actor = idle_actor("plan-channel");
            let plan = |sequence: &'static [&'static str], repeat: u32, unsent: bool| {
                let params = serde_json::json!({ "sequence": sequence, "repeat": repeat });
                let run = command(EntityKind::Remote, "send_cmd_sequence", params).run;
                actor.send(Run(move |act: &mut AppleTvActor| {
                    act.s.power = Power::On;
                    (act.s.channel_keys, act.s.channel_key_at) = (0, None);
                    let calls = act.plan(&run).expect("plan");
                    let keys = Expect::from_calls(&calls).channel_keys;
                    act.channel_keys_after_run(keys, unsent);
                    if unsent {
                        assert_eq!(0, act.s.channel_keys, "nothing was sent");
                        act.plan(&run).expect("second plan");
                    }
                    (keys, act.s.channel_keys, act.s.channel_key_at.is_some())
                }))
            };
            let up: &[&str] = &["CHANNEL_UP"];
            let keys: &[&str] = &["CHANNEL_DOWN", "CURSOR_UP", "CHANNEL_UP"];
            for unsent in [false, true] {
                let plan = |sequence, repeat| plan(sequence, repeat, unsent);
                assert_eq!((0, 0, false), plan(&["CURSOR_UP"], 1).await.expect("send"));
                assert_eq!((1, 1, true), plan(up, 1).await.expect("send"));
                assert_eq!((4, 4, true), plan(keys, 2).await.expect("send"));
            }
        })
        .await;
    }

    /// A plan that fails for an app that is not in the app list sets the mark for a new read of
    /// the list. Another plan error and a plan that works do not.
    #[tokio::test]
    async fn plan_marks_an_app_that_is_not_in_the_list() {
        local(async {
            let actor = idle_actor("plan-app-missing");
            let plan = |media_id: &'static str| {
                let params = serde_json::json!({ "media_id": media_id, "media_type": "app" });
                let run = command(EntityKind::MediaPlayer, "play_media", params).run;
                actor.send(Run(move |act: &mut AppleTvActor| {
                    act.s.power = Power::On;
                    act.s.set_apps(vec![crate::device::state::AppInfo {
                        bundle_id: "com.example.app".into(),
                        name: "App".into(),
                    }]);
                    let planned = act.plan(&run).is_ok();
                    (planned, std::mem::take(&mut act.app_missing))
                }))
            };
            assert_eq!((true, false), plan("com.example.app").await.expect("send"));
            assert_eq!((false, true), plan("com.example.new").await.expect("send"));
            assert_eq!((false, false), plan("queue:7").await.expect("send"));
        })
        .await;
    }

    /// A press or hold of a channel key counts as a channel key. Other keys and calls do not.
    #[test]
    fn channel_keys_are_found() {
        let hold = Duration::from_millis(500);
        for key in [Key::PageUp, Key::PageDown] {
            for call in [Call::Press(key), Call::KeyDown(key), Call::Hold(key, hold)] {
                assert!(is_channel_key(&call), "{call:?}");
            }
        }
        for call in [Call::Press(Key::Up), Call::KeyDown(Key::Down), Call::KeyUp] {
            assert!(!is_channel_key(&call), "{call:?}");
        }
    }
}
