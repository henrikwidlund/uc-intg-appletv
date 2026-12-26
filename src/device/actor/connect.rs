// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Connection: connect, loss, reconnect and retries of missing protocols.

use super::playing::POLL_INTERVAL;
use super::reconnect::{NETWORK_RETRY_INTERVAL, retry_policy, retry_window_open};
use super::siri::siri_available;
use super::{
    AppleTvActor, COMMAND_TIMEOUT_WINDOW, CONNECT_WAIT, CloseKind, CompanionEvent, Ctx, IntoSpan,
    MAX_COMMAND_TIMEOUTS, MISSING_RETRY_STEPS, MRP_JOIN_WAIT, STALL_TIMEOUT, WatchChanged, changes,
    replace_handle,
};
use crate::config_store::DeviceConfig;
use crate::device::state::{Dirty, Power};
use crate::device::{ConfigChanged, DeviceStatus, discovery, pairing_not_valid};
use crate::errors::network_down;
use futures::StreamExt;
use log::{debug, info, warn};
use ratv::mrp::{NowPlaying, Volume};
use ratv::{AppleTv, ClientOptions, Endpoints, Protocol};
use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::net::IpAddr;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::Instant;
use tokio_stream::wrappers::BroadcastStream;

/// Time that Companion connects alone. If it takes longer, MRP alone is tried at the same time.
/// Companion connects in about 30 ms, so a longer time means that a step stalled.
const COMPANION_HEAD_START: Duration = STALL_TIMEOUT;
/// Longest wait for the first now playing and volume state after a connect.
const FIRST_STATE_WAIT: Duration = Duration::from_secs(1);

/// How [`AppleTvActor::on_connected`] got its handle.
#[derive(Clone, Copy)]
pub(super) enum Link {
    /// A new connect. `via` tells how the address was found. With `join`, the handle has only
    /// Companion, and MRP is connected next at these endpoints.
    New {
        via: &'static str,
        join: Option<Endpoints>,
    },
    /// From `connect_missing`. `added` names the new protocols for the log. With
    /// `keep_companion`, Companion is the same as in the handle before, so its requests and
    /// events go on. With `keep_mrp`, MRP is the same, so a running artwork fetch goes on.
    Missing {
        added: &'static str,
        keep_companion: bool,
        keep_mrp: bool,
    },
}

/// Receivers that a command waits on while a connect or the MRP join runs.
pub(super) struct ConnectWait {
    status: watch::Receiver<DeviceStatus>,
    mrp_join: watch::Receiver<Option<Instant>>,
}

impl AppleTvActor {
    /// What to wait on while a connect runs and there is no connection yet, or while MRP
    /// connects after a connect with Companion only.
    /// The status stays `Connecting` between quick retries while the network is not ready, so
    /// the wait goes on over them. It also goes on over the connect that starts at once after a
    /// failed connect when a Remote asked for the device while it ran: the status is
    /// `Connecting` again in the same handler.
    pub(super) fn running_connect(&self) -> Option<ConnectWait> {
        let connecting = self.tv.is_none() && self.status == DeviceStatus::Connecting;
        (connecting || self.joining()).then(|| ConnectWait {
            status: self.status_tx.subscribe(),
            mrp_join: self.mrp_join.subscribe(),
        })
    }

    /// MRP connects after a connect with Companion only.
    pub(super) fn joining(&self) -> bool {
        self.mrp_join.borrow().is_some()
    }

    /// Start the MRP join. Commands wait for it until [`MRP_JOIN_WAIT`] from now.
    fn start_mrp_join(&self) {
        self.mrp_join
            .send_replace(Some(Instant::now() + MRP_JOIN_WAIT));
    }

    /// End the MRP join. Returns `true` if it was running.
    pub(super) fn end_mrp_join(&self) -> bool {
        self.mrp_join.send_if_modified(|j| j.take().is_some())
    }

    fn client_options(&self) -> ClientOptions {
        let mut options = ClientOptions::default();
        options.name.clone_from(&self.ctx.client_name);
        options.stall_timeout = Some(STALL_TIMEOUT);
        options
    }

    /// Start a connect if a connection is wanted, and there is no connection and no connect.
    fn connect(&mut self, ctx: &mut Ctx<Self>) {
        if !self.want
            || matches!(
                self.status,
                DeviceStatus::Connecting | DeviceStatus::Connected
            )
        {
            return;
        }
        self.connect_now(ctx);
    }

    /// Start a connect. The caller has checked that there is no connection and that no connect
    /// runs. Only [`Self::close_for`] stops the connect, so its result comes while the connection
    /// is still wanted and the status is still `Connecting`: a [`Disconnect`] closes at once in
    /// this status. A connection that comes in another state is dropped, which closes it; the
    /// status `Connecting` then becomes `Disconnected`.
    ///
    /// [`Disconnect`]: crate::device::DeviceMsg::Disconnect
    fn connect_now(&mut self, ctx: &mut Ctx<Self>) {
        debug_assert!(self.timers.connect.is_none() && self.tv.is_none());
        self.set_status(DeviceStatus::Connecting);
        self.retry.connect_started();
        #[cfg(test)]
        {
            self.connects += 1;
        }
        let cfg = self.cfg.clone();
        let version = self.cfg_version;
        let options = self.client_options();
        let known = self.endpoints;
        let start = Instant::now();
        let fut = connect_device(known, cfg, options);
        let handle = ctx.spawn(fut.into_span(self), move |(cfg, result), act, ctx| {
            // The connect has ended: the slot is free for the next one.
            act.timers.connect = None;
            if let Some(cfg) = cfg
                && act.cfg_version == version
            {
                act.set_config(cfg.clone());
                act.config_changed(cfg, version);
            }
            match result {
                Ok(Connected { tv, ep, via, join })
                    if act.want && act.status == DeviceStatus::Connecting =>
                {
                    if act.cfg_version == version {
                        act.endpoints = Some(ep);
                    }
                    act.on_connected(tv, Link::New { via, join }, start, ctx);
                }
                // Not wanted anymore, or the status changed. The handle is dropped, which closes
                // the connection. No connect runs now, so `Connecting` becomes `Disconnected`:
                // the next request for the device can then connect. Another status is left as
                // it is.
                Ok(_) => {
                    debug_assert!(false, "a connect ended while it was not wanted");
                    if act.status == DeviceStatus::Connecting {
                        act.set_status(DeviceStatus::Disconnected);
                    }
                    debug!(
                        "[{}] connection dropped: it is not wanted anymore",
                        act.cfg.name
                    );
                }
                Err(ConnectError::Failed(e)) if pairing_not_valid(&e) => {
                    warn!(
                        "[{}] pairing is not valid anymore, pair again: {e}",
                        act.cfg.name
                    );
                    act.pairing_failed(e.is_auth(), ctx);
                }
                // The ratv check: true also when only the Apple TV cannot be reached.
                Err(ConnectError::Failed(e)) if e.is_network_down() && act.network_retry(ctx) => {
                    debug!("[{}] network not ready: {e}", act.cfg.name);
                }
                Err(e) => {
                    match e {
                        ConnectError::Failed(e) => {
                            warn!("[{}] connect failed: {e}", act.cfg.name);
                        }
                        ConnectError::NotFound { pairing_failed } => {
                            info!("[{}] not found on the network", act.cfg.name);
                            // The device at the last endpoints may be another one.
                            if pairing_failed {
                                act.endpoints = None;
                            }
                        }
                    }
                    act.connect_failed(start, ctx);
                }
            }
        });
        self.timers.connect = Some(handle);
    }

    /// A connect failed because the pairing is not valid. No connect is tried again by itself.
    /// `rejected`: the device rejected the credentials. `false` when another device has the
    /// address.
    pub(super) fn pairing_failed(&mut self, rejected: bool, ctx: &mut Ctx<Self>) {
        self.rejected = rejected;
        self.endpoints = None;
        self.lost_connection(ctx);
        self.set_status(DeviceStatus::AuthError);
    }

    /// A connect failed for another reason than the pairing, and no fast retry for a network
    /// that is not ready follows. After a [`Self::start_connect_for_remote`] while it ran,
    /// a new row of attempts starts at once, see [`Self::connect_anew`]: a Remote wants the
    /// device now. The close then keeps the holds whose begin waits, see
    /// [`CloseKind::ConnectRetry`], so they go on with the next connect. Else the next connect
    /// waits, see [`Self::attempt_failed`].
    pub(super) fn connect_failed(&mut self, start: Instant, ctx: &mut Ctx<Self>) {
        if self.retry.take_at_once() && self.want {
            info!(
                "[{}] connect asked during the failed connect, connecting again",
                self.cfg.name
            );
            self.lost_connection_for(CloseKind::ConnectRetry, ctx);
            self.connect_anew(ctx);
        } else {
            self.attempt_failed(start, ctx);
        }
    }

    /// A connect failed for another reason, or a connection that was not stable was lost. The
    /// entities become unavailable, and a connect is tried again later. `since` is the start of
    /// the connect, or the end of the connection. Without `want`, it is the disconnect, see
    /// [`Self::lost_connection`].
    fn attempt_failed(&mut self, since: Instant, ctx: &mut Ctx<Self>) {
        self.lost_connection(ctx);
        self.schedule_reconnect(since, ctx);
    }

    /// Send the configuration that the device found on the network to the device manager, which
    /// saves it. `version` is the [`Self::cfg_version`] of the connect that found it.
    fn config_changed(&self, cfg: DeviceConfig, version: u64) {
        self.sink.send_config(ConfigChanged {
            key: self.key.clone(),
            cfg,
            version,
        });
    }

    /// Log the new handle. Returns the endpoints for the MRP join and `keep_companion`.
    fn log_link(&self, link: Link, ms: u128) -> (Option<Endpoints>, bool) {
        match link {
            Link::New { via, join: None } => {
                info!("[{}] connected in {ms} ms ({via})", self.cfg.name);
                (None, false)
            }
            Link::New {
                via,
                join: Some(ep),
            } => {
                info!(
                    "[{}] Companion connected in {ms} ms ({via}), MRP next",
                    self.cfg.name
                );
                (Some(ep), false)
            }
            Link::Missing {
                added,
                keep_companion,
                ..
            } => {
                info!("[{}] {added} connected in {ms} ms", self.cfg.name);
                (None, keep_companion)
            }
        }
    }

