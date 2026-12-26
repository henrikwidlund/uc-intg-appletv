// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! The bookkeeping of the holds of the remote entity and the media player: the kept hold, the hold
//! whose run started, the hold ids, the ends that a hold can leave on the device, and the count of
//! the commands that wait. It has no IO, no clock and no timers: the actor gives the inputs and
//! runs what it gets back, see [`AppleTvActor::end_hold`](super::AppleTvActor::end_hold).

use super::MAX_WAITING_CMDS;
use crate::device::commands::Seek;
use crate::device::state::Power;
use crate::errors::ServiceError;
use ratv::Key;

/// The id of a hold, see [`HoldBook::new_hold`]. A later hold has a higher id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct HoldId(u64);

/// What the actor runs at the end of a kept hold, see [`HoldBook::end`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[must_use]
pub(super) struct HoldEnd {
    /// Stop the repeat or the held key of the run of the hold: it is a repeat hold or a key
    /// hold, and the stop count is still the one at its start. A run that has not sent its
    /// calls once yet still sends them: it then does not repeat, or it sends the key up at once
    /// after the key down. After a later stop the run has left this phase, and another long run
    /// can run: it is not stopped. Always `false` at [`HoldExit::StandbyEnded`]: the actor stops
    /// the runs that send before it.
    pub(super) stop_run: bool,
    /// The end of the seek of the hold with this id waits behind the begin, see
    /// [`AppleTvActor::queue_seek_end`](super::AppleTvActor::queue_seek_end). It counts as a
    /// waiting command until [`HoldBook::seek_end_waited`].
    pub(super) seek_end: Option<(HoldId, Seek)>,
    /// Send these ends once at the stop of the actor, on the handle.
    pub(super) send_at_stop: Option<LostEnds>,
}

/// The state of the holds of one Apple TV. Each change goes through a method here; the actor
/// runs the effects that the methods give back.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct HoldBook {
    /// What the hold of a button of the remote entity or the media player runs. Each exit of the
    /// hold ends it, see [`Self::end`].
    held: Option<Held>,
    /// The id given to the last hold that started a run (a seek, a repeat or a key hold), see
    /// [`Self::new_hold`]. A hold whose run fails to start because there is no connection also
    /// uses one. A hold that is refused for a full queue uses none. Its run carries the id, see
    /// `run::Start::hold`. The first id is 1.
    last_hold: u64,
    /// The id of the last hold whose run has started, see [`Self::run_started`]. `None` before
    /// the first such run, and while that run waits to be sent once more. The kept hold ends at
    /// [`HoldExit::StandbyEnded`] and [`HoldExit::ConnectRetry`] only when this is its id.
    started: Option<HoldId>,
    /// The value of [`Self::last_hold`] at the last close of the connection that dropped the
    /// holds. A close at [`HoldExit::ConnectRetry`] does not change it while the run of the kept
    /// hold has not started. The begin of a hold with an id up to this one is not sent.
    dropped_holds: u64,
    /// Keys that can still be down and seeks that can still run on the device: the run of a key
    /// hold failed after it may have sent the key down, a seek hold was released, a lost end
    /// failed, or the connection closed while a key hold or seek hold was kept (not at a
    /// [`HoldExit::ConnectRetry`] while the run of the kept hold has not started). The device
    /// keeps such a key down also after a reconnect, until this pairing sends its key up. The next
    /// command, or the connect when no command comes, sends each key up or seek end once, see
    /// [`AppleTvActor::release_lost_ends`](super::AppleTvActor::release_lost_ends). An end that
    /// may not have reached the Apple TV stays in the set, see `run::may_go_on`. Ends are added
    /// through [`AppleTvActor::keep_lost_ends`](super::AppleTvActor::keep_lost_ends), except at a
    /// close, at a stop and for a released seek hold, see [`Self::end`] and
    /// [`Self::seek_end_waited`]. The end of a released seek hold first waits in [`Self::queued`].
    /// In standby, and while the power state is read, the key ups that can wake the Apple TV stay
    /// in the set, see [`WakeEnds`].
    lost: LostEnds,
    /// The ends of released seek holds that wait behind the begin of their hold, see
    /// [`AppleTvActor::queue_seek_end`](super::AppleTvActor::queue_seek_end). A close or a stop
    /// moves them into [`Self::lost`], but not a close at [`HoldExit::ConnectRetry`] while the run
    /// of the kept hold has not started.
    queued: QueuedEnds,
    /// The ends that the run or send with the command lock may be sending now: the lost ends
    /// that it took, and the key of a key hold. A stop drops that run, so the stop sends them
    /// once more, see [`Self::end`]. Each run or send with the lock sets it, and its end clears
    /// it, see [`Self::sent`].
    sending: LostEnds,
    /// Commands without the lock that wait for the connect or for the command lock, and the seek
    /// ends that wait behind their begin. A new command is refused at [`MAX_WAITING_CMDS`].
    waiting: usize,
}

impl HoldBook {
    /// Refuse a command when [`MAX_WAITING_CMDS`] commands wait. The commands that wait stay,
    /// and the refused one changes nothing: it stops no run and starts no connect. The caller logs
    /// the refusal as a warning, and the Remote gets the answer OK, see
    /// [`ServiceError::answers_ok`]. A command that would run at once is never refused: it runs at
    /// once only when no command waits. A refused hold still ends the kept hold first, as its
    /// release does, see `run::AppleTvActor::hold`.
    pub(super) const fn admit(&self) -> Result<(), ServiceError> {
        if self.waiting < MAX_WAITING_CMDS {
            Ok(())
        } else {
            Err(ServiceError::TooManyWaiting)
        }
    }

    /// The number of commands and seek ends that wait.
    pub(super) const fn waiting(&self) -> usize {
        self.waiting
    }

    /// A command starts to wait for the connect or for the command lock.
    pub(super) const fn wait_started(&mut self) {
        self.waiting += 1;
    }

    /// A command that waited has the command lock, or its wait was stopped.
    pub(super) fn wait_ended(&mut self) {
        debug_assert!(self.waiting > 0, "a wait ended that did not start");
        self.waiting = self.waiting.saturating_sub(1);
    }

    /// The id for the run of a new hold. Call it after the start of a connect for the command,
    /// which can close an old connection first: the close drops the ids up to then.
    pub(super) const fn new_hold(&mut self) -> HoldId {
        self.last_hold += 1;
        HoldId(self.last_hold)
    }

    /// Whether a close that drops the holds came after the hold `id` started, so its begin is not
    /// sent.
    pub(super) const fn is_dropped(&self, id: HoldId) -> bool {
        id.0 <= self.dropped_holds
    }

    /// The run of the hold `id` starts: it can send now, see `run::AppleTvActor::run_command`.
    pub(super) const fn run_started(&mut self, id: HoldId) {
        self.started = Some(id);
    }

    /// The run of the hold `id` sent nothing and waits to be sent once more: it does not count
    /// as started until its next try starts.
    pub(super) const fn run_waits_again(&mut self, id: HoldId) {
        if matches!(self.started, Some(started) if started.0 == id.0) {
            self.started = None;
        }
    }

    /// Whether the hold `id` is the kept hold: no exit has ended it yet.
    pub(super) const fn is_kept(&self, id: HoldId) -> bool {
        self.held.is_some() && id.0 == self.last_hold
    }

    /// Whether the run of the kept hold has started. The kept hold is the last one: a new hold
    /// ends the kept one first.
    const fn kept_run_started(&self) -> bool {
        self.held.is_some() && matches!(self.started, Some(id) if id.0 == self.last_hold)
    }

    /// Keep `held` for the release of the hold that just started. The release before the hold
    /// has ended the hold before.
    pub(super) fn keep(&mut self, held: Held) {
        debug_assert!(self.held.is_none(), "the hold before is still kept");
        self.held = Some(held);
    }

