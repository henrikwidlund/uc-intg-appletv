// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Actor for one Apple TV: connection, state updates and commands.

// The actor runs as a local task and holds values that are not `Send`.
#![allow(clippy::future_not_send)]

mod artwork;
mod connect;
mod ctx;
mod holds;
mod playing;
mod reconnect;
mod run;
mod siri;
#[cfg(test)]
pub(super) mod tests;

use crate::config_store::DeviceConfig;
use crate::device::commands::Seek;
use crate::device::state::{AppInfo, Dirty, ItemArtwork, Power, Snapshot};
use crate::device::{
    ActorStart, DeviceContext, DeviceEvent, DeviceMsg, DeviceStatus, EventSink, browse, discovery,
    now,
};
use crate::entities::{self, EntityKind};
use artwork::ArtworkFetchState;
use connect::Link;
pub(crate) use ctx::Ctx;
use ctx::SpawnHandle;
use futures::Stream;
use holds::{HoldBook, HoldExit};
use log::{debug, info};
use playing::HomeClear;
use ratv::companion::{AttentionState, Event};
use ratv::mrp::{NowPlaying, Volume};
use ratv::{AppleTv, Endpoints, Protocol};
use reconnect::Reconnect;
use run::Stops;
use serde::{Deserialize, Serialize};
use siri::{SiriFlags, SiriSession, siri_available};
use std::collections::VecDeque;
use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;
use tracing::Instrument;
use ucr_integration::artwork::ArtworkStore;

/// Waits between tries to connect a missing protocol. The last wait repeats. Each try uses the
/// known endpoints first. The device can change the port of a service when it restarts, so a
/// refused connect or a missing endpoint scans for the new one.
const MISSING_RETRY_STEPS: [Duration; 5] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
    Duration::from_secs(30),
];
/// A disconnect waits at most this long for a command that is running.
const DISCONNECT_WAIT: Duration = Duration::from_secs(2);
/// A command is dropped when it waited longer than this for the connect or for the command
/// before it. The user does not expect it anymore.
const COMMAND_MAX_WAIT: Duration = Duration::from_secs(10);
/// The most commands that can wait for the connect or for the command before them. A further
/// command is dropped, so the Apple TV does not get many old presses later. Its answer is OK, and
/// its warning is in the log. The end of a fast forward or rewind hold is never refused: it can
/// wait beyond this.
const MAX_WAITING_CMDS: usize = 8;
/// Wait before a command that was not sent is sent again, so that the actor has seen the closed
/// connection first.
const SEND_AGAIN_DELAY: Duration = Duration::from_millis(200);
/// Longest wait for a running connect before a command runs. Also limits the wait for the MRP
/// join.
const CONNECT_WAIT: Duration = COMMAND_MAX_WAIT;
/// A connect step without answer in this time is started again once.
///
/// After wake-up, the Wi-Fi link of the Remote can go down for a short time during the connect.
/// Lost packets then wait for the TCP resend (1 s or more). A connect step takes much less.
const STALL_TIMEOUT: Duration = Duration::from_millis(500);
/// Longest wait of a command for MRP after a connect with Companion only. Siri over MRP waits for
/// the end of the join, see [`JoinWait::Full`].
///
/// [`JoinWait::Full`]: connect::JoinWait::Full
const MRP_JOIN_WAIT: Duration = STALL_TIMEOUT;
/// Timeouts of commands and state reads in [`COMMAND_TIMEOUT_WINDOW`] after which the connection
/// is made again.
const MAX_COMMAND_TIMEOUTS: usize = 3;
const COMMAND_TIMEOUT_WINDOW: Duration = Duration::from_secs(60);
/// Text for a command or Siri session while the pairing is not valid.
const PAIRING_INVALID: &str = "Pairing is not valid, pair the Apple TV again";

/// Lists that are kept between restarts. A missing list is empty.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceCache {
    apps: Vec<AppInfo>,
    airplay_devices: Vec<(String, String)>,
}

/// A watch channel has a new value.
#[derive(Debug, Clone, Copy)]
enum WatchChanged {
    NowPlaying(u64),
    Volume(u64),
}

/// Why the connection closes, see [`AppleTvActor::close_for`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CloseKind {
    /// Each close but the one below. The kept hold ends at [`HoldExit::Close`].
    Plain,
    /// A connect failed, and the driver connects again at once, because a Remote asked for the
    /// device while it ran. The kept hold ends at [`HoldExit::ConnectRetry`].
    ConnectRetry,
}

/// Companion event, or `None` if events were lost.
#[derive(Debug)]
struct CompanionEvent {
    /// Value of [`AppleTvActor::companion_gen`] when the stream started.
    companion_gen: u64,
    event: Option<Event>,
}