    /// Use a new handle. `start` is the start of the connect. While MRP joins, the MRP state
    /// stays as it is.
    fn on_connected(&mut self, tv: AppleTv, link: Link, start: Instant, ctx: &mut Ctx<Self>) {
        let generation = self.count_handle(link, tv.is_open(Protocol::Mrp));
        let now = Instant::now();
        let (join, keep_companion) = self.log_link(link, (now - start).as_millis());
        let join_mrp = join.is_some();
        self.connected_at = Some(now);
        self.retry.connected();
        self.command_timeouts.clear();

        let mut dirty = Dirty::CONNECTION;
        let mut any_missing = false;
        for protocol in missing(&tv) {
            any_missing = true;
            if join_mrp && protocol == Protocol::Mrp {
                continue;
            }
            warn!(
                "[{}] not connected: {}",
                self.cfg.name,
                lost_features(protocol)
            );
            dirty |= self.clear_protocol_state(protocol);
        }

        self.s.connected = true;
        // Companion is open, so only the MRP mode can need the join.
        self.s.siri = siri_available(&tv, self.cfg.siri_mode) || join_mrp;
        if !join_mrp {
            let own_uid = tv.mrp().and_then(ratv::mrp::Client::own_output_uid);
            dirty |= self.s.set_own_output_uid(own_uid);
        }

        let rx = tv.now_playing();
        let h = ctx.spawn_stream(
            changes(rx.clone(), WatchChanged::NowPlaying(generation)),
            |msg, act: &mut Self, ctx| act.watch_changed(msg, ctx),
        );
        replace_handle(ctx, &mut self.timers.now_playing, h);
        self.np = Some(rx);
        // `volume()` also returns the channel of a closed MRP client.
        if let Some(rx) = tv.volume().filter(|_| tv.is_open(Protocol::Mrp)) {
            let h = ctx.spawn_stream(
                changes(rx.clone(), WatchChanged::Volume(generation)),
                |msg, act: &mut Self, ctx| act.watch_changed(msg, ctx),
            );
            replace_handle(ctx, &mut self.timers.volume, h);
            self.volume = Some(rx);
        }
        // The stream of a kept Companion still runs.
        if !keep_companion && let Some(companion) = tv.companion() {
            self.companion_gen += 1;
            let companion_gen = self.companion_gen;
            let events = BroadcastStream::new(companion.events()).map(move |e| CompanionEvent {
                companion_gen,
                event: e.ok(),
            });
            let h = ctx.spawn_stream(events, |msg, act: &mut Self, ctx| {
                act.companion_event(msg, ctx);
            });
            replace_handle(ctx, &mut self.timers.companion, h);
            // ratv decides this once for each Companion connection.
            if !companion.refresh_checks_connection() {
                debug!(
                    "[{}] no fetch answer in time at the connect: a state read does not check \
                     the connection",
                    self.cfg.name
                );
            }
        }

        let mrp_open = tv.is_open(Protocol::Mrp);
        self.mrp_first = mrp_open && !tv.now_playing_known();
        self.tv = Some(tv);
        self.check_no_player(ctx);
        // Before the status: a command that waits for the connect then waits for MRP too.
        if join_mrp {
            self.start_mrp_join();
        } else {
            self.end_mrp_join();
        }
        self.watch_closed(ctx);
        self.set_status(DeviceStatus::Connected);
        self.release_lost_ends(ctx);
        // A kept Companion has these from the handle before.
        if !keep_companion {
            // The power state first, then the apps and accounts, one request at a time.
            self.read_power(ctx, true);
        }
        // Until the device sends its state, the channels hold empty values. Using them would clear
        // what the Remote shows, so they are used only when they have data, after the first
        // update or after a wait. The first value can already have data without a change mark.
        let np_known = self.np_known();
        if np_known {
            dirty |= self.update_now_playing(ctx);
        }
        if self
            .volume
            .as_ref()
            .is_some_and(|rx| rx.has_changed().unwrap_or(false))
        {
            dirty |= self.update_volume();
        }
        // An item that waits for MRP gets its fetch now, or after the first MRP value.
        dirty |= self.artwork_connected(ctx);
        // Before the first MRP value, the channel has only Companion data: the wait for ratv runs.
        self.first_state_wait(np_known && !self.mrp_first, ctx);
        self.emit(dirty);

        self.scan_outputs(ctx);
        self.timers.poll = Some(ctx.run_interval(POLL_INTERVAL, Self::poll));
        // `watch_closed` sees only the open protocols, so the missing ones are tried again here.
        if any_missing {
            self.start_missing(join, ctx);
        }
    }

    /// Use now playing and the volume after [`FIRST_STATE_WAIT`], also without data. Without
    /// `np_known`, now playing is used as soon as ratv knows it: it can know it without a change
    /// of the channel, for example when Companion says that nothing plays.
    pub(super) fn first_state_wait(&mut self, np_known: bool, ctx: &mut Ctx<Self>) {
        let generation = self.generation;
        if let Some(old) = self.timers.first_state.take() {
            ctx.cancel(old);
        }
        if !np_known && let Some(tv) = self.tv.clone() {
            let handle = ctx.spawn(
                async move { tv.wait_now_playing_known(FIRST_STATE_WAIT).await }.into_span(self),
                move |known, act, ctx| act.first_state_done(generation, known, ctx),
            );
            self.timers.first_state = Some(handle);
        }
        // The volume has no such check, and ratv may not know now playing within the wait.
        ctx.run_later(FIRST_STATE_WAIT, move |act, ctx| {
            if act.generation == generation {
                act.mrp_first = false;
                let dirty = act.update_now_playing(ctx)
                    | act.update_volume()
                    | act.fetch_artwork_if_wanted(ctx);
                act.emit(dirty);
            }
        });
    }

    /// End of the wait of [`first_state_wait`](Self::first_state_wait) for `generation`.
    /// Does nothing for an older generation.
    pub(super) fn first_state_done(&mut self, generation: u64, known: bool, ctx: &mut Ctx<Self>) {
        if self.generation != generation {
            return;
        }
        self.timers.first_state = None;
        if known {
            let dirty = self.update_now_playing(ctx);
            self.emit(dirty);
        }
    }

    /// Now playing has data from the device: ratv knows it, or the channel has data. The channel
    /// can have data that ratv does not count, for example from a protocol that closed.
    fn np_known(&self) -> bool {
        self.tv.as_ref().is_some_and(AppleTv::now_playing_known)
            || self.np.as_ref().is_some_and(|rx| {
                rx.has_changed().unwrap_or(false) || *rx.borrow() != NowPlaying::default()
            })
    }

    /// Wait until one of the open protocols closes. When the other protocol is still open, it
    /// stays in use and the closed one is connected again.
    fn watch_closed(&mut self, ctx: &mut Ctx<Self>) {
        let Some(tv) = self.tv.clone() else { return };
        let generation = self.generation;
        let fut = async move {
            // Both closed before this call: the callback sees no open protocol and reconnects.
            tv.closed_protocol()
                .await
                .unwrap_or((Protocol::Companion, None))
        };
        let handle = ctx.spawn(fut.into_span(self), move |(protocol, reason), act, ctx| {
            if act.generation != generation {
                return;
            }
            act.timers.closed = None;
            let open = act
                .tv
                .as_ref()
                .is_some_and(|tv| tv.is_open(Protocol::Companion) || tv.is_open(Protocol::Mrp));
            match (&reason, open) {
                (Some(e), true) => warn!(
                    "[{}] {protocol:?} closed: {e}. {}",
                    act.cfg.name,
                    lost_features(protocol)
                ),
                (None, true) => warn!(
                    "[{}] {protocol:?} closed. {}",
                    act.cfg.name,
                    lost_features(protocol)
                ),
                (Some(e), false) => warn!("[{}] connection closed: {e}", act.cfg.name),
                (None, false) => info!("[{}] connection closed", act.cfg.name),
            }
            if open {
                act.protocol_lost(protocol, ctx);
            } else {
                act.all_protocols_closed(ctx);
            }
        });
        self.timers.closed = Some(handle);
    }

    /// One protocol closed and the other is still open. Show what is gone and connect it again.
    /// This is not an MRP join: commands do not wait, and the full update clears the MRP fields,
    /// because a lost MRP can stay lost.
    fn protocol_lost(&mut self, protocol: Protocol, ctx: &mut Ctx<Self>) {
        let Some(tv) = &self.tv else { return };
        let mut dirty = Dirty::NONE;
        let siri = siri_available(tv, self.cfg.siri_mode);
        if self.s.siri != siri {
            self.s.siri = siri;
            dirty |= Dirty::CONNECTION;
        }
        // The own output uid stays after an MRP loss: it is the fixed AirPlay id of the Apple TV,
        // and it keeps the Apple TV out of the output list. A lost Companion leaves the power
        // state unknown: the held lost ends go out.
        dirty |= self.with_wake_rule(ctx, |act| act.clear_protocol_state(protocol));
        // A Siri session that waits for the Apple TV to wake ends: Companion is not open.
        if protocol == Protocol::Companion {
            self.siri_power_changed();
        }
        self.emit(dirty);
        self.watch_closed(ctx);
        self.start_missing(None, ctx);
    }

    /// Clear the state that comes from `protocol`, which is not connected. For Companion it
    /// changes an input of the rule for held lost ends: a call while connected goes through
    /// [`Self::with_wake_rule`].
    pub(super) fn clear_protocol_state(&mut self, protocol: Protocol) -> Dirty {
        match protocol {
            Protocol::Mrp => {
                // Results of requests to the closed client are not used.
                self.mrp_gen += 1;
                self.mrp_first = false;
                let artwork = self.artwork_mrp_lost();
                self.expected_mute = None;
                // A running fast forward or rewind would block the retry of MRP.
                self.seek = None;
                // The volume channel ends with MRP. Now playing goes on with Companion data.
                self.volume = None;
                self.s.update_volume(&Volume::default()) | artwork
            }
            Protocol::Companion => {
                // Results of requests to the closed client are not used.
                self.companion_gen += 1;
                self.expected_power = None;
                self.s.set_power(Power::Unknown)
            }
            _ => Dirty::NONE,
        }
    }

    /// Try the missing protocols at once, then after each wait in [`MISSING_RETRY_STEPS`], from
    /// the first wait. At once, because after a restart of the device the connect is refused, and
    /// a scan finds the new port in about 2 s. `ep` is used for this try instead of the known
    /// endpoints.
    pub(super) fn start_missing(&mut self, ep: Option<Endpoints>, ctx: &mut Ctx<Self>) {
        self.missing_step = 0;
        self.schedule_missing(ctx);
        self.retry_missing_at(ep, ctx);
    }

    /// Try the missing protocols after the next wait in [`MISSING_RETRY_STEPS`], then again. A
    /// running timer is stopped.
    pub(super) fn schedule_missing(&mut self, ctx: &mut Ctx<Self>) {
        if let Some(handle) = self.timers.missing.take() {
            ctx.cancel(handle);
        }
        let wait = missing_retry_wait(self.missing_step);
        self.timers.missing = Some(ctx.run_later(wait, |act, ctx| {
            act.timers.missing = None;
            // A try that still runs, or the wait of a `Disconnect`, does not use up the step.
            if !act.missing_running && act.want {
                act.missing_step = act.missing_step.saturating_add(1);
            }
            act.schedule_missing(ctx);
            act.retry_missing(ctx);
        }));
    }