    /// End the kept hold at `exit`, see
    /// [`AppleTvActor::end_hold`](super::AppleTvActor::end_hold). `stops` is the count of all
    /// stops now (`run::Stops::all`), `wake` the rule for the ends that can wake the Apple TV, and
    /// `handle` whether a handle exists. After this no hold is kept, except at
    /// [`HoldExit::StandbyEnded`] and [`HoldExit::ConnectRetry`] when the run of the kept hold has
    /// not started.
    ///
    /// - [`HoldExit::Release`], [`HoldExit::Disconnect`]: a repeat or key hold gets its stop, see
    ///   [`HoldEnd::stop_run`]. The end of a seek hold waits behind the begin, see
    ///   [`HoldEnd::seek_end`]. A `Disconnect` stops all long runs before this call, so the run of
    ///   the hold is stopped then, and [`HoldEnd::stop_run`] is `false`.
    /// - [`HoldExit::StandbyEnded`]: as [`HoldExit::Disconnect`] when the run of the kept hold has
    ///   started, see [`Self::run_started`], but [`HoldEnd::stop_run`] is always `false`. Otherwise
    ///   nothing changes: the hold stays kept.
    /// - [`HoldExit::Close`]: the ids of the holds up to now are dropped, the seek ends that wait
    ///   and the end of the kept key hold or seek hold go into the lost ends, and a repeat or key
    ///   hold gets its stop.
    /// - [`HoldExit::ConnectRetry`]: as [`HoldExit::Close`] when the run of the kept hold has
    ///   started. Otherwise nothing changes, also with no kept hold: no ids are dropped.
    /// - [`HoldExit::Stop`]: as a close, and the ends that the run with the lock may be sending go
    ///   into the lost ends too. With a handle, the lost ends that go out with `wake` are taken for
    ///   [`HoldEnd::send_at_stop`].
    pub(super) fn end(
        &mut self,
        exit: HoldExit,
        stops: u64,
        wake: WakeEnds,
        handle: bool,
    ) -> HoldEnd {
        let standby_ended = exit == HoldExit::StandbyEnded;
        if matches!(exit, HoldExit::StandbyEnded | HoldExit::ConnectRetry)
            && !self.kept_run_started()
        {
            return HoldEnd::default();
        }
        let held = self.held.take();
        let stop_run = !standby_ended
            && matches!(
                held,
                Some(Held::Repeat { epoch } | Held::Key { epoch, .. }) if epoch == stops
            );
        let mut end = HoldEnd {
            stop_run,
            ..HoldEnd::default()
        };
        match exit {
            HoldExit::Release | HoldExit::Disconnect | HoldExit::StandbyEnded => {
                if let Some(Held::Seek(seek)) = held {
                    // The kept hold is the last one: a new hold ends the kept one first.
                    self.queued.add(seek);
                    self.wait_started();
                    end.seek_end = Some((HoldId(self.last_hold), seek));
                }
            }
            HoldExit::Close | HoldExit::ConnectRetry | HoldExit::Stop => {
                self.dropped_holds = self.last_hold;
                // Not through `keep_lost_ends`: the handle is dropped right after, so the next
                // connect sends the ends. The ends that wait behind their begin are moved into
                // the lost ends too: the begin is not sent after this.
                self.lost.add_all(self.queued.take());
                if let Some(lost) = held.and_then(Held::lost_end) {
                    self.lost.add(lost);
                }
                if exit == HoldExit::Stop {
                    self.lost.add_all(self.sending.take());
                    end.send_at_stop = self.take(wake, handle);
                }
            }
        }
        end
    }

    /// The end of `seek` of the hold `hold` has waited behind its begin: it waits no more, and it
    /// moves from [`Self::queued`] into [`Self::lost`]. After a close that dropped the hold, the
    /// close has moved it already, and an end that waits is of a later hold: then nothing moves.
    /// Gives whether it moved.
    #[must_use]
    pub(super) fn seek_end_waited(&mut self, hold: HoldId, seek: Seek) -> bool {
        self.wait_ended();
        if !self.is_dropped(hold) && self.queued.remove(seek) {
            self.lost.add(LostEnd::of_seek(seek));
            true
        } else {
            false
        }
    }

    /// Whether lost ends go out with `wake`.
    pub(super) const fn has_to_send(&self, wake: WakeEnds) -> bool {
        !self.lost.to_send(wake).is_empty()
    }

    /// Take the lost ends that go out with `wake` for a send with the command lock. `None`
    /// without ends to send, or without a handle: the ends are then kept, and [`Self::sending`]
    /// does not change. Otherwise they are the ends that are being sent, see [`Self::sending`].
    #[must_use]
    pub(super) const fn take_for_send(&mut self, wake: WakeEnds, handle: bool) -> Option<LostEnds> {
        let lost = self.take(wake, handle);
        if let Some(ends) = lost {
            self.sending = ends;
        }
        lost
    }

    /// Take the lost ends that go out with `wake` for a run, as [`Self::take_for_send`] does. The
    /// ends that are being sent are these ends and the key that the run of a key hold keeps
    /// down (`run_end`).
    #[must_use]
    pub(super) const fn take_for_run(
        &mut self,
        wake: WakeEnds,
        handle: bool,
        run_end: Option<LostEnd>,
    ) -> Option<LostEnds> {
        let lost = self.take(wake, handle);
        self.sending = match lost {
            Some(ends) => ends,
            None => LostEnds::EMPTY,
        };
        if let Some(end) = run_end {
            self.sending.add(end);
        }
        lost
    }

    /// The run or send with the command lock has ended: nothing is being sent, and the ends that
    /// it kept (`kept`) go back into the lost ends. Gives whether to send them now: only when
    /// there are any and a newer handle exists (`newer_handle`), see
    /// [`releases_on_newer_handle`].
    #[must_use]
    pub(super) const fn sent(&mut self, kept: LostEnds, newer_handle: bool) -> bool {
        self.sending = LostEnds::EMPTY;
        if kept.is_empty() {
            return false;
        }
        self.lost.add_all(kept);
        newer_handle
    }

    /// Take the lost ends that go out with `wake`, if there are any and a handle exists.
    const fn take(&mut self, wake: WakeEnds, handle: bool) -> Option<LostEnds> {
        if handle && self.has_to_send(wake) {
            Some(self.lost.take_to_send(wake))
        } else {
            None
        }
    }
}

#[cfg(test)]
impl HoldBook {
    pub(super) const fn held(&self) -> Option<Held> {
        self.held
    }

    pub(super) const fn last_hold(&self) -> HoldId {
        HoldId(self.last_hold)
    }

    pub(super) const fn lost(&self) -> LostEnds {
        self.lost
    }

    pub(super) const fn sending(&self) -> LostEnds {
        self.sending
    }

    pub(super) const fn lost_mut(&mut self) -> &mut LostEnds {
        &mut self.lost
    }

    /// The seek ends that wait behind their begin, as a set.
    pub(super) fn queued_ends(&self) -> LostEnds {
        let mut queued = self.queued;
        queued.take()
    }
}

/// What the hold of a button of the remote entity or the media player runs, for its release.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Held {
    /// Fast forward or rewind.
    Seek(Seek),
    /// A run that sends its last call again and again, see
    /// [`RemoteRun::repeat_pause`](crate::entities::remote::RemoteRun::repeat_pause). `epoch` is
    /// the count of all stops (`run::Stops::all`) at its start: the next such stop ends its
    /// repeat.
    Repeat { epoch: u64 },
    /// A run that keeps `key` down, see `run::Phase::KeyDown`. `epoch` is the count of all stops
    /// (`run::Stops::all`) at its start: the next such stop lets the run send the key up.
    Key { epoch: u64, key: Key },
}

impl Held {
    /// What the hold leaves running on the device when its connection is gone: the key of a
    /// key hold, or the end of a seek. `None` for a repeat hold.
    const fn lost_end(self) -> Option<LostEnd> {
        match self {
            Self::Key { key, .. } => Some(LostEnd::Key(key)),
            Self::Seek(seek) => Some(LostEnd::of_seek(seek)),
            Self::Repeat { .. } => None,
        }
    }
}