#[derive(Default)]
struct Timers {
    reconnect: Option<SpawnHandle>,
    poll: Option<SpawnHandle>,
    chapter: Option<SpawnHandle>,
    /// Next try to connect a missing protocol.
    missing: Option<SpawnHandle>,
    /// Waits until one of the open protocols closes.
    closed: Option<SpawnHandle>,
    /// Waits until ratv knows now playing.
    first_state: Option<SpawnHandle>,
    screen: Option<SpawnHandle>,
    /// Running AirPlay scan.
    scan: Option<SpawnHandle>,
    /// Streams of now playing, volume and Companion events.
    now_playing: Option<SpawnHandle>,
    volume: Option<SpawnHandle>,
    companion: Option<SpawnHandle>,
    /// Running connect. Only [`AppleTvActor::close_for`] stops it.
    connect: Option<SpawnHandle>,
    /// Running try to connect a missing protocol. Only [`AppleTvActor::close_for`] stops it.
    missing_try: Option<SpawnHandle>,
}

/// Names a field of [`Timers`].
#[derive(Clone, Copy, PartialEq, Eq)]
enum Timer {
    Reconnect,
    Poll,
    Chapter,
    Missing,
    Closed,
    FirstState,
    Screen,
    Scan,
    NowPlaying,
    Volume,
    Companion,
    Connect,
    MissingTry,
}

impl Timers {
    /// Cancel all timers, streams and tasks except those in `keep`.
    fn cancel_except(&mut self, ctx: &mut Ctx<AppleTvActor>, keep: &[Timer]) {
        // No `..`: a new timer field must be added here, with its name in `Timer`.
        let Self {
            reconnect,
            poll,
            chapter,
            missing,
            closed,
            first_state,
            screen,
            scan,
            now_playing,
            volume,
            companion,
            connect,
            missing_try,
        } = self;
        let all = [
            (Timer::Reconnect, reconnect),
            (Timer::Poll, poll),
            (Timer::Chapter, chapter),
            (Timer::Missing, missing),
            (Timer::Closed, closed),
            (Timer::FirstState, first_state),
            (Timer::Screen, screen),
            (Timer::Scan, scan),
            (Timer::NowPlaying, now_playing),
            (Timer::Volume, volume),
            (Timer::Companion, companion),
            (Timer::Connect, connect),
            (Timer::MissingTry, missing_try),
        ];
        for (timer, slot) in all {
            if !keep.contains(&timer)
                && let Some(handle) = slot.take()
            {
                ctx.cancel(handle);
            }
        }
    }
}

/// Runs a future inside a new device log span. ratv puts its connection spans inside it.
trait IntoSpan: Future + Sized {
    fn into_span(self, act: &AppleTvActor) -> tracing::instrument::Instrumented<Self> {
        self.instrument(device_span(&act.cfg.name))
    }
}

impl<F: Future> IntoSpan for F {}

/// Log span of one Apple TV. Debug level: it costs very little while debug logs are off. Make a
/// new one for each piece of work, so that it follows the log level.
fn device_span(name: &str) -> tracing::Span {
    tracing::debug_span!("device", name)
}

/// Keep `new` in `slot` and stop the stream that was there.
fn replace_handle(ctx: &mut Ctx<AppleTvActor>, slot: &mut Option<SpawnHandle>, new: SpawnHandle) {
    if let Some(old) = slot.replace(new) {
        ctx.cancel(old);
    }
}