    /// [`Self::lost_connection_for`] with [`CloseKind::Plain`].
    pub(super) fn lost_connection(&mut self, ctx: &mut Ctx<Self>) {
        self.lost_connection_for(CloseKind::Plain, ctx);
    }

    /// Drop the connection, with `kind` for [`Self::close_for`], and mark the entities
    /// unavailable. Without `want`, a [`Disconnect`] waits for a running command: the loss is
    /// handled as that disconnect, which closes with [`CloseKind::Plain`] and ignores `kind`, and
    /// the entities keep their state.
    ///
    /// [`Disconnect`]: crate::device::DeviceMsg::Disconnect
    fn lost_connection_for(&mut self, kind: CloseKind, ctx: &mut Ctx<Self>) {
        debug_assert!(kind == CloseKind::Plain || self.want);
        if !self.want {
            self.disconnect(ctx);
            return;
        }
        self.close_for(kind, ctx);
        self.set_status(DeviceStatus::Disconnected);
        if self.s.connected {
            let dirty = self.s.disconnected();
            self.emit(dirty);
        }
    }

    /// Both protocols closed. A connection that was up long enough to count as stable (see
    /// [`retry_policy`]) is made again at once, and the entities keep their state through that
    /// connect, see [`Self::reconnect_now`]. The loss of a connection that was not stable counts as
    /// a failed attempt: the entities become unavailable, and the next connect waits. Without
    /// `want`, it is the disconnect.
    fn all_protocols_closed(&mut self, ctx: &mut Ctx<Self>) {
        let policy = retry_policy();
        if self
            .connected_at
            .is_some_and(|t| policy.is_stable(t.elapsed()))
        {
            if self.want {
                info!(
                    "[{}] connection was stable, reconnecting at once",
                    self.cfg.name
                );
            }
            self.reconnect_now(ctx);
        } else {
            self.attempt_failed(Instant::now(), ctx);
        }
    }

    /// Close the connection and connect again at once. The entities keep their state through
    /// this connect: the status is `Connecting` until it ends, and only a failed connect makes
    /// them unavailable, see [`Self::connect_failed`]. Without `want`, it is the disconnect, as
    /// in [`Self::lost_connection`].
    fn reconnect_now(&mut self, ctx: &mut Ctx<Self>) {
        if !self.want {
            self.disconnect(ctx);
            return;
        }
        self.close(ctx);
        self.connect_anew(ctx);
    }

    /// Start a new row of attempts: stop the reconnect timer, reset the count and connect. The
    /// caller has checked that there is no connection and that no connect runs.
    fn connect_anew(&mut self, ctx: &mut Ctx<Self>) {
        self.stop_reconnect(ctx);
        self.retry.new_row();
        self.connect_now(ctx);
    }

    /// Connect again after the [`retry_policy`] delay for the failed attempts in a row, counted
    /// with this one. The delay counts from `since`: the start of a connect that failed, or the
    /// end of a connection that was not stable. The wait is at least the
    /// [`RetryPolicy::min_gap`](ucr_integration::supervisor::RetryPolicy::min_gap) of that policy.
    fn schedule_reconnect(&mut self, since: Instant, ctx: &mut Ctx<Self>) {
        if !self.want {
            return;
        }
        self.cancel_timers(ctx);
        let now = Instant::now();
        let wait = self.retry.backoff(since, now, jitter()) - now;
        debug!("[{}] reconnect in {} ms", self.cfg.name, wait.as_millis());
        self.arm_reconnect(wait, ctx);
    }

    /// Stop the reconnect timer and end its wait. [`Self::cancel_timers`] does this too.
    pub(super) fn stop_reconnect(&mut self, ctx: &mut Ctx<Self>) {
        if let Some(handle) = self.timers.reconnect.take() {
            ctx.cancel(handle);
        }
        self.retry.wait_stopped();
    }

    /// Start the reconnect timer. No reconnect timer runs: the caller has stopped it, or a connect
    /// ran.
    fn arm_reconnect(&mut self, wait: Duration, ctx: &mut Ctx<Self>) {
        debug_assert!(self.timers.reconnect.is_none());
        self.timers.reconnect = Some(ctx.run_later(wait, |act, ctx| {
            act.timers.reconnect = None;
            if act.retry.timer_fired() {
                // The fast retry while the network is not ready. The connection is still
                // wanted, and no connect runs: a `Disconnect` and each other path that ends the
                // wait stop this timer.
                act.connect_now(ctx);
            } else {
                // The delay after a failed attempt.
                act.connect(ctx);
            }
        }));
    }

    /// Connect again soon while the network is not ready. Returns `false` when the time for this
    /// is over: the caller then logs the failed connect as a warning, so the line here is only
    /// debug. The status stays `Connecting` during the wait, see [`Self::waits_network_retry`].
    fn network_retry(&mut self, ctx: &mut Ctx<Self>) -> bool {
        let now = Instant::now();
        let Some(at) = self.retry.network_down(now) else {
            debug!("[{}] network not ready", self.cfg.name);
            return false;
        };
        self.arm_reconnect(at - now, ctx);
        true
    }

    /// The wait for the next connect while the network is not ready, see
    /// [`Self::network_retry`]: the status is `Connecting`, no connect runs, and the reconnect
    /// timer starts the next one. A connect request or a command starts it at once.
    pub(super) fn waits_network_retry(&self) -> bool {
        self.status == DeviceStatus::Connecting && self.retry.waits_network()
    }

    /// There is no connection and no connect runs, so a connect can start: the status is
    /// `Disconnected`, or the next connect waits while the network is not ready.
    pub(super) fn can_connect(&self) -> bool {
        self.status == DeviceStatus::Disconnected || self.waits_network_retry()
    }

    /// Connect again if too many commands or state reads timed out in a short time.
    ///
    /// The connection can look open while one protocol does not answer.
    /// Commands that work do not reset the count, because they can use the other protocol.
    pub(super) fn command_timed_out(&mut self, ctx: &mut Ctx<Self>) {
        let now = Instant::now();
        if self.command_timeouts.len() == MAX_COMMAND_TIMEOUTS {
            self.command_timeouts.pop_front();
        }
        self.command_timeouts.push_back(now);
        if self.command_timeouts.len() < MAX_COMMAND_TIMEOUTS
            || self
                .command_timeouts
                .front()
                .is_some_and(|t| now - *t > COMMAND_TIMEOUT_WINDOW)
        {
            return;
        }
        warn!(
            "[{}] {MAX_COMMAND_TIMEOUTS} timeouts in {} s, {}",
            self.cfg.name,
            COMMAND_TIMEOUT_WINDOW.as_secs(),
            if self.want { "reconnecting" } else { "closing" }
        );
        self.command_timeouts.clear();
        self.reconnect_now(ctx);
    }

    /// Start a connect if none runs. A failed pairing is tried again. During the wait of a
    /// [`Disconnect`], keeps the connection.
    ///
    /// [`Disconnect`]: crate::device::DeviceMsg::Disconnect
    pub(super) fn start_connect(&mut self, ctx: &mut Ctx<Self>) {
        if !self.want && self.status == DeviceStatus::Connected {
            self.want_again(ctx);
            return;
        }
        self.want = true;
        if self.status == DeviceStatus::AuthError {
            self.set_status(DeviceStatus::Disconnected);
        }
        if self.can_connect() {
            // A running fast network retry keeps its end, so key presses cannot extend it.
            self.retry.requested(Instant::now());
            self.connect_anew(ctx);
        }
    }

    /// [`Self::start_connect`] for a Remote that wants the device now, for example after it woke.
    /// If a connect runs, the count of failed attempts starts again, and if that connect fails,
    /// the next one starts at once, see [`Self::connect_failed`]. An ended fast retry window
    /// for a network that is not ready opens again.
    pub(super) fn start_connect_for_remote(&mut self, ctx: &mut Ctx<Self>) {
        self.retry.remote_asked(Instant::now());
        self.start_connect(ctx);
    }

    /// Keep the connection during the wait of a [`Disconnect`]. The missing protocols are tried
    /// at once, because their timer can have skipped tries in the wait. After a change of
    /// address, pairing or device ids in the wait, connects again with the new values.
    ///
    /// [`Disconnect`]: crate::device::DeviceMsg::Disconnect
    pub(super) fn want_again(&mut self, ctx: &mut Ctx<Self>) {
        self.want = true;
        if self.stale_config {
            self.reconnect_for_config(ctx);
            return;
        }
        if self.timers.missing.is_some() {
            self.retry_missing(ctx);
        }
    }

    /// Connect again at once after a change of address, pairing or device ids, see
    /// [`Self::reconnect_now`]. A command from before the change that does not run yet is not
    /// sent (see `run::Start::running`). A voice start from before that has not started Siri does
    /// not start it (see `siri::SiriFlags::closed`). A reconnect timer from before is stopped.
    pub(super) fn reconnect_for_config(&mut self, ctx: &mut Ctx<Self>) {
        info!("[{}] configuration changed, reconnecting", self.cfg.name);
        self.disconnects.fetch_add(1, Ordering::Relaxed);
        self.closes.fetch_add(1, Ordering::Relaxed);
        self.reconnect_now(ctx);
    }

    /// Connect the missing protocols: first at the known endpoints, then after a scan if the
    /// device refused the connect or an endpoint is not known. The open protocols stay connected.
    /// Skipped while Siri or a fast forward or rewind is active: a new handle restarts the tasks
    /// of the connection, and a new MRP connection does not know about a running fast forward.
    /// Not skipped when the MRP join starts: commands wait for it a short time, Siri over MRP
    /// until it ends, and no fast forward runs yet. The check holds only at the start: a fast
    /// forward that starts after the short wait can end through the new handle after the join.
    /// Later tries, after the join ended, are skipped as above.
    fn retry_missing(&mut self, ctx: &mut Ctx<Self>) {
        self.retry_missing_at(None, ctx);
    }