/// Where a kept hold ends, see [`AppleTvActor::end_hold`](super::AppleTvActor::end_hold).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HoldExit {
    /// The release of the library, or a new hold.
    Release,
    /// A [`Disconnect`] while connected, before its wait for the command lock.
    ///
    /// [`Disconnect`]: crate::device::DeviceMsg::Disconnect
    Disconnect,
    /// A [`StandbyEnded`]: the Remote went to standby and left it before the link saw the
    /// standby. Ends the kept hold as [`Self::Disconnect`] does, but only when its run has
    /// started, see [`HoldBook::end`].
    ///
    /// [`StandbyEnded`]: crate::device::DeviceMsg::StandbyEnded
    StandbyEnded,
    /// The connection closes: it is lost, a connect fails, a [`Disconnect`] comes while a
    /// connect runs, or a new configuration needs a reconnect. A failed connect that the driver
    /// retries at once uses [`Self::ConnectRetry`].
    ///
    /// [`Disconnect`]: crate::device::DeviceMsg::Disconnect
    Close,
    /// The close at a failed connect that the driver retries at once, because a Remote asked
    /// for the device while it ran. Ends the kept hold as [`Self::Close`] does, but only when its
    /// run has started, see [`HoldBook::end`].
    ConnectRetry,
    /// The actor stops: the device is removed, the driver stops, or its link panicked. In each
    /// case the device manager sends [`Stop`].
    ///
    /// [`Stop`]: crate::device::DeviceMsg::Stop
    Stop,
}

/// What a hold can leave running on the device after its connection is gone: a key that is
/// down ([`HoldKind::Key`]), or a fast forward or rewind ([`HoldKind::Seek`]). See
/// [`HoldBook::lost`].
///
/// [`HoldKind::Key`]: crate::entities::remote::HoldKind::Key
/// [`HoldKind::Seek`]: crate::entities::remote::HoldKind::Seek
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LostEnd {
    /// The key up of the key.
    Key(Key),
    /// The end of a fast forward.
    FastForward,
    /// The end of a rewind.
    Rewind,
}

impl LostEnd {
    /// The end of `seek`.
    const fn of_seek(seek: Seek) -> Self {
        match seek {
            Seek::FastForward => Self::FastForward,
            Seek::Rewind => Self::Rewind,
        }
    }
}

impl std::fmt::Display for LostEnd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Key(key) => write!(f, "key up of {key:?}"),
            Self::FastForward => f.write_str("end of fast forward"),
            Self::Rewind => f.write_str("end of rewind"),
        }
    }
}

/// A set of [`LostEnd`], one bit each: the keys that a hold can keep down and the two seek
/// ends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct LostEnds(u16);

impl LostEnds {
    const EMPTY: Self = Self(0);

    /// The ends of the set, in the order in which they are sent. The index is the bit of the
    /// end.
    pub(super) const ALL: [LostEnd; 10] = [
        LostEnd::Key(Key::Up),
        LostEnd::Key(Key::Down),
        LostEnd::Key(Key::Left),
        LostEnd::Key(Key::Right),
        LostEnd::Key(Key::Select),
        LostEnd::Key(Key::Menu),
        LostEnd::Key(Key::Home),
        LostEnd::Key(Key::PlayPause),
        LostEnd::FastForward,
        LostEnd::Rewind,
    ];

    /// The bit of `end`, if the set can hold it.
    pub(super) const fn bit(end: LostEnd) -> Option<u16> {
        let index = match end {
            LostEnd::Key(Key::Up) => 0,
            LostEnd::Key(Key::Down) => 1,
            LostEnd::Key(Key::Left) => 2,
            LostEnd::Key(Key::Right) => 3,
            LostEnd::Key(Key::Select) => 4,
            LostEnd::Key(Key::Menu) => 5,
            LostEnd::Key(Key::Home) => 6,
            LostEnd::Key(Key::PlayPause) => 7,
            LostEnd::FastForward => 8,
            LostEnd::Rewind => 9,
            LostEnd::Key(_) => return None,
        };
        Some(1 << index)
    }

    /// Add `end`. A key that no hold keeps down is left out.
    pub(super) const fn add(&mut self, end: LostEnd) {
        debug_assert!(Self::bit(end).is_some(), "no hold keeps this key down");
        if let Some(bit) = Self::bit(end) {
            self.0 |= bit;
        }
    }

    /// Add all ends of `other`.
    pub(super) const fn add_all(&mut self, other: Self) {
        self.0 |= other.0;
    }

    pub(super) const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Take all ends, which leaves the set empty.
    pub(super) const fn take(&mut self) -> Self {
        let all = *self;
        self.0 = 0;
        all
    }

    /// The bits of the ends that can wake the Apple TV: the key ups of `Menu` and `Home`. In
    /// standby, the Apple TV wakes at a key up of one of these keys, also without its key down.
    /// The key ups of the other keys and the seek ends do not wake it.
    const WAKE: u16 = match (
        Self::bit(LostEnd::Key(Key::Menu)),
        Self::bit(LostEnd::Key(Key::Home)),
    ) {
        (Some(menu), Some(home)) => menu | home,
        _ => panic!("the set holds Menu and Home"),
    };

    /// The ends of the set that go out with `wake`: all ends, or all ends but the ones that can
    /// wake the Apple TV, see [`WakeEnds`].
    const fn to_send(self, wake: WakeEnds) -> Self {
        match wake {
            WakeEnds::Send => self,
            WakeEnds::Hold => Self(self.0 & !Self::WAKE),
        }
    }

    /// Take the ends that go out with `wake`, see [`Self::to_send`]. The others stay in the set.
    const fn take_to_send(&mut self, wake: WakeEnds) -> Self {
        let send = self.to_send(wake);
        self.0 &= !send.0;
        send
    }

    /// The ends of the set, in the order of [`Self::ALL`].
    pub(super) fn iter(self) -> impl Iterator<Item = LostEnd> {
        Self::ALL
            .into_iter()
            .enumerate()
            .filter(move |&(index, _)| (self.0 >> index) & 1 != 0)
            .map(|(_, end)| end)
    }
}

/// Whether the power state of the current Companion connection is still being read, see
/// [`AppleTvActor::power_pending`](super::AppleTvActor::power_pending).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PowerRead {
    /// The request has no answer yet.
    Pending,
    /// The state is known, the read failed, or no read runs, for example without Companion.
    Done,
}

/// Whether the lost ends that can wake the Apple TV go out, see [`LostEnds::to_send`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WakeEnds {
    /// Send them with the other ends.
    Send,
    /// Keep them in the set: the Apple TV is in standby, or its power state is still being
    /// read, and the key up could wake it. They go out when it wakes, when the read ends without
    /// standby, or when Companion is lost, see
    /// [`AppleTvActor::with_wake_rule`](super::AppleTvActor::with_wake_rule).
    Hold,
}

impl WakeEnds {
    /// The rule for the power state `power` and its `read`. Standby holds the ends, and so does
    /// an unknown state while it is read. An unknown state after the read sends them: the read
    /// failed, or there is no Companion, so the state can stay unknown. A key that stays down on
    /// an awake Apple TV is worse than a wake from standby.
    pub(super) const fn of(power: Power, read: PowerRead) -> Self {
        match (power, read) {
            (Power::Off, _) | (Power::Unknown, PowerRead::Pending) => Self::Hold,
            (Power::On, _) | (Power::Unknown, PowerRead::Done) => Self::Send,
        }
    }

    /// Whether a change from this rule to `after` ends the hold, so the held ends go out.
    pub(super) const fn ends_hold(self, after: Self) -> bool {
        matches!((self, after), (Self::Hold, Self::Send))
    }
}

/// Seek ends that wait behind the begin of their hold, see
/// [`AppleTvActor::queue_seek_end`](super::AppleTvActor::queue_seek_end). A count for each end:
/// the ends of two holds of the same seek can wait at the same time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct QueuedEnds {
    fast_forward: u16,
    rewind: u16,
}

impl QueuedEnds {
    /// The count of the end of `seek`.
    const fn count(&mut self, seek: Seek) -> &mut u16 {
        match seek {
            Seek::FastForward => &mut self.fast_forward,
            Seek::Rewind => &mut self.rewind,
        }
    }

    const fn add(&mut self, seek: Seek) {
        let count = self.count(seek);
        *count = count.saturating_add(1);
    }

    /// Remove one end of `seek`. `false` when none waits: a close took it.
    const fn remove(&mut self, seek: Seek) -> bool {
        let count = self.count(seek);
        if *count == 0 {
            return false;
        }
        *count -= 1;
        true
    }