#[allow(clippy::struct_excessive_bools)]
pub struct AppleTvActor {
    cfg: DeviceConfig,
    /// Incremented by each [`DeviceMsg::UpdateConfig`]. Device values that a connect or scan
    /// from before found are not stored.
    cfg_version: u64,
    key: Arc<str>,
    ctx: Arc<DeviceContext>,
    /// To the link of the device: changes and status. To the device manager: configurations to
    /// save.
    sink: EventSink,
    tv: Option<AppleTv>,
    s: Snapshot,
    /// The shown status, set with [`Self::set_status`]. It stays `Connecting` between the quick
    /// connects while the network is not ready, see [`Self::waits_network_retry`].
    status: DeviceStatus,
    /// Sends each status change. Commands wait on it while a connect runs.
    status_tx: watch::Sender<DeviceStatus>,
    /// The device rejected the credentials in the last connect that failed with a pairing
    /// error. `false` when another device had the address. Used only with
    /// [`DeviceStatus::AuthError`].
    rejected: bool,
    /// A Remote or a command wants a connection. False while `Connected` only in the wait
    /// of a [`DeviceMsg::Disconnect`].
    want: bool,
    /// The `wanted` value of the last [`DeviceEvent::Status`].
    shown_want: bool,
    /// Delete the cache file in [`Self::stopped`]. Set by [`DeviceMsg::Stop`].
    remove_cache: bool,
    /// Dropped when the actor has stopped and the send of its lost ends at the stop has ended,
    /// see [`DeviceMsg::Stop`]. Set by that message.
    stop_done: Option<oneshot::Sender<Infallible>>,
    /// The count of failed attempts, the connect at once after a Remote request during a
    /// connect, and the fast retries while the network is not ready.
    retry: Reconnect,
    /// Number of connects started.
    #[cfg(test)]
    connects: u64,
    /// Start of the connection: set at a connect, kept when a missing protocol connects. Gives
    /// the uptime for the stable check and the first state wait.
    connected_at: Option<Instant>,
    /// Incremented on each connect and disconnect. Results of older connections are ignored.
    generation: u64,
    /// Incremented by each [`DeviceMsg::Disconnect`] when it comes, and by each reconnect for a
    /// new configuration. Read by commands: a command from before is not sent, unless it runs
    /// (see `run::Start::running`), so a press from before a standby does not run after the
    /// wake. Also read by the wait of a `Disconnect`, to find a later `Disconnect`. A
    /// [`DeviceMsg::StandbyEnded`] does not increment it: the press that woke the Remote can
    /// wait from before it.
    disconnects: Arc<AtomicU64>,
    /// Incremented when [`Self::disconnect`] runs and by each reconnect for a new configuration.
    /// Not by a `Disconnect` whose wait a `Connect` ends: that connection stays. A
    /// [`DeviceMsg::StandbyEnded`] does not increment it: it closes nothing. Read by Siri: a voice
    /// start from before that has not started Siri does not start it. Shared with the Siri session
    /// futures.
    closes: Arc<AtomicU64>,
    /// Set when the address, pairing or device ids change during the wait of a
    /// [`DeviceMsg::Disconnect`].
    /// A connect or command in the wait then connects again with them.
    stale_config: bool,
    /// Incremented when Companion connects or closes. Results of older Companion requests are
    /// ignored. A handle from `connect_missing` that keeps Companion keeps this value. An input
    /// of the rule for held lost ends: a write while connected goes through
    /// `run::AppleTvActor::with_wake_rule`. The writes at a connect and at a close do not: the
    /// connect sends the lost ends itself, and a close has no handle to send them on.
    companion_gen: u64,
    /// Incremented when MRP connects or closes. The result of an artwork fetch from before is
    /// not used: the image is fetched again, see [`ArtworkFetchState`].
    /// A handle from `connect_missing` that keeps MRP keeps this value.
    mrp_gen: u64,
    /// Set while MRP connects after a connect with Companion only. Holds the end of the
    /// command wait for it, see [`MRP_JOIN_WAIT`].
    mrp_join: watch::Sender<Option<Instant>>,
    /// MRP is open in the handle and its first now playing value is not used yet. Until then the
    /// channel holds Companion data at most. Ends with [`Self::waits_first_mrp`], after the first
    /// state wait, or when MRP closes.
    mrp_first: bool,
    /// The fetch of the image of the current item over MRP.
    artwork_state: ArtworkFetchState,
    np: Option<watch::Receiver<NowPlaying>>,
    volume: Option<watch::Receiver<Volume>>,
    seek: Option<Seek>,
    /// The kept hold, the hold ids, the lost ends and the count of the commands that wait. A
    /// new command is refused at [`MAX_WAITING_CMDS`] waiting commands.
    holds: HoldBook,
    siri: Option<SiriSession>,
    /// Flags of each Siri session whose future runs, also after the actor let go of it. A
    /// [`DeviceMsg::VoiceAbort`] finds its session here, and the end of listening on the Apple
    /// TV is told to each of them.
    siri_running: Vec<Arc<SiriFlags>>,
    /// Held while a Siri session exists on the device.
    siri_lock: Arc<tokio::sync::Mutex<()>>,
    /// Commands run one after the other.
    cmd_lock: Arc<tokio::sync::Mutex<()>>,
    /// The two stop counts, see [`Stops`]. A change of [`Stops::all`] (`Self::stop_runs`) stops
    /// the long remote runs that run or wait, and the repeat or the held key of the run of a
    /// hold. A change of [`Stops::sends`] (`Self::stop_sends`) stops only those that started
    /// before it.
    stop: watch::Sender<Stops>,
    timers: Timers,
    apps_fetched: Option<Instant>,
    outputs_scanned: Option<Instant>,
    /// Last sent current chapter.
    chapter: Option<usize>,
    /// Incremented on each artwork update. Results of older fetches and loads are ignored.
    artwork_seq: u64,
    /// The Home Screen shows: now playing is cleared.
    home: Option<HomeClear>,
    /// A now playing update came while the clear was new. It is read again later.
    home_dropped: bool,
    /// `companion_gen` of the connection that reported the Apple TV asleep. `None` if the last
    /// known state is not asleep.
    asleep_gen: Option<u64>,
    /// Last attention state with the `companion_gen` of the connection that reported it. An
    /// input of the rule for held lost ends: each write goes through
    /// `run::AppleTvActor::with_wake_rule`.
    attention: Option<(u64, AttentionState)>,
    /// `companion_gen` of the Companion connection whose power state is being read: ratv did
    /// not know it, and the request has no answer yet. Ends with the answer or an attention
    /// event, with the last failed try, with a read that finds no open Companion, and with a
    /// new Companion connection. See `holds::PowerRead`. An input of the rule for held lost
    /// ends: each write goes through `run::AppleTvActor::with_wake_rule`.
    power_pending: Option<u64>,
    /// [`Self::generation`] at the start of the running [`Self::refresh`]. `None` if none runs.
    refreshing: Option<u64>,
    /// When the chapter timer fires.
    chapter_due: Option<Instant>,
    /// Time of the last app launch through the driver.
    launched_at: Option<Instant>,
    /// The artwork store of this device: the scope of its key.
    art: ArtworkStore,
    item_art: ItemArtwork,
    /// Endpoints of the last successful connect, or of the last scan while a protocol is missing.
    /// Tried before discovery on reconnect.
    endpoints: Option<Endpoints>,
    /// A try to connect a missing protocol runs.
    missing_running: bool,
    /// Index of the next wait in [`MISSING_RETRY_STEPS`].
    missing_step: usize,
    /// End of the fast retries of a missing protocol while the network is not ready.
    missing_network_end: Option<Instant>,
    /// Mute and power set by the last commands. Used for toggles until the device reports them.
    expected_mute: Option<bool>,
    expected_power: Option<Power>,
    /// Times of the last timeouts of commands and state reads.
    command_timeouts: VecDeque<Instant>,
}