    /// [`Self::retry_missing`] with `ep` instead of the known endpoints, if set.
    fn retry_missing_at(&mut self, ep: Option<Endpoints>, ctx: &mut Ctx<Self>) {
        // Not while a try runs, or in the wait of a `Disconnect`: the timer goes on, for a
        // `Connect` in the wait.
        if self.missing_running || !self.want {
            return;
        }
        let Some(tv) = self.tv.clone() else { return };
        // `siri_lock` is held while a session that the actor let go still sends its audio.
        let siri = self.siri.is_some() || self.siri_lock.try_lock().is_err();
        if !self.joining() && (siri || self.seek.is_some()) {
            debug!(
                "[{}] missing protocol retry skipped: device is busy",
                self.cfg.name
            );
            self.missing_network_end = None;
            return;
        }
        self.missing_running = true;
        let start = Instant::now();
        let version = self.cfg_version;
        let mut cfg = self.cfg.clone();
        let ep = ep.or(self.endpoints).unwrap_or_default();
        let options = self.client_options();
        let fut = async move {
            if has_missing_endpoints(&tv, ep) {
                match tv.connect_missing(&ep, &cfg.credentials, &options).await {
                    // The service may listen on another port now.
                    Err(e) if e.is_refused() => {
                        debug!("[{}] missing protocols refused, scanning: {e}", cfg.name);
                    }
                    result => return (None, ep, result),
                }
            }
            let found = match discovery::find(&cfg).await {
                Ok(found) => found,
                Err(e) => {
                    debug!("[{}] scan failed: {e}", cfg.name);
                    None
                }
            };
            let changed = found
                .as_ref()
                .is_some_and(|d| discovery::update_config(&mut cfg, d));
            let ep = found
                .as_ref()
                .map_or(ep, |d| merge_endpoints(ep, Endpoints::from(d)));
            // Also with the same ports: a refused connect costs little, and the service can start
            // again on the same port.
            let result = tv.connect_missing(&ep, &cfg.credentials, &options).await;
            (changed.then_some(cfg), ep, result)
        };
        let handle = ctx.spawn(fut.into_span(self), move |(cfg, ep, result), act, ctx| {
            // The try has ended: the slot is free for the next one. `close` stops a running
            // try, and no other try or connect runs with it, so the handle of the actor is the
            // one that the try started with.
            act.timers.missing_try = None;
            if let Some(cfg) = cfg
                && act.cfg_version == version
            {
                act.set_config(cfg.clone());
                act.config_changed(cfg, version);
            }
            act.missing_running = false;
            if act.cfg_version == version {
                act.endpoints = Some(ep);
            }
            let joined = act.end_mrp_join();
            if joined && let Err(e) = &result {
                act.mrp_join_failed(e, ctx);
            }
            match result {
                // The ratv check: true also when only the Apple TV cannot be reached.
                Err(e) if e.is_network_down() => act.missing_network_retry(ctx),
                // Retries cannot fix the pairing. The next connect tries again.
                Err(e) if pairing_not_valid(&e) => act.stop_missing(&e, joined, ctx),
                Err(e) => {
                    act.missing_network_end = None;
                    // `mrp_join_failed` has logged it.
                    if !joined {
                        debug!("[{}] missing protocols did not connect: {e}", act.cfg.name);
                    }
                }
                Ok(Some(tv)) => {
                    act.missing_network_end = None;
                    act.use_handle(tv, start, ctx);
                }
                Ok(None) => act.missing_network_end = None,
            }
        });
        self.timers.missing_try = Some(handle);
    }

    /// MRP did not connect after a connect with Companion only. Show what is missing and clear
    /// the MRP fields of now playing, as a connect without MRP does.
    fn mrp_join_failed(&mut self, e: &ratv::Error, ctx: &mut Ctx<Self>) {
        let Some(tv) = &self.tv else { return };
        warn!(
            "[{}] MRP did not connect: {e}. {}",
            self.cfg.name,
            lost_features(Protocol::Mrp)
        );
        let mut dirty = Dirty::NONE;
        let siri = siri_available(tv, self.cfg.siri_mode);
        if self.s.siri != siri {
            self.s.siri = siri;
            dirty |= Dirty::CONNECTION;
        }
        dirty |= self.s.set_own_output_uid(None);
        dirty |= self.clear_protocol_state(Protocol::Mrp);
        // After the first state wait, a connect without MRP has also cleared the MRP fields.
        if self.np_known()
            || self
                .connected_at
                .is_some_and(|t| t.elapsed() >= FIRST_STATE_WAIT)
        {
            dirty |= self.update_now_playing(ctx);
        }
        self.emit(dirty);
    }

    /// Try the missing protocols again soon while the network is not ready, for example right
    /// after wake-up. When the time for this is over, the next try comes from
    /// [`Self::schedule_missing`].
    fn missing_network_retry(&mut self, ctx: &mut Ctx<Self>) {
        if !retry_window_open(&mut self.missing_network_end, Instant::now()) {
            debug!(
                "[{}] network not ready, missing protocols are tried again later",
                self.cfg.name
            );
            self.missing_network_end = None;
            return;
        }
        let generation = self.generation;
        ctx.run_later(NETWORK_RETRY_INTERVAL, move |act, ctx| {
            if act.generation == generation {
                act.retry_missing(ctx);
            }
        });
    }

    /// Stop connecting the missing protocols after a pairing error. Retries cannot fix the
    /// pairing. The next connect tries again. With `joined`, `mrp_join_failed` has logged it.
    pub(super) fn stop_missing(&mut self, e: &ratv::Error, joined: bool, ctx: &mut Ctx<Self>) {
        self.missing_network_end = None;
        if let Some(handle) = self.timers.missing.take() {
            ctx.cancel(handle);
        }
        if joined {
            info!("[{}] no more tries until the next connect", self.cfg.name);
        } else {
            warn!(
                "[{}] missing protocols not connected, pairing not accepted: {e}. No more tries \
                 until the next connect",
                self.cfg.name
            );
        }
    }

    /// Use a handle that has more protocols than the current one. `start` is the start of the
    /// connect. Both handles share the open protocols, so the old one is dropped without close.
    /// Requests and events of a Companion that stays open go on.
    fn use_handle(&mut self, tv: AppleTv, start: Instant, ctx: &mut Ctx<Self>) {
        let open = |tv: Option<&AppleTv>, p| tv.is_some_and(|tv| tv.is_open(p));
        let old = self.tv.as_ref();
        let keep_companion = open(old, Protocol::Companion) && open(Some(&tv), Protocol::Companion);
        let keep_mrp = open(old, Protocol::Mrp) && open(Some(&tv), Protocol::Mrp);
        let added = match (
            !open(old, Protocol::Companion) && open(Some(&tv), Protocol::Companion),
            !open(old, Protocol::Mrp) && open(Some(&tv), Protocol::Mrp),
        ) {
            (true, true) => "Companion and MRP",
            (true, false) => "Companion",
            (false, true) => "MRP",
            (false, false) => "no new protocol",
        };
        self.cancel_handle_timers(ctx);
        self.tv = None;
        self.np = None;
        self.volume = None;
        self.missing_step = 0;
        let connected_at = self.connected_at;
        let link = Link::Missing {
            added,
            keep_companion,
            keep_mrp,
        };
        self.on_connected(tv, link, start, ctx);
        // The connection did not drop, so its start stays.
        self.connected_at = connected_at;
    }
}

/// Why a connect failed.
enum ConnectError {
    /// The scan did not find the device. `pairing_failed`: the last endpoints gave a pairing error.
    NotFound {
        pairing_failed: bool,
    },
    Failed(ratv::Error),
}

/// A successful connect.
struct Connected {
    tv: AppleTv,
    ep: Endpoints,
    /// How the address was found, for the log.
    via: &'static str,
    /// Set when the handle has only Companion: MRP is connected next at these endpoints.
    join: Option<Endpoints>,
}

type ConnectResult = Result<Connected, ConnectError>;

/// Connect at the last endpoints, else find the device and connect there. Also returns the
/// configuration if discovery changed it.
async fn connect_device(
    known: Option<Endpoints>,
    mut cfg: DeviceConfig,
    options: ClientOptions,
) -> (Option<DeviceConfig>, ConnectResult) {
    // A pairing error at the last address can come from another device that has this
    // address now. Then the scan below finds the device by its ids.
    let mut pairing_failed_at = None;
    if let Some(ep) = known {
        match connect_endpoints(ep, &cfg.credentials, &options).await {
            Ok((tv, join_mrp)) => {
                let via = "last address";
                let join = join_mrp.then_some(ep);
                return (None, Ok(Connected { tv, ep, via, join }));
            }
            Err(e) if pairing_not_valid(&e) => {
                debug!("[{}] last endpoints failed, scanning: {e}", cfg.name);
                pairing_failed_at = Some((ep, e));
            }
            // The driver check: true only when the network of this computer is down. A scan
            // fails the same way.
            Err(e) if network_down(&e) => return (None, Err(ConnectError::Failed(e))),
            Err(e) => debug!("[{}] last endpoints failed, scanning: {e}", cfg.name),
        }
    }
    let device = match discovery::find(&cfg).await {
        Ok(Some(d)) => d,
        Ok(None) => {
            let pairing_failed = pairing_failed_at.is_some();
            return (None, Err(ConnectError::NotFound { pairing_failed }));
        }
        Err(e) => return (None, Err(ConnectError::Failed(e))),
    };
    let changed = discovery::update_config(&mut cfg, &device);
    let ep = Endpoints::from(&device);
    if let Some((old, e)) = pairing_failed_at {
        // Same address: the device itself refused the pairing. A second connect fails the same way.
        if ip(ep) == ip(old) {
            return (changed.then_some(cfg), Err(ConnectError::Failed(e)));
        }
        if let Some(old) = ip(old) {
            info!(
                "[{}] another device is at {old}, using the new address",
                cfg.name
            );
        }
    }
    let result = connect_endpoints(ep, &cfg.credentials, &options).await;
    (
        changed.then_some(cfg),
        result
            .map(|(tv, join_mrp)| Connected {
                tv,
                ep,
                via: "scan",
                join: join_mrp.then_some(ep),
            })
            .map_err(ConnectError::Failed),
    )
}

/// Connect Companion first: it is faster and has the power state, so a slow MRP does not hold
/// it back. MRP is then connected with `connect_missing`, unless it connected during the race.
/// Returns the handle and `true` if MRP is still to be connected.
///
/// MRP alone is tried when Companion fails, and also when Companion takes longer than
/// [`COMPANION_HEAD_START`]. So a device with only MRP still connects. A fast Companion error
/// adds the MRP connect time, a slow one at most [`COMPANION_HEAD_START`]. MRP is not tried when
/// the network is not ready: it fails the same way. When both connect, the handle has both.
async fn connect_endpoints(
    ep: Endpoints,
    credentials: &ratv::Credentials,
    options: &ClientOptions,
) -> Result<(AppleTv, bool), ratv::Error> {
    let (Some(companion), Some(airplay)) = (ep.companion, ep.airplay) else {
        return AppleTv::connect(&ep, credentials, options)
            .await
            .map(|tv| (tv, false));
    };
    let companion_ep = Endpoints::new(Some(companion), None);
    let mrp_ep = Endpoints::new(None, Some(airplay));
    // Boxed: a connect future is large, and two run here.
    let (result, extra) = companion_first(
        Box::pin(AppleTv::connect(&companion_ep, credentials, options)),
        || Box::pin(AppleTv::connect(&mrp_ep, credentials, options)),
        COMPANION_HEAD_START,
        // The ratv check: true also when only the Apple TV cannot be reached. MRP then fails
        // the same way.
        |e: &ratv::Error| !e.is_network_down(),
    )
    .await;
    match (result, extra) {
        // The handles share their clients with the new one, so they are dropped without close.
        (Ok((tv, _)), Some(mrp)) => {
            AppleTv::from_clients(tv.companion().cloned(), mrp.mrp().cloned(), options)
                .map(|tv| (tv, false))
        }
        (result, _) => result,
    }
}