    /// Take all ends, as a set, which leaves none waiting.
    const fn take(&mut self) -> LostEnds {
        let mut ends = LostEnds::EMPTY;
        if self.fast_forward > 0 {
            ends.add(LostEnd::FastForward);
        }
        if self.rewind > 0 {
            ends.add(LostEnd::Rewind);
        }
        *self = Self {
            fast_forward: 0,
            rewind: 0,
        };
        ends
    }
}

/// Lost ends that a run on the handle of `used` put back are sent at once only when a newer
/// handle exists (`generation` is newer and `handle`): its connect may have missed them. See
/// [`AppleTvActor::keep_lost_ends`].
///
/// [`AppleTvActor::keep_lost_ends`]: super::AppleTvActor::keep_lost_ends
pub(super) const fn releases_on_newer_handle(handle: bool, generation: u64, used: u64) -> bool {
    handle && generation != used
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::entities::media_player::Action;
    use crate::entities::remote::HoldKind;

    /// A set of `ends`.
    pub(in crate::device::actor) fn ends(ends: &[LostEnd]) -> LostEnds {
        let mut set = LostEnds::default();
        for &end in ends {
            set.add(end);
        }
        set
    }

    /// A set of the key ups of `keys`.
    pub(in crate::device::actor) fn lost(keys: &[Key]) -> LostEnds {
        let mut set = LostEnds::default();
        for &key in keys {
            set.add(LostEnd::Key(key));
        }
        set
    }

    /// A book with two hold ids given, the lost ends `before`, and `held` kept.
    fn book_with(before: LostEnds, held: Option<Held>) -> HoldBook {
        let mut book = HoldBook::default();
        book.new_hold();
        book.new_hold();
        book.lost = before;
        if let Some(held) = held {
            book.keep(held);
        }
        book
    }

    /// What [`HoldBook::end`] leaves: the kept hold, the stop of the run, the lost ends, the
    /// seek ends that wait behind their begin, the waiting commands, whether the id 2 is dropped,
    /// and the seek end to wait for.
    type HoldEnded = (
        Option<Held>,
        bool,
        LostEnds,
        LostEnds,
        usize,
        bool,
        Option<(HoldId, Seek)>,
    );

    /// Each exit but `StandbyEnded` and `ConnectRetry` ends each kind of kept hold, see
    /// `standby_end_ends_only_a_hold_whose_run_started`,
    /// `connect_retry_keeps_a_hold_whose_run_has_not_started` and
    /// `connect_retry_ends_a_hold_whose_run_started` for those exits. With the connection open, a
    /// repeat or key hold gets its stop, and the end of a seek hold waits behind the begin. At a
    /// close or a stop, the hold is forgotten, and a key hold or seek hold keeps its end with the
    /// lost ends from before. Without a handle, the stop sends nothing, so the ends stay in the
    /// set: with a handle, this set is what the stop sends.
    #[test]
    fn end_hold_per_exit_and_kind() {
        let before = lost(&[Key::Left]);
        let none = LostEnds::default();
        let rewind = ends(&[LostEnd::Rewind]);
        let open = || (None, true, before, none, 0, false, None);
        let seek_end = Some((HoldId(2), Seek::Rewind));
        let seek_waits = || (None, false, before, rewind, 1, false, seek_end);
        let mut kept_up = before;
        kept_up.add(LostEnd::Key(Key::Up));
        let mut kept_rewind = before;
        kept_rewind.add(LostEnd::Rewind);
        let closed = |stop, lost| (None, stop, lost, none, 0, true, None);
        let cases: [(HoldExit, [HoldEnded; 3]); 4] = [
            (HoldExit::Release, [open(), open(), seek_waits()]),
            (HoldExit::Disconnect, [open(), open(), seek_waits()]),
            (
                HoldExit::Close,
                [
                    closed(true, kept_up),
                    closed(true, before),
                    closed(false, kept_rewind),
                ],
            ),
            (
                HoldExit::Stop,
                [
                    closed(true, kept_up),
                    closed(true, before),
                    closed(false, kept_rewind),
                ],
            ),
        ];
        let epoch = 5;
        for (exit, want) in cases {
            for (kind, want) in want.into_iter().enumerate() {
                let held = match kind {
                    0 => Held::Key {
                        epoch,
                        key: Key::Up,
                    },
                    1 => Held::Repeat { epoch },
                    _ => Held::Seek(Seek::Rewind),
                };
                let mut book = book_with(before, Some(held));
                let end = book.end(exit, epoch, WakeEnds::Send, false);
                assert_eq!(None, end.send_at_stop, "{exit:?}, kind {kind}: no handle");
                let ended = (
                    book.held,
                    end.stop_run,
                    book.lost,
                    book.queued_ends(),
                    book.waiting,
                    book.is_dropped(HoldId(2)),
                    end.seek_end,
                );
                assert_eq!(want, ended, "{exit:?}, kind {kind}");
                // A later stop: the run has left the phase of the hold.
                let mut book = book_with(before, Some(held));
                let end = book.end(exit, epoch + 1, WakeEnds::Send, false);
                assert!(!end.stop_run, "{exit:?}, kind {kind}: later stop");
            }
        }
    }

    /// Without a kept hold, each exit ends nothing. A close or a stop still drops the ids of
    /// the holds up to now.
    #[test]
    fn end_hold_without_a_hold_ends_nothing() {
        for exit in [
            HoldExit::Release,
            HoldExit::Disconnect,
            HoldExit::StandbyEnded,
            HoldExit::Close,
            HoldExit::ConnectRetry,
            HoldExit::Stop,
        ] {
            let mut book = book_with(LostEnds::default(), None);
            let end = book.end(exit, 0, WakeEnds::Send, true);
            assert_eq!(HoldEnd::default(), end, "{exit:?}");
            let dropped = matches!(exit, HoldExit::Close | HoldExit::Stop);
            assert_eq!(dropped, book.is_dropped(HoldId(2)), "{exit:?}");
            assert_eq!((LostEnds::default(), 0), (book.lost, book.waiting));
        }
    }

    /// At a standby found with its end, a kept hold whose begin waits is not ended: it stays
    /// kept for its release. A kept hold whose run started ends as at a `Disconnect`, but gets no
    /// stop: the actor stops the runs that send itself. A run that waits to be sent once more,
    /// and the run of an older hold, do not count as the start of the kept hold.
    #[test]
    fn standby_end_ends_only_a_hold_whose_run_started() {
        let none = LostEnds::default();
        let epoch = 5;
        let standby_end = |book: &mut HoldBook| {
            let before = book.clone();
            let end = book.end(HoldExit::StandbyEnded, epoch, WakeEnds::Send, true);
            (end, before)
        };
        for held in [
            Held::Key {
                epoch,
                key: Key::Up,
            },
            Held::Repeat { epoch },
            Held::Seek(Seek::Rewind),
        ] {
            let mut book = book_with(none, Some(held));
            let (end, before) = standby_end(&mut book);
            assert_eq!(HoldEnd::default(), end, "{held:?}: the begin waits");
            assert_eq!(before, book, "{held:?}: still kept");

            book.run_started(HoldId(1));
            let (end, before) = standby_end(&mut book);
            assert_eq!(HoldEnd::default(), end, "{held:?}: an older run");
            assert_eq!(before, book, "{held:?}: still kept after an older run");

            book.run_started(HoldId(2));
            book.run_waits_again(HoldId(1));
            book.run_waits_again(HoldId(2));
            let (end, before) = standby_end(&mut book);
            assert_eq!(HoldEnd::default(), end, "{held:?}: waits to be sent again");
            assert_eq!(before, book, "{held:?}: still kept while it waits again");

            book.run_started(HoldId(2));
            let (end, _) = standby_end(&mut book);
            let seek = matches!(held, Held::Seek(_));
            let seek_end = seek.then_some((HoldId(2), Seek::Rewind));
            let want = HoldEnd {
                seek_end,
                ..HoldEnd::default()
            };
            assert_eq!(want, end, "{held:?}: the run started");
            let queued = if seek { ends(&[LostEnd::Rewind]) } else { none };
            assert_eq!(
                (None, queued, usize::from(seek), false),
                (
                    book.held,
                    book.queued_ends(),
                    book.waiting,
                    book.is_dropped(HoldId(2))
                ),
                "{held:?}: ended as at a disconnect"
            );
        }
    }

    /// A book with `held` kept, a seek end that waits behind its begin, and a lost end from
    /// before.
    fn book_with_a_queued_end(held: Held) -> HoldBook {
        let mut book = book_with(lost(&[Key::Left]), Some(held));
        book.queued.add(Seek::FastForward);
        book.wait_started();
        book
    }

    /// The kept holds of each kind, with the stop count `epoch`.
    const fn held_of_each_kind(epoch: u64) -> [Held; 3] {
        [
            Held::Key {
                epoch,
                key: Key::Up,
            },
            Held::Repeat { epoch },
            Held::Seek(Seek::Rewind),
        ]
    }

    /// At the close for a failed connect that the driver retries at once, a kept hold whose run
    /// has not started is not ended: the hold, its id, the seek ends that wait and the lost ends
    /// stay, and no stop comes.
    #[test]
    fn connect_retry_keeps_a_hold_whose_run_has_not_started() {
        let epoch = 5;
        for held in held_of_each_kind(epoch) {
            let mut book = book_with_a_queued_end(held);
            let before = book.clone();
            let end = book.end(HoldExit::ConnectRetry, epoch, WakeEnds::Send, false);
            assert_eq!((HoldEnd::default(), &before), (end, &book), "{held:?}");
        }
    }

    /// When the run of the kept hold has started, the close for a failed connect that the driver
    /// retries at once ends it as a close does.
    #[test]
    fn connect_retry_ends_a_hold_whose_run_started() {
        let epoch = 5;
        for held in held_of_each_kind(epoch) {
            let mut book = book_with_a_queued_end(held);
            book.run_started(HoldId(2));
            let mut closed = book.clone();
            let close = closed.end(HoldExit::Close, epoch, WakeEnds::Send, false);
            let end = book.end(HoldExit::ConnectRetry, epoch, WakeEnds::Send, false);
            assert_eq!((close, &closed), (end, &book), "{held:?}");
        }
    }

    /// A seek end that waited behind its begin goes into the lost ends. After a close that dropped
    /// its hold, the close has moved it: an end of a later hold that waits is not taken. Each end
    /// that waited lowers the waiting count.
    #[test]
    fn seek_end_that_waited_goes_into_the_lost_ends() {
        let rewind = ends(&[LostEnd::Rewind]);
        let none = LostEnds::default();
        let mut book = HoldBook::default();
        let release = |book: &mut HoldBook| {
            book.keep(Held::Seek(Seek::Rewind));
            let end = book.end(HoldExit::Release, 0, WakeEnds::Send, true);
            end.seek_end.expect("a seek end")
        };
        let first = book.new_hold();
        assert_eq!((first, Seek::Rewind), release(&mut book));
        assert!(book.seek_end_waited(first, Seek::Rewind));
        assert_eq!(
            (none, rewind, 0),
            (book.queued_ends(), book.lost.take(), book.waiting)
        );

        release(&mut book);
        let _ = book.end(HoldExit::Close, 0, WakeEnds::Send, true);
        assert_eq!(
            (none, rewind, 1),
            (book.queued_ends(), book.lost.take(), book.waiting)
        );

        let later = book.new_hold();
        assert_eq!((later, Seek::Rewind), release(&mut book));
        assert!(!book.seek_end_waited(first, Seek::Rewind), "older hold");
        assert_eq!(
            (rewind, none, 1),
            (book.queued_ends(), book.lost, book.waiting)
        );
        assert!(book.seek_end_waited(later, Seek::Rewind), "later hold");
        assert_eq!(
            (none, rewind, 0),
            (book.queued_ends(), book.lost, book.waiting)
        );
    }

    /// Each hold counts its own seek end: two ends of the same seek wait, and each leaves once.
    /// A take gives the set and leaves none.
    #[test]
    fn queued_ends_count_each_hold() {
        let mut queued = QueuedEnds::default();
        queued.add(Seek::FastForward);
        queued.add(Seek::FastForward);
        assert!(queued.remove(Seek::FastForward));
        assert!(!queued.remove(Seek::Rewind), "none waits");
        assert_eq!(ends(&[LostEnd::FastForward]), queued.take());
        assert_eq!(QueuedEnds::default(), queued);
        assert!(!queued.remove(Seek::FastForward), "taken");
        queued.add(Seek::FastForward);
        queued.add(Seek::Rewind);
        assert_eq!(
            ends(&[LostEnd::FastForward, LostEnd::Rewind]),
            queued.take()
        );
    }

    /// Two lost keys are both kept: a close with a kept key hold, then a failed key hold of
    /// another key. Keys that a run did not send are put back.
    #[test]
    fn two_lost_ends_are_both_kept() {
        let mut book = HoldBook::default();
        book.new_hold();
        book.keep(Held::Key {
            epoch: 0,
            key: Key::Up,
        });
        let _ = book.end(HoldExit::Close, 0, WakeEnds::Send, false);
        let down = Some(LostEnd::Key(Key::Down));
        assert_eq!(None, book.take_for_run(WakeEnds::Send, false, down));
        assert!(!book.sent(lost(&[Key::Home, Key::Down]), false));
        assert_eq!(lost(&[Key::Up, Key::Down, Key::Home]), book.lost);
    }

    /// A stop sends the ends that the run with the command lock may be sending, as the stop
    /// drops that run. Without a handle they stay in the lost ends. A close leaves them with
    /// the run, which goes on. The end of a run or send clears them.
    #[test]
    fn stop_covers_the_ends_that_a_run_sends() {
        let sending = ends(&[LostEnd::Key(Key::Up), LostEnd::FastForward]);
        let none = LostEnds::default();
        let running = || {
            let mut book = HoldBook {
                lost: sending,
                ..HoldBook::default()
            };
            assert_eq!(Some(sending), book.take_for_run(WakeEnds::Send, true, None));
            book
        };
        for (exit, handle, want) in [
            (HoldExit::Close, true, (none, sending, None)),
            (HoldExit::Stop, false, (sending, none, None)),
            (HoldExit::Stop, true, (none, none, Some(sending))),
        ] {
            let mut book = running();
            let end = book.end(exit, 0, WakeEnds::Send, handle);
            let got = (book.lost, book.sending, end.send_at_stop);
            assert_eq!(want, got, "{exit:?}, handle {handle}");
        }
        let mut book = running();
        assert!(!book.sent(none, true));
        assert_eq!(none, book.sending);

        let key = LostEnd::Key(Key::Select);
        let mut book = HoldBook::default();
        assert_eq!(None, book.take_for_run(WakeEnds::Send, true, None));
        assert_eq!(none, book.sending);
        assert_eq!(None, book.take_for_run(WakeEnds::Send, true, Some(key)));
        assert_eq!(ends(&[key]), book.sending, "the held key");
    }

    /// A send takes the lost ends only with a handle and only when one goes out. Without them it
    /// leaves the ends that are being sent.
    #[test]
    fn take_for_send_needs_a_handle_and_an_end() {
        let up = lost(&[Key::Up]);
        let mut book = HoldBook {
            lost: up,
            sending: up,
            ..HoldBook::default()
        };
        let before = book.clone();
        assert_eq!(None, book.take_for_send(WakeEnds::Send, false), "no handle");
        assert_eq!(before, book);
        book.lost = lost(&[Key::Menu]);
        let before = book.clone();
        assert_eq!(None, book.take_for_send(WakeEnds::Hold, true), "held");
        assert_eq!(before, book);
        let menu = Some(lost(&[Key::Menu]));
        assert_eq!(menu, book.take_for_send(WakeEnds::Send, true));
        assert_eq!((LostEnds::default(), menu), (book.lost, Some(book.sending)));
    }

    /// A command is refused when the queue is full, and the refusal changes nothing. A seek end
    /// can wait beyond the limit.
    #[test]
    fn admit_refuses_at_the_limit_only() {
        let mut book = HoldBook::default();
        for _ in 0..MAX_WAITING_CMDS {
            assert!(book.admit().is_ok());
            book.wait_started();
        }
        let full = book.clone();
        assert_eq!(Err(ServiceError::TooManyWaiting), book.admit());
        assert_eq!(full, book);
        book.new_hold();
        book.keep(Held::Seek(Seek::FastForward));
        let _ = book.end(HoldExit::Release, 0, WakeEnds::Send, true);
        assert_eq!(MAX_WAITING_CMDS + 1, book.waiting());
        book.wait_ended();
        book.wait_ended();
        assert!(book.admit().is_ok());
    }

    /// Standby holds the ends that can wake the Apple TV, and so does an unknown power state
    /// while it is read. Awake, or unknown after the read, sends them.
    #[test]
    fn wake_ends_held_in_standby_and_while_the_power_is_read() {
        use PowerRead::{Done, Pending};
        for (power, read, want) in [
            (Power::Off, Done, WakeEnds::Hold),
            (Power::Off, Pending, WakeEnds::Hold),
            (Power::Unknown, Pending, WakeEnds::Hold),
            (Power::Unknown, Done, WakeEnds::Send),
            (Power::On, Done, WakeEnds::Send),
            (Power::On, Pending, WakeEnds::Send),
        ] {
            assert_eq!(want, WakeEnds::of(power, read), "{power:?} {read:?}");
        }
    }

    /// In standby, the key ups of Menu and Home stay in the set, and each other end is taken.
    /// Awake, all ends are taken.
    #[test]
    fn standby_holds_only_the_key_ups_that_wake() {
        let wake = lost(&[Key::Menu, Key::Home]);
        let all = ends(&LostEnds::ALL);
        let others = LostEnds(all.0 & !wake.0);
        assert_eq!(8, others.iter().count());

        assert_eq!(others, all.to_send(WakeEnds::Hold));
        assert_eq!(all, all.to_send(WakeEnds::Send));

        let mut set = all;
        assert_eq!(others, set.take_to_send(WakeEnds::Hold));
        assert_eq!(wake, set, "held");
        assert_eq!(LostEnds::default(), set.take_to_send(WakeEnds::Hold));
        assert_eq!(wake, set, "still held");
        assert_eq!(wake, set.take_to_send(WakeEnds::Send));
        assert!(set.is_empty());

        // Only wake keys: nothing goes out in standby.
        assert!(wake.to_send(WakeEnds::Hold).is_empty());
    }

    /// Only a change from Hold to Send ends the hold: a change between Send states, or into
    /// Hold, sends nothing.
    #[test]
    fn only_a_change_from_hold_to_send_ends_the_hold() {
        let (hold, send) = (WakeEnds::Hold, WakeEnds::Send);
        for (before, after, ends) in [
            (hold, send, true),
            (hold, hold, false),
            (send, send, false),
            (send, hold, false),
        ] {
            assert_eq!(ends, before.ends_hold(after), "{before:?} -> {after:?}");
        }
    }

    /// Ends that a run on an older handle puts back are sent at once on the newer handle: its
    /// connect may have found the set without them. Ends put back on the same handle wait for
    /// the next command or connect, so an end that fails does not repeat without end. Without
    /// a handle, the next connect sends them.
    #[test]
    fn put_back_keys_are_sent_at_once_only_on_a_newer_handle() {
        assert!(
            releases_on_newer_handle(true, 3, 2),
            "reconnect during the run"
        );
        assert!(
            !releases_on_newer_handle(true, 2, 2),
            "same handle: no loop"
        );
        assert!(!releases_on_newer_handle(false, 3, 2), "no handle");
        let mut book = HoldBook::default();
        assert!(!book.sent(LostEnds::default(), true), "nothing kept");
        assert!(!book.sent(lost(&[Key::Up]), false), "same handle");
        assert!(book.sent(lost(&[Key::Down]), true), "newer handle");
        assert_eq!(lost(&[Key::Up, Key::Down]), book.lost);
    }

    /// Each end has its own bit: each key that a hold keeps down, and the end of each seek hold.
    /// The set gives its ends in a fixed order and is empty after a take.
    #[test]
    fn lost_ends_set() {
        for (index, end) in LostEnds::ALL.into_iter().enumerate() {
            assert_eq!(Some(1 << index), LostEnds::bit(end), "{end:?}");
            match end {
                LostEnd::Key(key) => {
                    let action = if key == Key::PlayPause {
                        Action::PlayPauseKey
                    } else {
                        Action::Press(key)
                    };
                    assert_eq!(HoldKind::Key(key), HoldKind::of(&action), "{key:?}");
                }
                LostEnd::FastForward | LostEnd::Rewind => {
                    let begin = if end == LostEnd::FastForward {
                        Action::FastForwardBegin
                    } else {
                        Action::RewindBegin
                    };
                    let HoldKind::Seek(seek) = HoldKind::of(&begin) else {
                        panic!("{begin:?} is no seek hold");
                    };
                    assert_eq!(end, LostEnd::of_seek(seek), "{end:?}");
                }
            }
        }
        let mut set = ends(&[
            LostEnd::Rewind,
            LostEnd::Key(Key::PlayPause),
            LostEnd::Key(Key::Up),
            LostEnd::Key(Key::Up),
        ]);
        assert!(!set.is_empty());
        let taken = set.take();
        assert!(set.is_empty());
        assert_eq!(
            vec![
                LostEnd::Key(Key::Up),
                LostEnd::Key(Key::PlayPause),
                LostEnd::Rewind
            ],
            taken.iter().collect::<Vec<_>>()
        );
        assert_eq!(None, LostEnds::bit(LostEnd::Key(Key::VolumeUp)));
    }

    // The `#[proptest]` macro writes full paths that the lint finds not needed.
    #[allow(unused_qualifications)]
    mod props {
        use super::super::*;
        use proptest::prelude::*;
        use proptest::sample::Index;
        use test_strategy::proptest;

        /// The bits of the seek ends in a set.
        const SEEK_BITS: u16 = (1 << 8) | (1 << 9);

        /// What the hold of a button keeps.
        #[derive(Clone, Copy, Debug)]
        enum Kind {
            Once,
            Seek(Seek),
            Repeat,
            Key(Key),
        }

        /// A step of the actor that changes the book.
        #[derive(Clone, Debug)]
        enum Op {
            /// A command comes. It waits for the lock (`waits`) or runs at once.
            Command { waits: bool },
            /// A hold comes: the release of the hold before, the checks, a close by the connect
            /// for the command (`close`), the hold id, and the start of the run (`started`: a
            /// connection or a connect exists).
            Hold {
                kind: Kind,
                waits: bool,
                close: bool,
                started: bool,
            },
            /// The wait of a command ends.
            WaitEnds,
            /// A seek end has waited behind its begin.
            SeekWaited(Index),
            /// The kept hold ends at an exit other than the stop of the actor.
            End(HoldExit),
            /// The run of a hold that was given an id and not dropped starts (`again: false`), or
            /// it sent nothing and waits to be sent once more (`again: true`).
            Run { hold: Index, again: bool },
            /// A new command or a Remote `Stop` adds a stop.
            StopRuns,
            /// A send with the command lock takes the lost ends.
            TakeForSend { hold: bool, handle: bool },
            /// A run takes the lost ends, with the key of a key hold.
            TakeForRun {
                hold: bool,
                handle: bool,
                key: Option<Key>,
            },
            /// The run or send with the lock ends: it kept the ends of `kept` that it was sending.
            Sent { kept: u16, newer: bool },
        }

        impl Kind {
            /// What the book keeps for a hold of this kind whose run started at the stop count
            /// `epoch`. `None` for a hold that runs once.
            const fn held(self, epoch: u64) -> Option<Held> {
                match self {
                    Self::Once => None,
                    Self::Seek(seek) => Some(Held::Seek(seek)),
                    Self::Repeat => Some(Held::Repeat { epoch }),
                    Self::Key(key) => Some(Held::Key { epoch, key }),
                }
            }
        }

        fn key() -> impl Strategy<Value = Key> {
            prop::sample::select(
                LostEnds::ALL
                    .iter()
                    .filter_map(|end| match end {
                        LostEnd::Key(key) => Some(*key),
                        _ => None,
                    })
                    .collect::<Vec<_>>(),
            )
        }

        fn seek() -> impl Strategy<Value = Seek> {
            prop_oneof![Just(Seek::FastForward), Just(Seek::Rewind)]
        }

        fn kind() -> impl Strategy<Value = Kind> {
            prop_oneof![
                Just(Kind::Once),
                seek().prop_map(Kind::Seek),
                Just(Kind::Repeat),
                key().prop_map(Kind::Key),
            ]
        }

        fn op() -> impl Strategy<Value = Op> {
            prop_oneof![
                3 => any::<bool>().prop_map(|waits| Op::Command { waits }),
                4 => (kind(), any::<bool>(), prop::bool::weighted(0.1), prop::bool::weighted(0.9))
                    .prop_map(|(kind, waits, close, started)| Op::Hold {
                        kind,
                        waits,
                        close,
                        started,
                    }),
                3 => Just(Op::WaitEnds),
                3 => any::<Index>().prop_map(Op::SeekWaited),
                3 => prop_oneof![
                    Just(HoldExit::Release),
                    Just(HoldExit::Disconnect),
                    Just(HoldExit::Close),
                    Just(HoldExit::ConnectRetry),
                    Just(HoldExit::StandbyEnded),
                ]
                .prop_map(Op::End),
                3 => (any::<Index>(), prop::bool::weighted(0.2))
                    .prop_map(|(hold, again)| Op::Run { hold, again }),
                1 => Just(Op::StopRuns),
                2 => (any::<bool>(), any::<bool>())
                    .prop_map(|(hold, handle)| Op::TakeForSend { hold, handle }),
                2 => (any::<bool>(), any::<bool>(), proptest::option::of(key()))
                    .prop_map(|(hold, handle, key)| Op::TakeForRun { hold, handle, key }),
                2 => (any::<u16>(), any::<bool>())
                    .prop_map(|(kept, newer)| Op::Sent { kept, newer }),
            ]
        }

        const fn wake(hold: bool) -> WakeEnds {
            if hold { WakeEnds::Hold } else { WakeEnds::Send }
        }

        /// Whether `set` has each end of `sub`.
        const fn covers(set: LostEnds, sub: LostEnds) -> bool {
            sub.0 & !set.0 == 0
        }

        /// The book and what the actor around it has: the stop count, the command waits, the
        /// seek ends that wait for their callback, and the ends that are owed.
        #[derive(Default)]
        struct Model {
            book: HoldBook,
            stops: u64,
            /// Commands that wait for the lock.
            waits: usize,
            /// Seek ends whose callback has not run yet.
            seeks: Vec<(HoldId, Seek)>,
            /// Ends that went into the lost ends and were not handed out yet by a take: they
            /// must be in the lost ends or in the ends that are being sent.
            owed: LostEnds,
            /// A run or send with the command lock took the lost ends and has not ended.
            in_flight: bool,
            /// The id of the hold that the book keeps.
            kept: Option<HoldId>,
            /// The id of the last hold whose run started and does not wait to be sent again.
            started: Option<HoldId>,
        }

        impl Model {
            /// The checks that hold after each step.
            fn check(&self) -> Result<(), TestCaseError> {
                let book = &self.book;
                prop_assert_eq!(book.waiting, self.waits + self.seeks.len());
                for seek in [Seek::FastForward, Seek::Rewind] {
                    let pending = self
                        .seeks
                        .iter()
                        .filter(|&&(id, s)| s == seek && !book.is_dropped(id))
                        .count();
                    let mut queued = book.queued;
                    prop_assert_eq!(usize::from(*queued.count(seek)), pending, "{:?}", seek);
                }
                let mut present = book.lost;
                present.add_all(book.sending);
                prop_assert!(covers(present, self.owed), "an owed end vanished");
                prop_assert!(self.in_flight || book.sending.is_empty());
                prop_assert_eq!(book.started, self.started);
                Ok(())
            }

            /// End the kept hold at `exit` and check what it gives.
            fn end(
                &mut self,
                exit: HoldExit,
                wake: WakeEnds,
                handle: bool,
            ) -> Result<(), TestCaseError> {
                let before = self.book.clone();
                let held = before.held;
                let end = self.book.end(exit, self.stops, wake, handle);
                let standby_ended = exit == HoldExit::StandbyEnded;
                let run_started = self.kept.is_some() && self.kept == self.started;
                if matches!(exit, HoldExit::StandbyEnded | HoldExit::ConnectRetry) && !run_started {
                    // The begin of the kept hold waits, or nothing is kept.
                    prop_assert_eq!(end, HoldEnd::default());
                    prop_assert_eq!(&self.book, &before);
                    return Ok(());
                }
                let book = &self.book;
                prop_assert_eq!(book.held, None);
                let stop_run = !standby_ended
                    && matches!(
                        held,
                        Some(Held::Repeat { epoch } | Held::Key { epoch, .. }) if epoch == self.stops
                    );
                prop_assert_eq!(end.stop_run, stop_run);
                match exit {
                    HoldExit::Release | HoldExit::Disconnect | HoldExit::StandbyEnded => {
                        let seek_end = match held {
                            Some(Held::Seek(seek)) => self.kept.map(|id| (id, seek)),
                            _ => None,
                        };
                        prop_assert_eq!(end.seek_end, seek_end);
                        prop_assert_eq!(end.send_at_stop, None);
                        prop_assert_eq!(book.lost, before.lost, "a seek end waits first");
                        if let Some(seek_end) = seek_end {
                            self.seeks.push(seek_end);
                        }
                    }
                    HoldExit::Close | HoldExit::ConnectRetry | HoldExit::Stop => {
                        prop_assert_eq!(end.seek_end, None);
                        prop_assert!(book.queued_ends().is_empty());
                        prop_assert!(book.is_dropped(HoldId(book.last_hold)));
                        let mut all = before.lost;
                        all.add_all(before.queued_ends());
                        if let Some(lost) = held.and_then(Held::lost_end) {
                            all.add(lost);
                        }
                        if exit == HoldExit::Stop {
                            all.add_all(before.sending);
                            prop_assert!(book.sending.is_empty());
                            let sent = all.to_send(wake);
                            let want = (handle && !sent.is_empty()).then_some(sent);
                            prop_assert_eq!(end.send_at_stop, want);
                            if let Some(sent) = want {
                                all.0 &= !sent.0;
                            }
                        } else {
                            prop_assert_eq!(book.sending, before.sending);
                            prop_assert_eq!(end.send_at_stop, None);
                        }
                        prop_assert_eq!(book.lost, all);
                        self.owed.add_all(before.queued_ends());
                        if let Some(lost) = held.and_then(Held::lost_end) {
                            self.owed.add(lost);
                        }
                        if let Some(sent) = end.send_at_stop {
                            self.owed.0 &= !sent.0;
                        }
                    }
                }
                prop_assert_eq!(&self.book, &Self::ended(&before, exit, wake, handle));
                if held.is_some() {
                    prop_assert!(self.kept.take().is_some(), "a kept hold without an id");
                } else {
                    prop_assert!(self.kept.is_none(), "an id without a kept hold");
                }
                if end.stop_run {
                    self.stops += 1;
                }
                // One exit for each kept hold: a second end finds nothing.
                let again = self.book.clone();
                let second = self.book.end(HoldExit::Release, self.stops, wake, handle);
                prop_assert_eq!(second, HoldEnd::default());
                prop_assert_eq!(&self.book, &again);
                Ok(())
            }

            /// The whole book after the end of the kept hold of `before` at `exit`.
            fn ended(before: &HoldBook, exit: HoldExit, wake: WakeEnds, handle: bool) -> HoldBook {
                let mut want = HoldBook {
                    held: None,
                    ..before.clone()
                };
                match exit {
                    HoldExit::Release | HoldExit::Disconnect | HoldExit::StandbyEnded => {
                        if let Some(Held::Seek(seek)) = before.held {
                            want.queued.add(seek);
                            want.waiting += 1;
                        }
                    }
                    HoldExit::Close | HoldExit::ConnectRetry | HoldExit::Stop => {
                        want.dropped_holds = before.last_hold;
                        want.queued = QueuedEnds::default();
                        want.lost.add_all(before.queued_ends());
                        if let Some(lost) = before.held.and_then(Held::lost_end) {
                            want.lost.add(lost);
                        }
                        if exit == HoldExit::Stop {
                            want.lost.add_all(want.sending.take());
                            if handle {
                                want.lost.take_to_send(wake);
                            }
                        }
                    }
                }
                want
            }

            /// A command passes the checks, or is refused and changes nothing.
            fn admit(&self) -> Result<bool, TestCaseError> {
                let before = self.book.clone();
                let full = before.waiting >= MAX_WAITING_CMDS;
                let admitted = self.book.admit().is_ok();
                prop_assert_eq!(admitted, !full);
                prop_assert_eq!(&self.book, &before);
                Ok(admitted)
            }

            /// The run of a command starts: it stops the runs before, and it waits or not.
            fn start_run(&mut self, waits: bool) {
                self.stops += 1;
                if waits {
                    self.book.wait_started();
                    self.waits += 1;
                }
            }

            /// A take handed out `taken`, with `wake`.
            fn taken(
                &mut self,
                before: &HoldBook,
                taken: Option<LostEnds>,
                wake: WakeEnds,
                handle: bool,
            ) -> Result<(), TestCaseError> {
                let book = &self.book;
                let goes_out = !before.lost.to_send(wake).is_empty();
                prop_assert_eq!(taken.is_some(), handle && goes_out);
                match taken {
                    None => prop_assert_eq!(book.lost, before.lost),
                    Some(ends) => {
                        prop_assert!(!ends.is_empty());
                        prop_assert_eq!(ends, before.lost.to_send(wake));
                        prop_assert_eq!(book.lost.0, before.lost.0 & !ends.0);
                        if wake == WakeEnds::Hold {
                            prop_assert_eq!(ends.0 & LostEnds::WAKE, 0, "a wake end went out");
                        }
                        self.owed.0 &= !ends.0;
                    }
                }
                Ok(())
            }

            /// A hold of `kind`, see [`Op::Hold`]. Gives whether a close came.
            fn hold(
                &mut self,
                kind: Kind,
                waits: bool,
                close: bool,
                started: bool,
            ) -> Result<bool, TestCaseError> {
                self.end(HoldExit::Release, WakeEnds::Send, true)?;
                if !self.admit()? {
                    return Ok(false);
                }
                if close {
                    self.end(HoldExit::Close, WakeEnds::Send, false)?;
                }
                if matches!(kind, Kind::Once) {
                    if started {
                        self.start_run(waits);
                    }
                    return Ok(close);
                }
                let last = self.book.last_hold;
                let id = self.book.new_hold();
                prop_assert!(id > HoldId(last));
                prop_assert!(!self.book.is_dropped(id));
                if started {
                    self.start_run(waits);
                    if let Some(held) = kind.held(self.stops) {
                        self.book.keep(held);
                        self.kept = Some(id);
                    }
                }
                Ok(close)
            }

            /// The callback of a seek end that waited, see [`Op::SeekWaited`]. Gives whether the
            /// end moved into the lost ends.
            fn seek_waited(&mut self, index: Index) -> Result<bool, TestCaseError> {
                if self.seeks.is_empty() {
                    return Ok(false);
                }
                let before = self.book.clone();
                let (hold, seek) = self.seeks.remove(index.index(self.seeks.len()));
                let stale = before.is_dropped(hold);
                let moved = self.book.seek_end_waited(hold, seek);
                prop_assert_eq!(self.book.waiting, before.waiting - 1);
                prop_assert_eq!(moved, !stale);
                if stale {
                    prop_assert_eq!(self.book.lost, before.lost);
                    prop_assert_eq!(self.book.queued, before.queued);
                } else {
                    let mut lost = before.lost;
                    lost.add(LostEnd::of_seek(seek));
                    prop_assert_eq!(self.book.lost, lost);
                    self.owed.add(LostEnd::of_seek(seek));
                }
                Ok(moved)
            }

            /// The run of a hold starts or waits to be sent again, see [`Op::Run`]. Only the
            /// record of the started run changes.
            fn run(&mut self, hold: Index, again: bool) -> Result<(), TestCaseError> {
                let ids = self.book.last_hold as usize;
                if ids == 0 {
                    return Ok(());
                }
                let id = HoldId(hold.index(ids) as u64 + 1);
                if self.book.is_dropped(id) {
                    // A run of a dropped hold is not sent.
                    return Ok(());
                }
                let before = self.book.clone();
                if again {
                    self.book.run_waits_again(id);
                    if self.started == Some(id) {
                        self.started = None;
                    }
                } else {
                    self.book.run_started(id);
                    self.started = Some(id);
                }
                let want = HoldBook {
                    started: self.started,
                    ..before
                };
                prop_assert_eq!(&self.book, &want);
                Ok(())
            }

            fn step(&mut self, op: Op) -> Result<(), TestCaseError> {
                let before = self.book.clone();
                // The seek ends that may reach the lost ends in this step.
                let mut may_add_seek = 0;
                match op {
                    Op::Command { waits } => {
                        if self.admit()? {
                            self.start_run(waits);
                        }
                    }
                    Op::Hold {
                        kind,
                        waits,
                        close,
                        started,
                    } => {
                        if self.hold(kind, waits, close, started)? {
                            may_add_seek = SEEK_BITS;
                        }
                    }
                    Op::WaitEnds => {
                        if self.waits > 0 {
                            self.book.wait_ended();
                            self.waits -= 1;
                        }
                    }
                    Op::SeekWaited(index) => {
                        if self.seek_waited(index)? {
                            may_add_seek = SEEK_BITS;
                        }
                    }
                    Op::End(exit) => {
                        self.end(exit, WakeEnds::Send, true)?;
                        if matches!(exit, HoldExit::Close | HoldExit::ConnectRetry) {
                            may_add_seek = SEEK_BITS;
                        }
                    }
                    Op::Run { hold, again } => self.run(hold, again)?,
                    Op::StopRuns => self.stops += 1,
                    Op::TakeForSend { hold, handle } => {
                        if self.in_flight {
                            return Ok(());
                        }
                        let wake = wake(hold);
                        let taken = self.book.take_for_send(wake, handle);
                        self.taken(&before, taken, wake, handle)?;
                        match taken {
                            None => prop_assert_eq!(&self.book, &before),
                            Some(ends) => {
                                prop_assert_eq!(self.book.sending, ends);
                                self.in_flight = true;
                            }
                        }
                    }
                    Op::TakeForRun { hold, handle, key } => {
                        if self.in_flight {
                            return Ok(());
                        }
                        let wake = wake(hold);
                        let run_end = key.map(LostEnd::Key);
                        let taken = self.book.take_for_run(wake, handle, run_end);
                        self.taken(&before, taken, wake, handle)?;
                        let mut sending = taken.unwrap_or_default();
                        if let Some(end) = run_end {
                            sending.add(end);
                        }
                        prop_assert_eq!(self.book.sending, sending);
                        self.in_flight = true;
                    }
                    Op::Sent { kept, newer } => {
                        if !self.in_flight {
                            return Ok(());
                        }
                        let kept = LostEnds(kept & before.sending.0);
                        let release = self.book.sent(kept, newer);
                        prop_assert_eq!(release, newer && !kept.is_empty());
                        prop_assert!(self.book.sending.is_empty());
                        let mut lost = before.lost;
                        lost.add_all(kept);
                        prop_assert_eq!(self.book.lost, lost);
                        self.owed.add_all(kept);
                        self.in_flight = false;
                        may_add_seek = kept.0 & SEEK_BITS;
                    }
                }
                // A seek end reaches the lost ends only after it waited, at a close, at the
                // fallback of `ConnectRetry` or a stop, or when a send kept it.
                let added = self.book.lost.0 & !before.lost.0 & SEEK_BITS;
                prop_assert_eq!(added & !may_add_seek, 0, "a seek end came too early");
                Ok(())
            }
        }

        /// Each order of the steps of the actor keeps the rules of the book. The actor may stop
        /// at the end.
        #[proptest]
        fn hold_book_keeps_its_rules(
            #[strategy(proptest::collection::vec(op(), 0..60))] ops: Vec<Op>,
            stop: Option<(bool, bool)>,
        ) {
            let mut model = Model::default();
            for op in ops {
                model.step(op)?;
                model.check()?;
            }
            if let Some((hold, handle)) = stop {
                model.end(HoldExit::Stop, wake(hold), handle)?;
                model.check()?;
            }
        }
    }
}