impl AppleTvActor {
    /// An actor for the values in `start`.
    pub fn new(start: ActorStart) -> Self {
        let ActorStart {
            key,
            cfg,
            cache,
            ctx,
            sink,
        } = start;
        let mut s = Snapshot {
            name: cfg.name.clone(),
            global_volume: cfg.global_volume,
            ..Snapshot::default()
        };
        s.set_apps(cache.apps);
        s.set_airplay_devices(cache.airplay_devices);
        let art = ctx.artwork.scoped(&*key);
        Self {
            key,
            cfg,
            cfg_version: 0,
            ctx,
            sink,
            tv: None,
            s,
            status: DeviceStatus::Disconnected,
            status_tx: watch::Sender::new(DeviceStatus::Disconnected),
            rejected: false,
            want: false,
            shown_want: false,
            remove_cache: false,
            stop_done: None,
            retry: Reconnect::default(),
            #[cfg(test)]
            connects: 0,
            connected_at: None,
            generation: 0,
            disconnects: Arc::default(),
            closes: Arc::default(),
            stale_config: false,
            companion_gen: 0,
            mrp_gen: 0,
            mrp_join: watch::Sender::new(None),
            mrp_first: false,
            artwork_state: ArtworkFetchState::Idle,
            np: None,
            volume: None,
            seek: None,
            holds: HoldBook::default(),
            siri: None,
            siri_running: Vec::new(),
            siri_lock: Arc::default(),
            artwork_seq: 0,
            home: None,
            home_dropped: false,
            asleep_gen: None,
            attention: None,
            power_pending: None,
            refreshing: None,
            chapter_due: None,
            launched_at: None,
            art,
            item_art: ItemArtwork::default(),
            endpoints: None,
            missing_running: false,
            missing_step: 0,
            missing_network_end: None,
            expected_mute: None,
            expected_power: None,
            command_timeouts: VecDeque::with_capacity(MAX_COMMAND_TIMEOUTS),
            cmd_lock: Arc::default(),
            stop: watch::Sender::new(Stops::default()),
            timers: Timers::default(),
            apps_fetched: None,
            outputs_scanned: None,
            chapter: None,
        }
    }