/// Run `companion`. Start `mrp` when `companion` fails and `try_mrp` allows it, or when
/// `companion` takes longer than `head_start`. A Companion result wins. When both fail, the
/// Companion error is returned, as `AppleTv::connect` does.
///
/// Returns the result with `true` if it came from `companion`. When both connect, also returns
/// the MRP result.
async fn companion_first<T, E, C, M>(
    companion: C,
    mrp: impl FnOnce() -> M,
    head_start: Duration,
    try_mrp: impl Fn(&E) -> bool,
) -> (Result<(T, bool), E>, Option<T>)
where
    C: Future<Output = Result<T, E>>,
    M: Future<Output = Result<T, E>>,
{
    let mut companion = std::pin::pin!(companion);
    let (companion, mrp) = match tokio::time::timeout(head_start, &mut companion).await {
        Ok(Ok(tv)) => (Ok(tv), None),
        Ok(Err(e)) if !try_mrp(&e) => (Err(e), None),
        Ok(Err(e)) => (Err(e), Some(mrp().await)),
        Err(_) => {
            let mut mrp = std::pin::pin!(mrp());
            tokio::select! {
                biased;
                result = &mut companion => match result {
                    // Dropping `mrp` stops its connect.
                    Ok(tv) => (Ok(tv), None),
                    Err(e) if !try_mrp(&e) => (Err(e), None),
                    Err(e) => (Err(e), Some(mrp.await)),
                },
                result = &mut mrp => (companion.await, Some(result)),
            }
        }
    };
    match (companion, mrp) {
        (Ok(tv), Some(Ok(extra))) => (Ok((tv, true)), Some(extra)),
        (Ok(tv), _) => (Ok((tv, true)), None),
        (Err(_), Some(Ok(tv))) => (Ok((tv, false)), None),
        (Err(e), _) => (Err(e), None),
    }
}

/// Protocols of `tv` that are not open.
fn missing(tv: &AppleTv) -> impl Iterator<Item = Protocol> + '_ {
    [Protocol::Companion, Protocol::Mrp]
        .into_iter()
        .filter(|&p| !tv.is_open(p))
}

/// IP address of the endpoints.
fn ip(ep: Endpoints) -> Option<IpAddr> {
    ep.companion.or(ep.airplay).map(|a| a.ip())
}

/// `ep` has an endpoint for each protocol that `tv` is missing. `true` when none is missing.
fn has_missing_endpoints(tv: &AppleTv, ep: Endpoints) -> bool {
    missing(tv).all(|p| match p {
        Protocol::Companion => ep.companion.is_some(),
        Protocol::Mrp => ep.airplay.is_some(),
        _ => true,
    })
}

/// Endpoints from a scan. While the device starts, it can list only some services. A service
/// that the scan did not find keeps its old endpoint if the IP address is the same.
fn merge_endpoints(old: Endpoints, found: Endpoints) -> Endpoints {
    if ip(found) != ip(old) {
        return found;
    }
    Endpoints::new(
        found.companion.or(old.companion),
        found.airplay.or(old.airplay),
    )
}

/// What is not available without `protocol`.
const fn lost_features(protocol: Protocol) -> &'static str {
    match protocol {
        Protocol::Companion => {
            "Companion: power state, apps, accounts and swipes are not available"
        }
        Protocol::Mrp => "MRP: volume, outputs, languages, chapters and Up Next are not available",
        _ => "",
    }
}

/// How long to wait for the MRP join.
#[derive(Clone, Copy)]
pub(super) enum JoinWait {
    /// Until the end of the join wait, see [`MRP_JOIN_WAIT`].
    Deadline,
    /// Until the join ends.
    Full,
}

/// Wait until a running connect has ended and then for the MRP join. The whole wait is at most
/// [`CONNECT_WAIT`].
pub(super) async fn connect_ended(wait: Option<ConnectWait>, join_wait: JoinWait) {
    let Some(ConnectWait {
        mut status,
        mut mrp_join,
    }) = wait
    else {
        return;
    };
    let ended = async {
        let _ = status.wait_for(|s| *s != DeviceStatus::Connecting).await;
        let Some(until) = *mrp_join.borrow_and_update() else {
            return;
        };
        let joined = mrp_join.wait_for(Option::is_none);
        match join_wait {
            JoinWait::Full => {
                let _ = joined.await;
            }
            JoinWait::Deadline => {
                let _ = tokio::time::timeout_at(until, joined).await;
            }
        }
    };
    let _ = tokio::time::timeout(CONNECT_WAIT, ended).await;
}

/// A random number in `0.0..1.0` for the delay of [`retry_policy`]. The standard library seeds each
/// `RandomState` anew.
fn jitter() -> f64 {
    let random = RandomState::new().build_hasher().finish();
    // The upper 53 bits: what a float holds exactly.
    (random >> 11) as f64 / (1_u64 << 53) as f64
}