    /// Send the attributes of the dirty groups to the link.
    fn emit(&mut self, mut dirty: Dirty) {
        let now = now();
        if dirty.any(
            Dirty::CONNECTION
                | Dirty::POSITION
                | Dirty::PLAYBACK
                | Dirty::CHAPTERS
                | Dirty::CHAPTER,
        ) {
            let chapter = self.s.current_chapter(now);
            if chapter != self.chapter {
                self.chapter = chapter;
                dirty |= Dirty::CHAPTER;
            }
        }
        if dirty.is_empty() {
            return;
        }
        // Sent in a row: the link finds the changes of this update queued together.
        for kind in EntityKind::all() {
            if let Some(change) = entities::change(&self.s, kind, dirty, now) {
                self.sink.send_event(DeviceEvent::Change(change));
            }
        }
    }

    /// Current value of [`Self::disconnects`].
    fn disconnect_count(&self) -> u64 {
        self.disconnects.load(Ordering::Relaxed)
    }

    /// Current value of [`Self::closes`].
    fn close_count(&self) -> u64 {
        self.closes.load(Ordering::Relaxed)
    }

    /// Set the status and show it, if the shown status is different. `Disconnected` is shown
    /// again when [`Self::want`] changed, so that a disconnect that is asked for after a lost
    /// connection is seen.
    fn set_status(&mut self, status: DeviceStatus) {
        self.status = status;
        let changed = *self.status_tx.borrow() != status;
        if changed {
            self.status_tx.send_replace(status);
        }
        if changed || (status == DeviceStatus::Disconnected && self.shown_want != self.want) {
            self.shown_want = self.want;
            self.sink.send_event(DeviceEvent::Status {
                status,
                wanted: self.want,
                rejected: status == DeviceStatus::AuthError && self.rejected,
            });
        }
    }

    /// Use a new configuration. A new name is shown in the output names. A new Siri mode is
    /// logged and sets whether Siri can start.
    fn set_config(&mut self, cfg: DeviceConfig) {
        let mut dirty = Dirty::NONE;
        let siri_mode = cfg.siri_mode != self.cfg.siri_mode;
        if siri_mode {
            info!("[{}] Siri mode: {}", cfg.name, cfg.siri_mode.label());
        }
        if cfg.name != self.cfg.name {
            dirty |= self.s.set_name(&cfg.name);
        }
        if cfg.global_volume != self.cfg.global_volume {
            self.s.global_volume = cfg.global_volume;
            dirty |= Dirty::VOLUME;
        }
        self.cfg = cfg;
        if siri_mode {
            dirty |= self.siri_mode_changed();
        }
        self.emit(dirty);
    }

    /// Count a new handle and return the new [`Self::generation`]. `mrp_open` tells if MRP is open
    /// in it. An MRP connection that is not the one of the handle before gets a new
    /// [`Self::mrp_gen`].
    const fn count_handle(&mut self, link: Link, mrp_open: bool) -> u64 {
        self.generation += 1;
        let keep_mrp = matches!(link, Link::Missing { keep_mrp: true, .. });
        if mrp_open && !keep_mrp {
            self.mrp_gen += 1;
        }
        self.generation
    }

    /// [`Self::close_for`] with [`CloseKind::Plain`].
    fn close(&mut self, ctx: &mut Ctx<Self>) {
        self.close_for(CloseKind::Plain, ctx);
    }

    /// Close the connection and stop all tasks of it. `kind` gives the exit of the kept hold:
    /// [`HoldExit::Close`] or [`HoldExit::ConnectRetry`]. A Siri session that waits for the
    /// connect stays, see [`Self::drop_siri_at_close`].
    fn close_for(&mut self, kind: CloseKind, ctx: &mut Ctx<Self>) {
        // With no handle, no begin of a hold was sent on this connection.
        debug_assert!(kind == CloseKind::Plain || self.tv.is_none());
        self.generation += 1;
        self.companion_gen += 1;
        self.mrp_gen += 1;
        self.connected_at = None;
        self.np = None;
        self.volume = None;
        self.seek = None;
        let exit = match kind {
            CloseKind::Plain => HoldExit::Close,
            CloseKind::ConnectRetry => HoldExit::ConnectRetry,
        };
        self.end_hold(exit, ctx);
        self.drop_siri_at_close();
        if self.home.take().is_some() {
            debug!(
                "[{}] Home Screen clear ended: connection closed",
                self.cfg.name
            );
        }
        self.expected_mute = None;
        self.expected_power = None;
        self.missing_running = false;
        self.missing_step = 0;
        self.stale_config = false;
        self.missing_network_end = None;
        self.end_mrp_join();
        self.mrp_first = false;
        self.artwork_connection_closed();
        self.refreshing = None;
        // The reconnect timer stays. A running connect and a running try of the missing
        // protocols stop.
        self.timers.cancel_except(ctx, &[Timer::Reconnect]);
        self.retry.connect_stopped();
        // Dropping the handle closes the connection in the background, after running requests
        // that hold a clone end.
        self.tv = None;
    }

    /// Cancel the timers of a handle that is replaced. The reconnect, chapter and screen timers,
    /// the Companion stream, a running connect and a running try of the missing protocols stay.
    fn cancel_handle_timers(&mut self, ctx: &mut Ctx<Self>) {
        // The Companion stream goes on if Companion stays open.
        let keep = [
            Timer::Reconnect,
            Timer::Chapter,
            Timer::Screen,
            Timer::Companion,
            Timer::Connect,
            Timer::MissingTry,
        ];
        self.timers.cancel_except(ctx, &keep);
    }

    /// Cancel all timers and streams. A running connect and a running try of the missing
    /// protocols stay.
    fn cancel_timers(&mut self, ctx: &mut Ctx<Self>) {
        self.timers
            .cancel_except(ctx, &[Timer::Connect, Timer::MissingTry]);
        self.retry.wait_stopped();
    }
}

/// Stream that yields `msg` each time the watch value changes.
fn changes<T: Send + Sync + 'static>(
    rx: watch::Receiver<T>,
    msg: WatchChanged,
) -> impl Stream<Item = WatchChanged> + 'static {
    futures::stream::unfold(rx, move |mut rx| async move {
        rx.changed().await.ok()?;
        Some((msg, rx))
    })
}

/// Messages that the actor loop handles in a row before it polls the futures, also when more
/// messages are queued. The same limit as in actix.
const MAX_MESSAGES_IN_A_ROW: usize = 256;

/// Receive a message without the coop budget of the task, as the actix mailbox does. The actor
/// loop limits the messages in a row.
fn recv(
    rx: &mut mpsc::UnboundedReceiver<DeviceMsg>,
    cx: &mut Context<'_>,
) -> Poll<Option<DeviceMsg>> {
    std::pin::pin!(tokio::task::unconstrained(rx.recv())).poll(cx)
}

impl AppleTvActor {
    /// The future of the actor loop, which reads the messages of `rx`. Run it as a task on the
    /// current thread, see `PanicReport::spawn_local`.
    pub fn into_task(
        self,
        rx: mpsc::UnboundedReceiver<DeviceMsg>,
    ) -> impl Future<Output = ()> + 'static {
        self.run(rx)
    }

    /// The actor loop. It schedules as actix does, see the table in the `ctx` module. It
    /// handles one message or one callback at a time, with `&mut self`. No future runs while
    /// it does. It handles up to [`MAX_MESSAGES_IN_A_ROW`] queued messages, then polls each
    /// future and stream once and runs the callbacks of the ended futures and of each ready
    /// stream item. After a full batch the task
    /// yields to other tasks. The loop ends after [`DeviceMsg::Stop`], or when all addresses are
    /// dropped and no future is left.
    async fn run(mut self, mut rx: mpsc::UnboundedReceiver<DeviceMsg>) {
        let mut ctx = Ctx::new();
        self.started();
        let mut open = true;
        std::future::poll_fn(|cx| {
            loop {
                let mut batch = 0;
                while open && batch < MAX_MESSAGES_IN_A_ROW && !ctx.stopping() {
                    match recv(&mut rx, cx) {
                        Poll::Ready(Some(msg)) => {
                            self.dispatch(msg, &mut ctx);
                            batch += 1;
                        }
                        // All addresses are dropped.
                        Poll::Ready(None) => open = false,
                        Poll::Pending => break,
                    }
                }
                if ctx.stopping() {
                    return Poll::Ready(());
                }
                let changed = ctx.poll_pass(&mut self, cx);
                if ctx.stopping() {
                    return Poll::Ready(());
                }
                if batch == MAX_MESSAGES_IN_A_ROW {
                    // More messages can be queued. Other tasks run first.
                    cx.waker().wake_by_ref();
                    return Poll::Pending;
                }
                // Without a start or cancel, the wakers of the futures and of the channel run
                // the next pass.
                if !changed {
                    return if !open && ctx.is_idle() {
                        Poll::Ready(())
                    } else {
                        Poll::Pending
                    };
                }
            }
        })
        .await;
        self.stopped(&mut ctx);
        // The receiver goes last, so `DeviceAddr::connected` is `false` only after the actor and
        // its futures are dropped.
        drop(ctx);
        drop(self);
        drop(rx);
    }

    /// Handle a message. A request gets its answer here.
    fn dispatch(&mut self, msg: DeviceMsg, ctx: &mut Ctx<Self>) {
        match msg {
            DeviceMsg::Connect => self.connect_asked(ctx),
            DeviceMsg::Disconnect => self.disconnect_asked(ctx),
            DeviceMsg::StandbyEnded => self.standby_ended(ctx),
            DeviceMsg::Stop { remove_cache, done } => {
                self.want = false;
                self.remove_cache = remove_cache;
                self.stop_done = done;
                ctx.stop();
            }
            DeviceMsg::UpdateConfig(cfg) => self.update_config(cfg, ctx),
            DeviceMsg::Command(msg, reply) => {
                let _ = reply.send(self.command(msg, ctx));
            }
            DeviceMsg::Hold(msg, reply) => {
                let _ = reply.send(self.hold_command(msg, ctx));
            }
            DeviceMsg::Browse(msg, reply) => {
                let result = browse::browse(&self.s, msg.media_id.as_deref(), msg.paging);
                let _ = reply.send(result);
            }
            DeviceMsg::VoiceStart(msg, reply) => {
                let _ = reply.send(self.voice_start(msg, ctx));
            }
            DeviceMsg::VoiceAbort(token) => self.voice_abort(token),
            #[cfg(test)]
            DeviceMsg::Run(f) => f(self, ctx),
        }
    }

    fn started(&mut self) {
        self.emit(Dirty::ALL);
    }

    /// Runs at the end of the actor loop: after [`DeviceMsg::Stop`] (the device is removed, the
    /// driver stops, see `driver::manager::ManagerTask::stop`, or its link panicked), or when
    /// all addresses are dropped and no future is left.
    fn stopped(&mut self, ctx: &mut Ctx<Self>) {
        // Before the close, which drops the handle: the lost ends are sent on a clone of it.
        self.end_hold(HoldExit::Stop, ctx);
        // The session futures are dropped with the actor: their event channels close without an
        // end event. The voice handler then ends the session with an error.
        self.close(ctx);
        // Messages and spawned futures do not run after this, so no save can follow the delete in
        // the write queue.
        if self.remove_cache {
            self.ctx.store.remove_cache(self.key.clone());
        }
    }
}