/// The wait at `step` in [`MISSING_RETRY_STEPS`]. The last wait repeats.
fn missing_retry_wait(step: usize) -> Duration {
    MISSING_RETRY_STEPS[step.min(MISSING_RETRY_STEPS.len() - 1)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::actor::tests::{
        LONG, Run, RunCtx, Seen, Slot, Step, command, end_connect, idle_actor, idle_actor_with,
        local, new_address, step, take_seen, task,
    };
    use crate::device::{DeviceAddr, DeviceMsg};
    use crate::entities::EntityKind;
    use std::collections::VecDeque;
    use std::net::SocketAddr;

    /// What the network retry tests read: the status, the shown status, `want`, the number of
    /// connects started, and whether the reconnect timer and a connect run.
    type RetryState = (DeviceStatus, DeviceStatus, bool, u64, bool, bool);

    fn retry_state(act: &AppleTvActor) -> RetryState {
        (
            act.status,
            *act.status_tx.borrow(),
            act.want,
            act.connects,
            act.timers.reconnect.is_some(),
            act.timers.connect.is_some(),
        )
    }

    /// An actor in the wait for the next connect while the network is not ready, as after a
    /// connect that failed for that reason.
    async fn network_retry_wait(name: &str) -> DeviceAddr {
        let actor = idle_actor(name);
        let waits = actor
            .send(RunCtx(|act: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                act.want = true;
                act.set_status(DeviceStatus::Connecting);
                assert!(act.network_retry(ctx), "the retry window is open");
                (
                    act.waits_network_retry(),
                    act.running_connect().is_some(),
                    retry_state(act),
                )
            }))
            .await
            .unwrap();
        let connecting = DeviceStatus::Connecting;
        let state = (connecting, connecting, true, 0, true, false);
        assert_eq!(
            (true, true, state),
            waits,
            "a command waits for the connect"
        );
        actor
    }

    /// Handles `msg` in the wait for the network retry. Returns the state after it. The connect
    /// that it started is stopped at once, so the test does no IO.
    async fn in_network_retry_wait(name: &str, msg: DeviceMsg) -> RetryState {
        let actor = network_retry_wait(name).await;
        actor
            .send(RunCtx(move |act: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                act.dispatch(msg, ctx);
                let state = retry_state(act);
                act.close(ctx);
                state
            }))
            .await
            .unwrap()
    }

    /// In the wait for the next connect while the network is not ready, the status and the
    /// shown status are `Connecting`. A connect request, a command and a new address start
    /// the next connect at once. A disconnect ends the wait.
    #[tokio::test]
    async fn network_retry_wait_keeps_the_status_and_ends_at_a_message() {
        local(async {
            use DeviceStatus::{Connecting, Disconnected};
            let connect = (Connecting, Connecting, true, 1, false, true);
            assert_eq!(
                connect,
                in_network_retry_wait("retry-connect", DeviceMsg::Connect).await,
                "connect request"
            );
            let key = command(
                EntityKind::Remote,
                "send_cmd",
                serde_json::json!({ "command": "CURSOR_UP" }),
            );
            let (reply, mut answer) = tokio::sync::oneshot::channel();
            assert_eq!(
                connect,
                in_network_retry_wait("retry-command", DeviceMsg::Command(key, reply)).await,
                "command"
            );
            assert!(
                matches!(answer.try_recv(), Ok(Ok(()))),
                "the command waits for the connect"
            );
            assert_eq!(
                connect,
                in_network_retry_wait("retry-config", new_address()).await,
                "new address"
            );
            assert_eq!(
                (Disconnected, Disconnected, false, 0, false, false),
                in_network_retry_wait("retry-disconnect", DeviceMsg::Disconnect).await,
                "disconnect"
            );
        })
        .await;
    }

    /// The reconnect timer starts the next connect after [`NETWORK_RETRY_INTERVAL`].
    #[tokio::test(start_paused = true)]
    async fn network_retry_wait_ends_with_a_connect() {
        local(async {
            let actor = network_retry_wait("retry-timer").await;
            let state = || {
                actor.send(RunCtx(|act: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                    let state = retry_state(act);
                    if state.3 > 0 {
                        // Stops the connect of the timer. Its first poll can have sent a scan
                        // query.
                        act.close(ctx);
                    }
                    state
                }))
            };
            // Part of the time check: just before the end of `NETWORK_RETRY_INTERVAL`.
            tokio::time::sleep(NETWORK_RETRY_INTERVAL.saturating_sub(Duration::from_millis(1)))
                .await;
            assert_eq!(0, state().await.unwrap().3, "the wait runs");
            // Part of the time check: just after the end of `NETWORK_RETRY_INTERVAL`.
            tokio::time::sleep(Duration::from_millis(2)).await;
            let connecting = DeviceStatus::Connecting;
            assert_eq!(
                (connecting, connecting, true, 1, false, true),
                state().await.unwrap()
            );
        })
        .await;
    }

    #[tokio::test]
    async fn first_state_wait_stops_on_close_cancel_handle_and_restart() {
        local(async {
            let actor = idle_actor("first state");
            for (stop, what) in [
                (Step::Close, "close"),
                (Step::CancelTimers, "cancel_timers"),
                (Step::HandleTimers, "a new handle"),
                (Step::FirstStateWait, "a new wait"),
            ] {
                let flag = task(&actor, Slot::FirstState).await;
                let _ = step(&actor, stop).await;
                assert!(flag.load(Ordering::Relaxed), "{what} stops the wait");
            }
        })
        .await;
    }

    /// Only `close` stops a running connect and a running try of the missing protocols.
    #[tokio::test]
    async fn connect_and_missing_try_stop_only_on_close() {
        local(async {
            let actor = idle_actor("connect tasks");
            for slot in [Slot::Connect, Slot::MissingTry] {
                let flag = task(&actor, slot).await;
                let _ = step(&actor, Step::CancelTimers).await;
                assert!(!flag.load(Ordering::Relaxed), "cancel_timers keeps it");
                let _ = step(&actor, Step::HandleTimers).await;
                assert!(!flag.load(Ordering::Relaxed), "a new handle keeps it");
                let _ = step(&actor, Step::Close).await;
                assert!(flag.load(Ordering::Relaxed), "close stops it");
            }
            let kept = actor
                .send(Run(|a: &mut AppleTvActor| {
                    a.timers.connect.is_some() || a.timers.missing_try.is_some()
                }))
                .await
                .expect("send");
            assert!(!kept, "close clears the handles");
        })
        .await;
    }

    /// After a connect request while a connect runs, a failed connect starts the next one at
    /// once with a reset count. Without that request, the next connect waits.
    #[tokio::test]
    async fn connect_asked_during_a_connect_retries_at_once() {
        local(async {
            use DeviceStatus::{Connecting, Disconnected};
            // Status, connects started, attempts, reconnect timer, flag.
            for (asked, expected) in [
                (false, (Disconnected, 1, 4, true, false)),
                (true, (Connecting, 2, 0, false, false)),
            ] {
                let actor = idle_actor(&format!("retry-at-once-{asked}"));
                // One turn of the actor: the connect is stopped before its first poll, so the
                // test does no IO.
                let state = actor.send(RunCtx(move |act: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                    act.dispatch(DeviceMsg::Connect, ctx);
                    if asked {
                        act.dispatch(DeviceMsg::Connect, ctx);
                    }
                    act.retry.set_attempts(3);
                    end_connect(act, ctx);
                    act.connect_failed(Instant::now(), ctx);
                    let state = (
                        act.status,
                        act.connects,
                        act.retry.attempts(),
                        act.timers.reconnect.is_some(),
                        act.retry.at_once(),
                    );
                    act.close(ctx);
                    act.cancel_timers(ctx);
                    state
                }));
                assert_eq!(expected, state.await.expect("send"), "asked: {asked}");
            }
        })
        .await;
    }

    /// While a connect runs, a Remote request starts the count of failed attempts again, opens
    /// an ended fast retry window for a network that is not ready again and keeps a running one.
    /// A command changes neither, and does not make a failed connect start the next one at once.
    #[tokio::test]
    async fn connect_asked_during_a_connect_opens_an_ended_network_window() {
        local(async {
            let actor = idle_actor("retry-at-once-window");
            // One turn of the actor: the connect is stopped before its first poll, so the test
            // does no IO.
            let state = actor.send(RunCtx(|act: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                act.dispatch(DeviceMsg::Connect, ctx);
                act.retry.set_attempts(3);
                act.connect_for_command(ctx);
                let command = (act.retry.at_once(), act.retry.attempts());
                let now = Instant::now();
                let running = now + Duration::from_secs(10);
                act.retry.set_network_end(Some(running));
                act.dispatch(DeviceMsg::Connect, ctx);
                let kept = (
                    act.retry.network_end() == Some(running),
                    act.retry.attempts(),
                );
                act.retry.set_network_end(Some(now));
                act.dispatch(DeviceMsg::Connect, ctx);
                let ended = act.retry.network_end();
                act.close(ctx);
                act.cancel_timers(ctx);
                (command, kept, ended)
            }));
            assert_eq!(((false, 3), (true, 0), None), state.await.expect("send"));
        })
        .await;
    }

    /// A connect keeps its handle while it runs, and `close` clears it.
    #[tokio::test]
    async fn running_connect_keeps_its_handle_until_close() {
        local(async {
            let actor = idle_actor("connect-handle");
            let kept = || actor.send(Run(|a: &mut AppleTvActor| a.timers.connect.is_some()));
            actor.send(DeviceMsg::Connect).await.expect("send");
            assert!(kept().await.expect("send"), "connect runs");
            let _ = step(&actor, Step::Close).await;
            assert!(!kept().await.expect("send"), "close clears the handle");
        })
        .await;
    }

    /// `close`, a lost MRP and the end of the first state wait end `mrp_first`.
    #[tokio::test(start_paused = true)]
    async fn mrp_first_ends_on_close_mrp_loss_and_first_state_wait() {
        local(async {
            let actor = idle_actor("mrp-first");
            let set = || actor.send(Run(|act: &mut AppleTvActor| act.mrp_first = true));
            let get = || actor.send(Run(|act: &mut AppleTvActor| act.mrp_first));

            set().await.unwrap();
            let _ = step(&actor, Step::Close).await;
            assert!(!get().await.unwrap(), "close");

            set().await.unwrap();
            actor
                .send(Run(|act: &mut AppleTvActor| {
                    let _ = act.clear_protocol_state(Protocol::Mrp);
                }))
                .await
                .unwrap();
            assert!(!get().await.unwrap(), "MRP lost");

            set().await.unwrap();
            let _ = step(&actor, Step::FirstStateWait).await;
            // Part of the time check: before the end of `FIRST_STATE_WAIT`.
            tokio::time::sleep(FIRST_STATE_WAIT / 2).await;
            assert!(get().await.unwrap(), "the wait runs");
            // Part of the time check: after the end of `FIRST_STATE_WAIT`.
            tokio::time::sleep(FIRST_STATE_WAIT).await;
            assert!(!get().await.unwrap(), "the wait ended");
        })
        .await;
    }

    #[tokio::test]
    async fn first_state_done_ignores_old_generation() {
        local(async {
            let actor = idle_actor("first state done");
            let _flag = task(&actor, Slot::FirstState).await;
            let _ = step(&actor, Step::FirstStateDoneOld).await;
            let kept = actor
                .send(Run(|a: &mut AppleTvActor| a.timers.first_state.is_some()))
                .await
                .expect("send");
            assert!(kept, "an old wait does not touch the current one");
            let _ = step(&actor, Step::FirstStateDone).await;
            let kept = actor
                .send(Run(|a: &mut AppleTvActor| a.timers.first_state.is_some()))
                .await
                .expect("send");
            assert!(!kept, "the current wait clears its handle");
        })
        .await;
    }

    /// Without a connection, `want_again` starts no retry and keeps the retry timer.
    #[tokio::test]
    async fn want_again_keeps_the_retry_timer() {
        local(async {
            let actor = idle_actor("want-again");
            let retry = task(&actor, Slot::Missing).await;
            let _ = step(&actor, Step::WantAgain).await;
            let (want, running, timer) = actor
                .send(Run(|act: &mut AppleTvActor| {
                    (act.want, act.missing_running, act.timers.missing.is_some())
                }))
                .await
                .unwrap();
            assert!(want);
            assert!(!running, "no retry");
            assert!(timer && !retry.load(Ordering::Relaxed), "timer kept");
        })
        .await;
    }

    /// Only [`MAX_COMMAND_TIMEOUTS`] timeouts in [`COMMAND_TIMEOUT_WINDOW`] close the connection.
    #[tokio::test]
    async fn command_timeouts_reconnect_only_within_the_window() {
        local(async {
            let actor = idle_actor("command-timeouts");
            let count = async || {
                actor
                    .send(Run(|act: &mut AppleTvActor| act.command_timeouts.len()))
                    .await
                    .unwrap()
            };
            let _ = step(&actor, Step::CommandTimedOut).await;
            let _ = step(&actor, Step::CommandTimedOut).await;
            assert_eq!(2, count().await, "below the limit");
            // The oldest timeout is out of the window.
            actor
                .send(Run(|act: &mut AppleTvActor| {
                    let now = Instant::now();
                    let old = now
                        .checked_sub(COMMAND_TIMEOUT_WINDOW + Duration::from_secs(1))
                        .expect("time before the window");
                    act.command_timeouts = VecDeque::from([old, now]);
                }))
                .await
                .unwrap();
            let _ = step(&actor, Step::CommandTimedOut).await;
            assert_eq!(MAX_COMMAND_TIMEOUTS, count().await, "no reconnect");
            let generation = actor
                .send(Run(|act: &mut AppleTvActor| act.generation))
                .await
                .unwrap();
            let _ = step(&actor, Step::CommandTimedOut).await;
            let after = actor
                .send(Run(|act: &mut AppleTvActor| {
                    (act.command_timeouts.len(), act.generation)
                }))
                .await
                .unwrap();
            assert_eq!((0, generation + 1), after, "closed and cleared");
        })
        .await;
    }

    #[tokio::test]
    async fn stop_missing_ends_the_retries() {
        local(async {
            let actor = idle_actor("stop-missing");
            let retry = task(&actor, Slot::Missing).await;
            assert!(!retry.load(Ordering::Relaxed));
            assert!(
                !step(&actor, Step::StopMissing).await,
                "missing network end cleared"
            );
            assert!(retry.load(Ordering::Relaxed), "retry timer stopped");
        })
        .await;
    }

    #[test]
    fn jitter_is_a_sample_for_the_retry_policy() {
        let sample = jitter();
        assert!((0.0..1.0).contains(&sample), "{sample}");
    }

    /// What the loss tests read after the end.
    #[derive(Debug, PartialEq, Eq)]
    struct LossState {
        status: DeviceStatus,
        shown: DeviceStatus,
        want: bool,
        /// The entities show the connection.
        connected: bool,
        /// Connects started.
        connects: u64,
        attempts: u32,
        /// The reconnect timer runs.
        timer: bool,
        /// The events that the link got.
        seen: Vec<Seen>,
    }

    impl LossState {
        /// The state after a connect at once that still runs: the entities keep their state.
        fn at_once() -> Self {
            let connecting = DeviceStatus::Connecting;
            Self {
                status: connecting,
                shown: connecting,
                want: true,
                connected: true,
                connects: 1,
                attempts: 0,
                timer: false,
                seen: vec![Seen::Status(connecting, true)],
            }
        }
    }

    /// Runs `end` on a connected actor whose connection was up for `uptime`, and returns the
    /// state after it. A connect that it started is stopped at once, so the test does no IO.
    async fn after_loss(
        name: &str,
        want: bool,
        uptime: Duration,
        end: fn(&mut AppleTvActor, &mut Ctx<AppleTvActor>),
    ) -> LossState {
        let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();
        let actor = idle_actor_with(name, tx);
        actor
            .send(Run(move |act: &mut AppleTvActor| {
                act.want = want;
                act.s.connected = true;
                act.retry.set_attempts(3);
                act.set_status(DeviceStatus::Connected);
                act.connected_at = Instant::now().checked_sub(uptime);
            }))
            .await
            .unwrap();
        take_seen(&mut events);
        let mut state = actor
            .send(RunCtx(move |act: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                end(act, ctx);
                let state = LossState {
                    status: act.status,
                    shown: *act.status_tx.borrow(),
                    want: act.want,
                    connected: act.s.connected,
                    connects: act.connects,
                    attempts: act.retry.attempts(),
                    timer: act.timers.reconnect.is_some(),
                    seen: Vec::new(),
                };
                act.close(ctx);
                act.cancel_timers(ctx);
                state
            }))
            .await
            .unwrap();
        state.seen = take_seen(&mut events);
        state
    }

    /// A stable connection that is lost, and each reconnect for timeouts or a new configuration,
    /// connect again at once. The entities keep their state through that connect: the link gets
    /// only `Connecting`, which it does not show, and no changes.
    #[tokio::test]
    async fn reconnect_at_once_keeps_the_entity_state() {
        local(async {
            let stable = retry_policy().stable_after();
            assert_eq!(
                LossState::at_once(),
                after_loss(
                    "stable-loss",
                    true,
                    stable,
                    AppleTvActor::all_protocols_closed
                )
                .await,
                "stable loss"
            );
            assert_eq!(
                LossState::at_once(),
                after_loss("timeout-reconnect", true, Duration::ZERO, |act, ctx| {
                    act.command_timeouts.clear();
                    for _ in 0..MAX_COMMAND_TIMEOUTS {
                        act.command_timed_out(ctx);
                    }
                })
                .await,
                "timeouts"
            );
            assert_eq!(
                LossState::at_once(),
                after_loss("config-reconnect", true, Duration::ZERO, |act, ctx| {
                    act.reconnect_for_config(ctx);
                })
                .await,
                "new configuration"
            );
        })
        .await;
    }

    /// A new configuration connects at once also without a connection: from `AuthError`, and
    /// from `Disconnected` while the reconnect timer runs. The timer stops.
    #[tokio::test]
    async fn config_reconnect_without_a_connection_connects_at_once() {
        local(async {
            for from in [DeviceStatus::AuthError, DeviceStatus::Disconnected] {
                let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();
                let actor = idle_actor_with("config-no-connection", tx);
                actor
                    .send(RunCtx(move |act: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                        act.want = true;
                        act.set_status(from);
                        // A pairing error has no reconnect timer.
                        if from == DeviceStatus::Disconnected {
                            act.schedule_reconnect(Instant::now(), ctx);
                        }
                    }))
                    .await
                    .unwrap();
                take_seen(&mut events);
                let state = actor
                    .send(RunCtx(|act: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                        act.reconnect_for_config(ctx);
                        let state = (
                            act.status,
                            act.connects,
                            act.retry.attempts(),
                            act.timers.reconnect.is_some(),
                        );
                        act.close(ctx);
                        state
                    }))
                    .await
                    .unwrap();
                let connecting = DeviceStatus::Connecting;
                assert_eq!((connecting, 1, 0, false), state, "{from:?}");
                assert_eq!(
                    vec![Seen::Status(connecting, true)],
                    take_seen(&mut events),
                    "{from:?}"
                );
            }
        })
        .await;
    }

    /// A standby found with its end while the next connect waits, as after a lost connection:
    /// the connect starts at once, before the reconnect timer ends, and the timer stops.
    #[tokio::test]
    async fn standby_end_ends_a_reconnect_wait() {
        local(async {
            let actor = idle_actor("standby-end-reconnect-wait");
            let state = actor
                .send(RunCtx(|act: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                    act.want = true;
                    act.set_status(DeviceStatus::Disconnected);
                    act.schedule_reconnect(Instant::now(), ctx);
                    let before = (act.connects, act.timers.reconnect.is_some());
                    act.dispatch(DeviceMsg::StandbyEnded, ctx);
                    let after = (
                        act.status,
                        act.connects,
                        act.timers.reconnect.is_some(),
                        act.timers.connect.is_some(),
                    );
                    // Stops the connect, so the test does no IO.
                    act.close(ctx);
                    (before, after)
                }))
                .await
                .unwrap();
            let connecting = DeviceStatus::Connecting;
            assert_eq!(((0, true), (connecting, 1, false, true)), state);
        })
        .await;
    }

    /// After a network error, the retry of the connect at once waits with the status
    /// `Connecting`, so the entities keep their state.
    #[tokio::test]
    async fn network_retry_after_stable_loss_keeps_the_entity_state() {
        local(async {
            let stable = retry_policy().stable_after();
            let state = after_loss("stable-loss-network", true, stable, |act, ctx| {
                act.all_protocols_closed(ctx);
                end_connect(act, ctx);
                assert!(act.network_retry(ctx), "the retry window is open");
            })
            .await;
            let expected = LossState {
                timer: true,
                ..LossState::at_once()
            };
            assert_eq!(expected, state);
        })
        .await;
    }

    /// A loss in the wait of a `Disconnect`, stable or not, is that disconnect, and a `Disconnect`
    /// during the connect at once ends it. The entities keep their state in all of them.
    #[tokio::test]
    async fn disconnect_and_stable_loss_keep_the_entity_state() {
        local(async {
            use DeviceStatus::{Connecting, Disconnected};
            let stable = retry_policy().stable_after();
            let disconnected = LossState {
                status: Disconnected,
                shown: Disconnected,
                want: false,
                connected: true,
                connects: 0,
                attempts: 3,
                timer: false,
                seen: vec![Seen::Status(Disconnected, false)],
            };
            assert_eq!(
                disconnected,
                after_loss(
                    "loss-in-wait",
                    false,
                    stable,
                    AppleTvActor::all_protocols_closed
                )
                .await,
                "loss in the disconnect wait"
            );
            let short = stable.saturating_sub(Duration::from_secs(1));
            assert_eq!(
                disconnected,
                after_loss(
                    "unstable-loss-in-wait",
                    false,
                    short,
                    AppleTvActor::all_protocols_closed
                )
                .await,
                "unstable loss in the disconnect wait"
            );
            assert_eq!(
                LossState {
                    connects: 1,
                    attempts: 0,
                    seen: vec![
                        Seen::Status(Connecting, true),
                        Seen::Status(Disconnected, false)
                    ],
                    ..disconnected
                },
                after_loss("disconnect-in-connect", true, stable, |act, ctx| {
                    act.all_protocols_closed(ctx);
                    act.dispatch(DeviceMsg::Disconnect, ctx);
                })
                .await,
                "disconnect during the connect at once"
            );
        })
        .await;
    }

    /// A connection that is lost before it was stable counts as a failed attempt: the entities
    /// become unavailable, and the next connect waits for the reconnect timer.
    #[tokio::test]
    async fn unstable_loss_waits_and_shows_unavailable() {
        local(async {
            let disconnected = DeviceStatus::Disconnected;
            let short = retry_policy()
                .stable_after()
                .saturating_sub(Duration::from_secs(1));
            assert_eq!(
                LossState {
                    status: disconnected,
                    shown: disconnected,
                    want: true,
                    connected: false,
                    connects: 0,
                    attempts: 4,
                    timer: true,
                    seen: vec![Seen::Status(disconnected, true), Seen::Changes],
                },
                after_loss(
                    "unstable-loss",
                    true,
                    short,
                    AppleTvActor::all_protocols_closed
                )
                .await
            );
        })
        .await;
    }

    /// A connect at once that fails makes the entities unavailable: a failed connect starts the
    /// reconnect timer, and a pairing error ends in `AuthError`.
    #[tokio::test]
    async fn failed_reconnect_after_stable_loss_shows_unavailable() {
        local(async {
            use DeviceStatus::{AuthError, Connecting, Disconnected};
            let stable = retry_policy().stable_after();
            let failed = LossState {
                status: Disconnected,
                shown: Disconnected,
                want: true,
                connected: false,
                connects: 1,
                attempts: 1,
                timer: true,
                seen: vec![
                    Seen::Status(Connecting, true),
                    Seen::Status(Disconnected, true),
                    Seen::Changes,
                ],
            };
            assert_eq!(
                failed,
                after_loss("stable-loss-fails", true, stable, |act, ctx| {
                    act.all_protocols_closed(ctx);
                    end_connect(act, ctx);
                    act.connect_failed(Instant::now(), ctx);
                })
                .await,
                "connect failed"
            );
            let mut seen = failed.seen.clone();
            seen.push(Seen::Status(AuthError, true));
            assert_eq!(
                LossState {
                    status: AuthError,
                    shown: AuthError,
                    attempts: 0,
                    timer: false,
                    seen,
                    ..failed
                },
                after_loss("stable-loss-pairing", true, stable, |act, ctx| {
                    act.all_protocols_closed(ctx);
                    end_connect(act, ctx);
                    act.pairing_failed(true, ctx);
                })
                .await,
                "pairing error"
            );
        })
        .await;
    }

    #[test]
    fn missing_retry_waits_grow_to_30_s() {
        let waits: Vec<u64> = (0..7).map(|i| missing_retry_wait(i).as_secs()).collect();
        assert_eq!(vec![1, 2, 5, 10, 30, 30, 30], waits);
        assert_eq!(Duration::from_secs(30), missing_retry_wait(usize::MAX));
    }

    #[tokio::test(start_paused = true)]
    async fn running_missing_try_keeps_the_retry_step() {
        local(async {
            let actor = idle_actor("missing-step");
            let missing_step = || actor.send(Run(|act: &mut AppleTvActor| act.missing_step));
            actor
                .send(Run(|act: &mut AppleTvActor| {
                    act.want = true;
                    act.missing_running = true;
                }))
                .await
                .unwrap();
            actor.send(Step::ScheduleMissing).await.unwrap();
            // Part of the time check: the first tick at 1 s comes while the try runs.
            tokio::time::sleep(Duration::from_millis(1500)).await;
            assert_eq!(0, missing_step().await.unwrap(), "try still runs");
            actor
                .send(Run(|act: &mut AppleTvActor| act.missing_running = false))
                .await
                .unwrap();
            // The tick at 2 s uses up step 0. The next wait is 2 s.
            // Part of the time check: 2.5 s, after the tick at 2 s.
            tokio::time::sleep(Duration::from_secs(1)).await;
            assert_eq!(1, missing_step().await.unwrap());
            // Part of the time check: 3.5 s, before the tick at 4 s.
            tokio::time::sleep(Duration::from_secs(1)).await;
            assert_eq!(1, missing_step().await.unwrap());
            // Part of the time check: 4.5 s, after the tick at 4 s.
            tokio::time::sleep(Duration::from_secs(1)).await;
            assert_eq!(2, missing_step().await.unwrap());
        })
        .await;
    }

    #[tokio::test]
    async fn new_missing_retries_start_at_the_first_step() {
        local(async {
            let actor = idle_actor("missing-restart");
            let old_timer = task(&actor, Slot::Missing).await;
            actor
                .send(Run(|act: &mut AppleTvActor| act.missing_step = 4))
                .await
                .unwrap();
            actor.send(Step::StartMissing).await.unwrap();
            let step = actor.send(Run(|act: &mut AppleTvActor| {
                (act.missing_step, act.timers.missing.is_some())
            }));
            assert_eq!((0, true), step.await.unwrap());
            assert!(old_timer.load(Ordering::Relaxed), "old timer stopped");
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn missing_tick_in_the_disconnect_wait_keeps_the_retry_step() {
        local(async {
            let actor = idle_actor("missing-step-wait");
            actor.send(Step::ScheduleMissing).await.unwrap();
            // Part of the time check: the first tick at 1 s comes in the disconnect wait.
            tokio::time::sleep(Duration::from_millis(1500)).await;
            let step = actor.send(Run(|act: &mut AppleTvActor| act.missing_step));
            assert_eq!(0, step.await.unwrap(), "no step used without want");
            actor
                .send(Run(|act: &mut AppleTvActor| act.want = true))
                .await
                .unwrap();
            // Part of the time check: 2.5 s, after the tick at 2 s.
            tokio::time::sleep(Duration::from_secs(1)).await;
            let step = actor.send(Run(|act: &mut AppleTvActor| act.missing_step));
            assert_eq!(1, step.await.unwrap());
        })
        .await;
    }

    type ConnectOutcome = Result<&'static str, &'static str>;

    /// MRP connect that notes its start and returns `result`.
    fn mrp(
        started: &std::cell::Cell<bool>,
        result: ConnectOutcome,
    ) -> impl FnOnce() -> std::future::Ready<ConnectOutcome> + '_ {
        move || {
            started.set(true);
            std::future::ready(result)
        }
    }

    #[tokio::test]
    async fn companion_first_without_mrp() {
        let started = std::cell::Cell::new(false);
        let r = companion_first(async { Ok("c") }, mrp(&started, Ok("m")), LONG, |_| true).await;
        assert_eq!(r, (Ok(("c", true)), None));
        assert!(!started.get(), "Companion connected: MRP is joined later");

        let r = companion_first(async { Err("net") }, mrp(&started, Ok("m")), LONG, |_| {
            false
        })
        .await;
        assert_eq!(r, (Err("net"), None));
        assert!(!started.get(), "MRP fails the same way");
    }

    #[tokio::test]
    async fn companion_error_tries_mrp() {
        let started = std::cell::Cell::new(false);
        let r = companion_first(async { Err("c") }, mrp(&started, Ok("m")), LONG, |_| true).await;
        assert_eq!(r, (Ok(("m", false)), None));
        assert!(started.get());
        started.set(false);
        let r = companion_first(async { Err("c") }, mrp(&started, Err("m")), LONG, |_| true).await;
        assert_eq!(r, (Err("c"), None), "the Companion error comes first");
        assert!(started.get());
    }

    #[tokio::test(start_paused = true)]
    async fn slow_companion_runs_with_mrp() {
        use tokio::sync::oneshot;
        let head = Duration::from_millis(1);
        // Companion ends only after MRP started.
        let (tx, rx) = oneshot::channel::<ConnectOutcome>();
        let mrp = move || {
            let _ = tx.send(Ok("c"));
            std::future::pending::<ConnectOutcome>()
        };
        let r = companion_first(async { rx.await.unwrap() }, mrp, head, |_| true).await;
        assert_eq!(r, (Ok(("c", true)), None), "Companion wins, MRP is stopped");

        // MRP ends first: Companion still wins, and the MRP handle is returned too.
        let (tx, rx) = oneshot::channel::<ConnectOutcome>();
        let mrp = move || async move {
            let _ = tx.send(Ok("c"));
            Ok("m")
        };
        let r = companion_first(async { rx.await.unwrap() }, mrp, head, |_| true).await;
        assert_eq!(r, (Ok(("c", true)), Some("m")));

        // Companion fails after MRP connected.
        let (tx, rx) = oneshot::channel::<ConnectOutcome>();
        let mrp = move || async move {
            let _ = tx.send(Err("c"));
            Ok("m")
        };
        let r = companion_first(async { rx.await.unwrap() }, mrp, head, |_| true).await;
        assert_eq!(r, (Ok(("m", false)), None));

        // MRP connected first: it is used also after a Companion error that MRP would have too.
        let (tx, rx) = oneshot::channel::<ConnectOutcome>();
        let mrp = move || async move {
            let _ = tx.send(Err("net"));
            Ok("m")
        };
        let r = companion_first(async { rx.await.unwrap() }, mrp, head, |_| false).await;
        assert_eq!(r, (Ok(("m", false)), None));

        // Companion fails first: MRP is waited for.
        let (tx, rx) = oneshot::channel::<ConnectOutcome>();
        let (mtx, mrx) = oneshot::channel::<ConnectOutcome>();
        let mrp = move || {
            let _ = tx.send(Err("c"));
            async move {
                tokio::task::yield_now().await;
                let _ = mtx.send(Ok("m"));
                Ok("m")
            }
        };
        let r = companion_first(async { rx.await.unwrap() }, mrp, head, |_| true).await;
        assert_eq!(r, (Ok(("m", false)), None));
        assert_eq!(mrx.await, Ok(Ok("m")));

        // Companion fails with an error that MRP has too: MRP is stopped.
        let (tx, rx) = oneshot::channel::<ConnectOutcome>();
        let mrp = move || {
            let _ = tx.send(Err("net"));
            std::future::pending::<ConnectOutcome>()
        };
        let r = companion_first(async { rx.await.unwrap() }, mrp, head, |_| false).await;
        assert_eq!(r, (Err("net"), None));
    }

    #[test]
    fn ip_prefers_companion() {
        let addr = |s: &str| Some(s.parse::<SocketAddr>().unwrap());
        let ep = Endpoints::new(addr("192.0.2.2:49153"), addr("192.0.2.3:7000"));
        assert_eq!(ip(ep), Some("192.0.2.2".parse().unwrap()));
        let ep = Endpoints::new(None, ep.airplay);
        assert_eq!(ip(ep), Some("192.0.2.3".parse().unwrap()));
        assert_eq!(ip(Endpoints::default()), None);
    }

    #[test]
    fn merge_endpoints_keeps_missing_service() {
        let addr = |s: &str| Some(s.parse::<SocketAddr>().unwrap());
        let old = Endpoints::new(addr("192.0.2.2:49153"), addr("192.0.2.2:7000"));
        // Companion moved to a new port.
        let found = Endpoints::new(addr("192.0.2.2:49160"), addr("192.0.2.2:7000"));
        assert_eq!(merge_endpoints(old, found), found);
        // Companion is not listed yet: keep the old port.
        let found = Endpoints::new(None, addr("192.0.2.2:7000"));
        assert_eq!(merge_endpoints(old, found), old);
        // New IP address: old ports are not valid there.
        let found = Endpoints::new(None, addr("192.0.2.3:7000"));
        assert_eq!(merge_endpoints(old, found), found);
        // Nothing found before.
        assert_eq!(merge_endpoints(Endpoints::default(), found), found);
    }

    #[tokio::test(start_paused = true)]
    async fn command_waits_for_mrp_join() {
        let status = watch::Sender::new(DeviceStatus::Connecting);
        let join = watch::Sender::new(None);
        let wait = || {
            Some(ConnectWait {
                status: status.subscribe(),
                mrp_join: join.subscribe(),
            })
        };
        let spawn = |join_wait| tokio::spawn(connect_ended(wait(), join_wait));
        // Lets the spawned waiter run without moving the paused time.
        let settle = || async {
            for _ in 0..4 {
                tokio::task::yield_now().await;
            }
        };

        let task = spawn(JoinWait::Deadline);
        settle().await;
        assert!(!task.is_finished(), "connect runs");
        status.send_replace(DeviceStatus::Connected);
        settle().await;
        assert!(task.is_finished(), "connected with both protocols");

        // Own limit: the deadline of the MRP join does not come in the test.
        join.send_replace(Some(Instant::now() + LONG));
        let task = spawn(JoinWait::Deadline);
        settle().await;
        assert!(!task.is_finished(), "MRP join runs");
        join.send_replace(None);
        settle().await;
        assert!(task.is_finished(), "MRP joined");

        // A stalled join holds commands until one end time, not a full wait per command.
        // Own limit: the end time of the join that the test checks.
        let until = Instant::now() + MRP_JOIN_WAIT;
        join.send_replace(Some(until));
        let first = spawn(JoinWait::Deadline);
        // Part of the time check: the second command comes in the wait of the first one.
        tokio::time::sleep(MRP_JOIN_WAIT / 2).await;
        let second = spawn(JoinWait::Deadline);
        settle().await;
        assert!(!first.is_finished() && !second.is_finished());
        // Part of the time check: the end time of the join.
        tokio::time::sleep_until(until).await;
        settle().await;
        assert!(first.is_finished() && second.is_finished(), "same end time");

        // Siri over MRP waits for the end of the join, past the end time.
        let full = spawn(JoinWait::Full);
        // Part of the time check: past the end time of the join.
        tokio::time::sleep(MRP_JOIN_WAIT).await;
        settle().await;
        assert!(!full.is_finished(), "Siri over MRP waits for the join");
        join.send_replace(None);
        settle().await;
        assert!(full.is_finished(), "join ended");

        // A join that does not end holds Siri over MRP at most `CONNECT_WAIT`.
        join.send_replace(Some(Instant::now()));
        let full = spawn(JoinWait::Full);
        // Part of the time check: just before the end of `CONNECT_WAIT`.
        tokio::time::sleep(CONNECT_WAIT.saturating_sub(Duration::from_millis(1))).await;
        settle().await;
        assert!(!full.is_finished());
        // Part of the time check: the end of `CONNECT_WAIT`.
        tokio::time::sleep(Duration::from_millis(1)).await;
        settle().await;
        assert!(full.is_finished(), "capped by CONNECT_WAIT");
        join.send_replace(None);

        let none = tokio::spawn(connect_ended(None, JoinWait::Full));
        settle().await;
        assert!(none.is_finished(), "nothing to wait for");
    }
}