impl AppleTvActor {
    fn watch_changed(&mut self, msg: WatchChanged, ctx: &mut Ctx<Self>) {
        let dirty = match msg {
            WatchChanged::NowPlaying(g) if g == self.generation => self.update_now_playing(ctx),
            WatchChanged::Volume(g) if g == self.generation => {
                self.expected_mute = None;
                self.update_volume()
            }
            _ => return,
        };
        self.emit(dirty);
    }

    fn companion_event(&mut self, msg: CompanionEvent, ctx: &mut Ctx<Self>) {
        // An event of the stream can come after the close of Companion is handled. It must not
        // undo the reset in `protocol_lost`.
        if msg.companion_gen != self.companion_gen
            || !self
                .tv
                .as_ref()
                .is_some_and(|tv| tv.is_open(Protocol::Companion))
        {
            return;
        }
        match msg.event {
            Some(Event::SystemStatus(state)) => self.set_attention(ctx, state),
            Some(Event::SiriStatus { enabled }) => {
                info!(
                    "[{}] Siri is {}",
                    self.cfg.name,
                    if enabled { "on" } else { "off" }
                );
            }
            Some(Event::ScreenChanged {
                guide_supported, ..
            }) => {
                debug!(
                    "[{}] screen changed, guide supported: {guide_supported}",
                    self.cfg.name
                );
                self.screen_changed(ctx);
            }
            // ratv stores the flags before it sends the event, so the live flags are as new or
            // newer.
            Some(Event::MediaControl(flags)) => {
                debug!("[{}] media control flags: {:#x}", self.cfg.name, flags.0);
                self.leave_home(ctx);
            }
            Some(Event::SiriEndpoint) => self.siri_endpoint(),
            Some(_) => {}
            // Events were lost: read again. ratv keeps the power state and media control flags of a
            // lost event.
            None => {
                self.log_media_flags("after lost events");
                self.read_power(ctx, false);
                self.leave_home(ctx);
            }
        }
    }

    /// See [`DeviceMsg::Connect`].
    fn connect_asked(&mut self, ctx: &mut Ctx<Self>) {
        // A Remote wants the device, for example after it woke. An open connection can have
        // missed changes, or the Apple TV does not answer on it.
        let connected = self.status == DeviceStatus::Connected;
        self.start_connect_for_remote(ctx);
        if connected {
            self.refresh(ctx, "connect asked");
        }
    }

    /// See [`DeviceMsg::StandbyEnded`]. The command that woke the Remote can wait in the same
    /// mailbox batch, so only what sends from before ends: the long runs that send, see
    /// [`Self::stop_sends`], and a kept hold whose run started, see [`HoldExit::StandbyEnded`].
    /// It counts in neither [`Self::disconnects`] nor [`Self::closes`], does not set
    /// [`Self::want`] to false, and closes nothing. Then as [`Self::connect_asked`], where the
    /// connect for a Remote ends a reconnect wait and keeps a running connect.
    fn standby_ended(&mut self, ctx: &mut Ctx<Self>) {
        self.stop_sends();
        self.end_hold(HoldExit::StandbyEnded, ctx);
        self.connect_asked(ctx);
    }

    /// See [`DeviceMsg::Disconnect`]. Counts in [`Self::disconnects`] at once, and in
    /// [`Self::closes`] only when the connection closes.
    fn disconnect_asked(&mut self, ctx: &mut Ctx<Self>) {
        self.want = false;
        self.disconnects.fetch_add(1, Ordering::Relaxed);
        // A long remote run ends here, so it sends nothing while the Remote sleeps, and it
        // frees the command lock. It stays ended when a connect in the wait below keeps the
        // connection. This also stops the repeat or the held key of the run of a kept hold.
        self.stop_runs();
        // The other timers stop at the end of the wait: a connect that is asked for during the
        // wait keeps the connection and needs them.
        self.stop_reconnect(ctx);
        // Without a connection no command is being sent. `close` also stops a running connect.
        if self.status != DeviceStatus::Connected {
            self.disconnect(ctx);
            return;
        }
        // The library sends the release of a hold on its own path, which can come after the
        // close. So the hold ends here, while the connection is open: the stop above lets a
        // held key go up and ends a repeat, and the end of a fast forward or rewind is sent.
        // That end is never skipped, and it waits for the lock before the wait below. A later
        // release finds nothing to end. See `Self::end_hold` for each exit of a hold.
        self.end_hold(HoldExit::Disconnect, ctx);
        // A single command that holds the command lock, for example power off before standby,
        // is sent first. A command takes the lock when it comes, if no other command waits.
        let lock = self.cmd_lock.clone();
        let disconnects = self.disconnect_count();
        ctx.spawn(
            async move {
                tokio::time::timeout(DISCONNECT_WAIT, lock.lock_owned())
                    .await
                    .ok()
            },
            move |guard, act, ctx| {
                drop(guard);
                // A connect that was asked for meanwhile keeps the connection. A later
                // `Disconnect` has its own wait.
                if !act.want && act.disconnect_count() == disconnects {
                    act.disconnect(ctx);
                }
            },
        );
    }

    /// Close the connection that is not wanted anymore, and count it in [`Self::closes`].
    fn disconnect(&mut self, ctx: &mut Ctx<Self>) {
        self.closes.fetch_add(1, Ordering::Relaxed);
        self.cancel_timers(ctx);
        // Asked for, for example at standby: the entities keep their state. Only a lost
        // connection makes them unavailable.
        self.close(ctx);
        // A pairing error stays until the next connect request or a change of pairing, address
        // or device ids.
        if self.status != DeviceStatus::AuthError {
            self.set_status(DeviceStatus::Disconnected);
        }
    }

    /// Set whether Siri can start with the Siri mode of [`Self::cfg`], and return
    /// `Dirty::CONNECTION` if it changed. Without a connection, nothing changes.
    fn siri_mode_changed(&mut self) -> Dirty {
        let Some(tv) = &self.tv else {
            return Dirty::NONE;
        };
        // Like at connect: in MRP mode also true while MRP joins.
        let siri = siri_available(tv, self.cfg.siri_mode) || self.joining();
        if self.s.siri == siri {
            return Dirty::NONE;
        }
        self.s.siri = siri;
        Dirty::CONNECTION
    }

    /// See [`DeviceMsg::UpdateConfig`].
    fn update_config(&mut self, cfg: DeviceConfig, ctx: &mut Ctx<Self>) {
        // Another pairing id is another pairing, like other credentials.
        let reconnect = cfg.credentials != self.cfg.credentials
            || cfg.pairing_id != self.cfg.pairing_id
            || cfg.address != self.cfg.address
            || !discovery::same_ids(&cfg.known_ids, &self.cfg.known_ids);
        self.set_config(cfg);
        self.cfg_version += 1;
        if reconnect {
            self.endpoints = None;
        }
        if reconnect && self.want {
            self.reconnect_for_config(ctx);
        } else if reconnect && self.status == DeviceStatus::Connected {
            // During the wait of a `Disconnect`. The running command is sent first, unless a
            // connect or command comes in the wait.
            self.stale_config = true;
        } else if reconnect && self.status == DeviceStatus::AuthError {
            // The new configuration may work. The next connect request tries it.
            self.set_status(DeviceStatus::Disconnected);
        }
    }
}
