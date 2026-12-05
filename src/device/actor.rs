// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Actor for one Apple TV: connection, state updates and commands.

use crate::config_store::{DeviceConfig, SiriMode, fnv1a};
use crate::device::commands::{Call, Planner, Seek, check_listed, exec_all};
use crate::device::state::{
    ARTWORK_SIZE, AccountInfo, AppInfo, Dirty, ItemArtwork, Power, Snapshot,
};
use crate::device::{
    AudioChunk, Browse, Command, Connect, DeviceContext, DeviceEvent, DeviceStatus, Disconnect,
    RemoteAddressChanged, SiriModeChanged, Stop, UpdateConfig, browse, discovery, now,
    pairing_not_valid,
};
use crate::entities::{self, EntityKind, media_player, remote, select};
use crate::errors::{ServiceError, network_down};
use actix::prelude::*;
use bytes::Bytes;
use futures::future::Either;
use futures::{Stream, StreamExt};
use log::{Level, debug, info, log_enabled, warn};
use ratv::companion::{AttentionState, Event};
use ratv::mrp::{
    ErrorCodes, LanguageOption, NowPlaying, PlaybackState, Volume, next_chapter_start, same_rate,
};
use ratv::{AppleTv, ClientOptions, Endpoints, Protocol};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};
use tokio_stream::wrappers::BroadcastStream;
use tracing::Instrument;
use uc_api::intg::{AssistantError, AssistantErrorCode, AssistantEvent, IntgRemoteCommand};

/// Interval for the app, account and AirPlay polls.
const POLL_INTERVAL: Duration = Duration::from_secs(300);
/// The list time is taken at the reply, so the next poll comes a bit early.
const POLL_MARGIN: Duration = Duration::from_secs(30);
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
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// A disconnect waits at most this long for a command that is running.
const DISCONNECT_WAIT: Duration = Duration::from_secs(2);
/// Waits before asking again when a request fails. Right after wake the device is not ready
/// and answers with an error or not at all.
const NOT_READY_RETRY: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
];
/// A command is dropped when it waited longer than this for the connect or for the command
/// before it. The user does not expect it any more.
const COMMAND_MAX_WAIT: Duration = Duration::from_secs(10);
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
/// Time that Companion connects alone. If it takes longer, MRP alone is tried at the same time.
/// Companion connects in about 30 ms, so a longer time means that a step stalled.
const COMPANION_HEAD_START: Duration = STALL_TIMEOUT;
/// Longest wait of a command for MRP after a connect with Companion only. Siri over MRP waits for
/// the end of the join, see [`JoinWait::Full`].
const MRP_JOIN_WAIT: Duration = STALL_TIMEOUT;
/// Longest wait for the first now playing and volume state after a connect.
const FIRST_STATE_WAIT: Duration = Duration::from_secs(1);
/// Time between connects while the network is not ready, for example right after wake-up.
const NETWORK_RETRY_INTERVAL: Duration = Duration::from_millis(50);
/// Longest time to retry fast while the network is not ready. Then the normal delay is used.
const NETWORK_RETRY_TIMEOUT: Duration = Duration::from_secs(3);
/// Timeouts of commands and state reads in [`COMMAND_TIMEOUT_WINDOW`] after which the connection
/// is made again.
const MAX_COMMAND_TIMEOUTS: usize = 3;
const COMMAND_TIMEOUT_WINDOW: Duration = Duration::from_secs(60);
/// A connection that stayed up this long resets the reconnect delay.
const STABLE_CONNECTION: Duration = Duration::from_secs(60);
/// Siri ends if no audio arrives in this time.
const SIRI_AUDIO_TIMEOUT: Duration = Duration::from_secs(10);
/// Audio chunks kept while Siri starts.
const SIRI_QUEUE: usize = 256;
/// Longest wait for the session before to end.
const SIRI_WAIT: Duration = Duration::from_secs(15);
/// Screen events come in bursts. Act after the last one.
const SCREEN_SETTLE: Duration = Duration::from_millis(1500);
/// Now playing changes right after the Home Screen shows belong to the switch.
const HOME_GRACE: Duration = Duration::from_secs(1);
/// A chapter timer is kept if the new time is this close.
const CHAPTER_TIMER_MARGIN: Duration = Duration::from_millis(250);
/// Screen changes in this time after an app launch come from the launch.
const LAUNCH_GRACE: Duration = Duration::from_secs(5);

/// Lists that are kept between restarts. A missing list is empty.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceCache {
    apps: Vec<AppInfo>,
    airplay_devices: Vec<(String, String)>,
}

/// Now playing is cleared because the Home Screen shows, see [`AppleTvActor::clear_for_home`].
#[derive(Debug, Clone, Copy)]
struct HomeClear {
    since: Instant,
    /// Media control flags at the clear.
    flags: Option<ratv::companion::MediaControlFlags>,
    /// [`title_key`] of the item at a wake clear. Until it plays or seeks, this item does not
    /// end the clear.
    item: Option<u64>,
}

impl HomeClear {
    /// Returns `true` if `flags` show a player and differ from the flags at the clear. After a
    /// wake from sleep, the app that owns now playing keeps its flags, so the same flags do not
    /// end the clear.
    fn ended_by(&self, flags: Option<ratv::companion::MediaControlFlags>) -> bool {
        flags.is_some_and(|f| !f.is_empty()) && flags != self.flags
    }

    /// Returns `true` if `np` keeps the clear: the item of a wake clear that does not play or
    /// seek. An update without a title counts as the same item.
    fn holds(&self, np: &NowPlaying) -> bool {
        self.item.is_some_and(|key| {
            !matches!(
                np.state,
                Some(PlaybackState::Playing | PlaybackState::Seeking)
            ) && np
                .title
                .as_deref()
                .is_none_or(|t| title_key(Some(t)) == key)
        })
    }
}

/// Key of an item title, see [`HomeClear::item`].
fn title_key(title: Option<&str>) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    std::hash::Hash::hash(&title, &mut h);
    std::hash::Hasher::finish(&h)
}

/// A watch channel has a new value.
#[derive(Debug, Clone, Copy, Message)]
#[rtype(result = "()")]
enum WatchChanged {
    NowPlaying(u64),
    Volume(u64),
}

/// Companion event, or `None` if events were lost.
#[derive(Debug, Message)]
#[rtype(result = "()")]
struct CompanionEvent {
    /// Value of [`AppleTvActor::companion_gen`] when the stream started.
    companion_gen: u64,
    event: Option<Event>,
}

/// How [`AppleTvActor::on_connected`] got its handle.
#[derive(Clone, Copy)]
enum Link {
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

/// An artwork fetch over MRP: the state when it started.
struct ArtworkFetch {
    /// Value of [`AppleTvActor::mrp_gen`].
    mrp_gen: u64,
    /// Value of [`AppleTvActor::artwork_seq`].
    seq: u64,
    id: Option<String>,
    /// Item sequence.
    item: u32,
    item_key: u64,
    /// The item has a key, so the image cache can be used for it.
    keyed: bool,
}

/// Receivers that a command waits on while a connect or the MRP join runs.
struct ConnectWait {
    status: watch::Receiver<DeviceStatus>,
    mrp_join: watch::Receiver<Option<tokio::time::Instant>>,
}

struct SiriSession {
    /// The Remote connection that started it. Each Remote counts its own session ids.
    ws_id: Arc<str>,
    session_id: u32,
    audio: mpsc::Sender<Bytes>,
    /// Shared with the future that runs the session.
    flags: Arc<SiriFlags>,
    /// Audio came from the Remote.
    got_audio: bool,
}

/// State of a Siri session that the actor sets and the session future reads.
#[derive(Default)]
struct SiriFlags {
    /// Set when a newer session replaces this one.
    replaced: AtomicBool,
    /// Set by the session future after each wait before the start (for the connect, for the
    /// session before), when a [`Disconnect`] or a reconnect for a new configuration came in
    /// the wait. The connection can then be another one than the session was started for. See
    /// [`AppleTvActor::disconnects`].
    closed: AtomicBool,
    /// Set when the end marker came before any audio. Siri is then not started.
    aborted: AtomicBool,
}

impl SiriFlags {
    /// [`Self::no_start`] for the session future, after each wait before the start. Sets
    /// `closed` first, if `counter` ([`AppleTvActor::disconnects`]) is not at `disconnects`.
    fn no_start_after_wait(&self, counter: &AtomicU64, disconnects: u64) -> Option<NoStart> {
        if counter.load(Ordering::Relaxed) != disconnects {
            self.closed.store(true, Ordering::Relaxed);
        }
        self.no_start()
    }

    /// Why a session that has not started Siri must not start it. `None` if it may start. The
    /// session future asks only this, through [`Self::no_start_after_wait`].
    fn no_start(&self) -> Option<NoStart> {
        if self.closed.load(Ordering::Relaxed) {
            Some(NoStart::Closed)
        } else if self.replaced.load(Ordering::Relaxed) {
            Some(NoStart::Replaced)
        } else if self.aborted.load(Ordering::Relaxed) {
            Some(NoStart::NoAudio)
        } else {
            None
        }
    }
}

/// Why a Siri session does not start Siri, see [`SiriFlags::no_start`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NoStart {
    Closed,
    Replaced,
    NoAudio,
}

impl NoStart {
    /// The number of audio chunks sent, as the session future returns it. No chunks gives the
    /// "no audio" error, `None` means that Siri was not started.
    const fn chunks(self) -> Option<u32> {
        match self {
            Self::Closed | Self::Replaced => None,
            Self::NoAudio => Some(0),
        }
    }
}

/// Why the actor lets go of its Siri session, see [`AppleTvActor::drop_siri`].
#[derive(Clone, Copy)]
enum SiriDrop {
    /// A newer session takes its place. A session that waits does not start Siri.
    Replaced,
    /// The end marker of the audio came, the session ended, the connection closed or the actor
    /// stops. A session that has not started Siri can still start it and send the audio in
    /// its queue, see [`SiriFlags::closed`] for when it does not.
    Done,
}

/// Text of the error event for a Siri session that did not start Siri, because a disconnect or a
/// reconnect for a new configuration came while it waited for the connect or for the session
/// before.
const SIRI_CLOSED: &str = "The connection to the Apple TV closed before Siri started.";

impl SiriSession {
    /// Notes a chunk from the Remote. An end marker before any audio aborts the session.
    fn note_chunk(&mut self, end: bool) {
        if !end {
            self.got_audio = true;
        } else if !self.got_audio {
            self.flags.aborted.store(true, Ordering::Relaxed);
        }
    }
}

/// Text for a command or Siri session while the pairing is not valid.
const PAIRING_INVALID: &str = "Pairing is not valid, pair the Apple TV again";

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
    /// Running connect. Only [`AppleTvActor::close`] stops it.
    connect: Option<SpawnHandle>,
    /// Running try to connect a missing protocol. Only [`AppleTvActor::close`] stops it.
    missing_try: Option<SpawnHandle>,
}

/// Like `add_message_stream`, but the returned handle can stop the stream.
fn spawn_stream<M, S>(ctx: &mut Context<AppleTvActor>, stream: S) -> SpawnHandle
where
    S: futures::Stream<Item = M> + 'static,
    M: Message + 'static,
    AppleTvActor: Handler<M>,
{
    ctx.spawn(
        fut::wrap_stream(stream)
            .map(|msg, act: &mut AppleTvActor, ctx| {
                let _ = act.handle(msg, ctx);
            })
            .finish(),
    )
}

/// Makes an actor future of a future, like `into_actor`, that runs inside a new device log span.
/// ratv puts its connection spans inside it.
trait IntoSpan: Future + Sized {
    fn into_span(
        self,
        act: &AppleTvActor,
    ) -> fut::future::FutureWrap<tracing::instrument::Instrumented<Self>, AppleTvActor> {
        self.instrument(device_span(&act.cfg.name)).into_actor(act)
    }
}

impl<F: Future> IntoSpan for F {}

/// Log span of one Apple TV. Debug level: it costs very little while debug logs are off. Make a
/// new one for each piece of work, so that it follows the debug log setting.
fn device_span(name: &str) -> tracing::Span {
    tracing::debug_span!("device", name)
}

/// Keep `new` in `slot` and stop the stream that was there.
fn replace_handle(
    ctx: &mut Context<AppleTvActor>,
    slot: &mut Option<SpawnHandle>,
    new: SpawnHandle,
) {
    if let Some(old) = slot.replace(new) {
        ctx.cancel_future(old);
    }
}

#[allow(clippy::struct_excessive_bools)]
pub struct AppleTvActor {
    cfg: DeviceConfig,
    /// Incremented by each [`UpdateConfig`]. Device values that a connect or scan from before
    /// found are not stored.
    cfg_version: u64,
    key: Arc<str>,
    ctx: Arc<DeviceContext>,
    controller: Recipient<DeviceEvent>,
    tv: Option<AppleTv>,
    s: Snapshot,
    status: DeviceStatus,
    /// Sends each status change. Commands wait on it while a connect runs.
    status_tx: watch::Sender<DeviceStatus>,
    /// The controller or a command wants a connection. False while `Connected` only in the wait
    /// of a [`Disconnect`].
    want: bool,
    /// Delete the cache file in [`Actor::stopped`]. Set by [`Stop`].
    remove_cache: bool,
    /// Number of reconnects scheduled since the last connect request, configuration change or
    /// stable connection. Sets the reconnect delay. Not the same as `attempt`.
    attempts: u32,
    /// Incremented on each connect attempt and on close. Results of older attempts are ignored.
    attempt: u64,
    /// Time of the last successful connect.
    connected_at: Option<Instant>,
    /// Incremented on each connect and disconnect. Results of older connections are ignored.
    generation: u64,
    /// Incremented by each [`Disconnect`] and by each reconnect for a new configuration. A command
    /// from before is not sent, unless it runs (see [`Start::running`]). A voice start from
    /// before that has not started Siri does not start it. Shared with the Siri session futures.
    disconnects: Arc<AtomicU64>,
    /// Set when the address, pairing or device ids change during the wait of a [`Disconnect`].
    /// A connect or command in the wait then connects again with them.
    stale_config: bool,
    /// Incremented when Companion connects or closes. Results of older Companion requests are
    /// ignored. A handle from `connect_missing` that keeps Companion keeps this value.
    companion_gen: u64,
    /// Incremented when MRP connects or closes. The result of an artwork fetch from before is
    /// ignored. A handle from `connect_missing` that keeps MRP keeps this value.
    mrp_gen: u64,
    /// Set while MRP connects after a connect with Companion only. Holds the end of the
    /// command wait for it, see [`MRP_JOIN_WAIT`].
    mrp_join: watch::Sender<Option<tokio::time::Instant>>,
    /// The artwork needs MRP. It is fetched when MRP connects.
    artwork_after_mrp: bool,
    np: Option<watch::Receiver<NowPlaying>>,
    volume: Option<watch::Receiver<Volume>>,
    seek: Option<Seek>,
    siri: Option<SiriSession>,
    /// Held while a Siri session exists on the device.
    siri_lock: Arc<tokio::sync::Mutex<()>>,
    /// Commands run one after the other.
    cmd_lock: Arc<tokio::sync::Mutex<()>>,
    /// Commands without the lock that wait for the connect or for `cmd_lock`.
    waiting_cmds: usize,
    /// Counter of `stop_send` commands. A change stops the running and the waiting commands.
    stop: watch::Sender<u64>,
    timers: Timers,
    apps_fetched: Option<Instant>,
    outputs_scanned: Option<Instant>,
    /// Last sent current chapter.
    chapter: Option<usize>,
    /// Incremented on each artwork update. Results of older fetches are ignored.
    artwork_seq: u64,
    /// The Home Screen shows: now playing is cleared.
    home: Option<HomeClear>,
    /// A now playing update came while the clear was new. It is read again later.
    home_dropped: bool,
    /// `companion_gen` of the connection that reported the Apple TV asleep. `None` if the last
    /// known state is not asleep.
    asleep_gen: Option<u64>,
    /// [`Self::generation`] at the start of the running [`Self::refresh`]. `None` if none runs.
    refreshing: Option<u64>,
    /// When the chapter timer fires.
    chapter_due: Option<Instant>,
    /// Time of the last app launch through the driver.
    launched_at: Option<Instant>,
    /// Name of the shown artwork file.
    shown_file: Option<Box<str>>,
    item_art: ItemArtwork,
    /// Cached result of [`Self::find_http_base`], with the Remote address it used. Reset on
    /// close.
    http_base: Option<(Option<IpAddr>, String)>,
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
    /// End of the fast retries while the network is not ready.
    network_retry_end: Option<Instant>,
    /// Times of the last timeouts of commands and state reads.
    command_timeouts: VecDeque<Instant>,
}

impl AppleTvActor {
    /// `key` is shared with the controller, which uses it to tell this actor from an older one.
    pub fn new(
        key: Arc<str>,
        cfg: DeviceConfig,
        cache: DeviceCache,
        ctx: Arc<DeviceContext>,
        controller: Recipient<DeviceEvent>,
    ) -> Self {
        let mut s = Snapshot {
            name: cfg.name.clone(),
            global_volume: cfg.global_volume,
            ..Snapshot::default()
        };
        s.set_apps(cache.apps);
        s.set_airplay_devices(cache.airplay_devices);
        Self {
            key,
            cfg,
            cfg_version: 0,
            ctx,
            controller,
            tv: None,
            s,
            status: DeviceStatus::Disconnected,
            status_tx: watch::Sender::new(DeviceStatus::Disconnected),
            want: false,
            remove_cache: false,
            attempts: 0,
            attempt: 0,
            connected_at: None,
            generation: 0,
            disconnects: Arc::default(),
            stale_config: false,
            companion_gen: 0,
            mrp_gen: 0,
            mrp_join: watch::Sender::new(None),
            artwork_after_mrp: false,
            np: None,
            volume: None,
            seek: None,
            siri: None,
            siri_lock: Arc::default(),
            artwork_seq: 0,
            home: None,
            home_dropped: false,
            asleep_gen: None,
            refreshing: None,
            chapter_due: None,
            launched_at: None,
            shown_file: None,
            item_art: ItemArtwork::default(),
            http_base: None,
            endpoints: None,
            missing_running: false,
            missing_step: 0,
            missing_network_end: None,
            expected_mute: None,
            expected_power: None,
            network_retry_end: None,
            command_timeouts: VecDeque::with_capacity(MAX_COMMAND_TIMEOUTS),
            cmd_lock: Arc::default(),
            waiting_cmds: 0,
            stop: watch::Sender::new(0),
            timers: Timers::default(),
            apps_fetched: None,
            outputs_scanned: None,
            chapter: None,
        }
    }

    /// Send the attributes of the dirty groups to the controller.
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
        let changes: Vec<_> = EntityKind::all()
            .filter_map(|kind| {
                let mut attrs = Map::new();
                entities::attributes(&self.s, kind, dirty, now, &mut attrs);
                (!attrs.is_empty()).then_some((kind, attrs))
            })
            .collect();
        if !changes.is_empty() {
            self.controller.do_send(DeviceEvent::Changes {
                key: self.key.clone(),
                changes,
            });
        }
    }

    /// What to wait on while a connect runs and there is no connection yet, or while MRP
    /// connects after a connect with Companion only.
    /// Uses the shown status: it stays `Connecting` between quick retries while the network is
    /// not ready.
    fn running_connect(&self) -> Option<ConnectWait> {
        let connecting = self.tv.is_none() && *self.status_tx.borrow() == DeviceStatus::Connecting;
        (connecting || self.joining()).then(|| ConnectWait {
            status: self.status_tx.subscribe(),
            mrp_join: self.mrp_join.subscribe(),
        })
    }

    /// MRP connects after a connect with Companion only.
    fn joining(&self) -> bool {
        self.mrp_join.borrow().is_some()
    }

    /// Start the MRP join. Commands wait for it until [`MRP_JOIN_WAIT`] from now.
    fn start_mrp_join(&self) {
        self.mrp_join
            .send_replace(Some(tokio::time::Instant::now() + MRP_JOIN_WAIT));
    }

    /// End the MRP join. Returns `true` if it was running.
    fn end_mrp_join(&self) -> bool {
        self.mrp_join.send_if_modified(|j| j.take().is_some())
    }

    /// Current value of [`Self::disconnects`].
    fn disconnect_count(&self) -> u64 {
        self.disconnects.load(Ordering::Relaxed)
    }

    /// Set the status and show it, if the shown status is different.
    fn set_status(&mut self, status: DeviceStatus) {
        self.status = status;
        if *self.status_tx.borrow() != status {
            self.status_tx.send_replace(status);
            self.controller.do_send(DeviceEvent::Status {
                key: self.key.clone(),
                status,
            });
        }
    }

    /// Use a new configuration. A new name is shown in the output names.
    fn set_config(&mut self, cfg: DeviceConfig) {
        let mut dirty = Dirty::NONE;
        if cfg.name != self.cfg.name {
            dirty |= self.s.set_name(&cfg.name);
        }
        if cfg.global_volume != self.cfg.global_volume {
            self.s.global_volume = cfg.global_volume;
            dirty |= Dirty::VOLUME;
        }
        if cfg.address != self.cfg.address {
            self.http_base = None;
        }
        self.cfg = cfg;
        self.emit(dirty);
    }

    fn client_options(&self) -> ClientOptions {
        let mut options = ClientOptions::default();
        options.name.clone_from(&self.ctx.client_name);
        options.stall_timeout = Some(STALL_TIMEOUT);
        options
    }

    fn connect(&mut self, ctx: &mut Context<Self>) {
        if !self.want
            || matches!(
                self.status,
                DeviceStatus::Connecting | DeviceStatus::Connected
            )
        {
            return;
        }
        self.set_status(DeviceStatus::Connecting);
        self.attempt += 1;
        let attempt = self.attempt;
        let cfg = self.cfg.clone();
        let version = self.cfg_version;
        let options = self.client_options();
        let known = self.endpoints;
        let start = Instant::now();
        let fut = connect_device(known, cfg, options);
        let handle = ctx.spawn(fut.into_span(self).map(move |(cfg, result), act, ctx| {
            // A result of an old attempt can still come when the connect ended in the same
            // mailbox run as the close. What discovery found is valid also for an old attempt.
            if let Some(cfg) = cfg
                && act.cfg_version == version
            {
                act.set_config(cfg.clone());
                act.controller.do_send(DeviceEvent::Config {
                    key: act.key.clone(),
                    cfg,
                    version,
                });
            }
            if act.attempt != attempt {
                debug!(
                    "[{}] result of an old connect attempt ignored",
                    act.cfg.name
                );
                // Dropping the handle closes it in the background.
                return;
            }
            // The slot holds the handle of this attempt. An old attempt must not clear it.
            act.timers.connect = None;
            match result {
                Ok(Connected { tv, ep, via, join })
                    if act.want && act.status == DeviceStatus::Connecting =>
                {
                    if act.cfg_version == version {
                        act.endpoints = Some(ep);
                    }
                    act.on_connected(tv, Link::New { via, join }, start, ctx);
                }
                // Dropping the handle closes it in the background.
                Ok(Connected { .. }) => {}
                Err(ConnectError::Failed(e)) if pairing_not_valid(&e) => {
                    warn!(
                        "[{}] pairing is not valid anymore, pair again: {e}",
                        act.cfg.name
                    );
                    act.pairing_failed(ctx);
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
                    act.connect_failed(ctx);
                }
            }
        }));
        self.timers.connect = Some(handle);
    }

    /// A connect failed because the pairing is not valid. No connect is tried again by itself.
    fn pairing_failed(&mut self, ctx: &mut Context<Self>) {
        self.endpoints = None;
        self.lost_connection(ctx);
        self.set_status(DeviceStatus::AuthError);
    }

    /// A connect failed for another reason. It is tried again later.
    fn connect_failed(&mut self, ctx: &mut Context<Self>) {
        self.lost_connection(ctx);
        self.schedule_reconnect(ctx);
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

    /// Use a new handle. `start` is the start of the connect. While MRP joins, the MRP state
    /// stays as it is.
    fn on_connected(&mut self, tv: AppleTv, link: Link, start: Instant, ctx: &mut Context<Self>) {
        let generation = self.count_handle(link, tv.is_open(Protocol::Mrp));
        let now = Instant::now();
        let (join, keep_companion) = self.log_link(link, (now - start).as_millis());
        let join_mrp = join.is_some();
        self.connected_at = Some(now);
        self.network_retry_end = None;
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
        self.s.siri = siri_available(&tv, self.ctx.siri_mode()) || join_mrp;
        if !join_mrp {
            let own_uid = tv.mrp().and_then(ratv::mrp::Client::own_output_uid);
            dirty |= self.s.set_own_output_uid(own_uid);
        }

        let rx = tv.now_playing();
        let h = spawn_stream(
            ctx,
            changes(rx.clone(), WatchChanged::NowPlaying(generation)),
        );
        replace_handle(ctx, &mut self.timers.now_playing, h);
        self.np = Some(rx);
        // `volume()` also returns the channel of a closed MRP client.
        if let Some(rx) = tv.volume().filter(|_| tv.is_open(Protocol::Mrp)) {
            let h = spawn_stream(ctx, changes(rx.clone(), WatchChanged::Volume(generation)));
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
            let h = spawn_stream(ctx, events);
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
        if mrp_open && self.artwork_after_mrp {
            dirty |= self.update_artwork(ctx);
        }
        self.first_state_wait(np_known, ctx);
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
    fn first_state_wait(&mut self, np_known: bool, ctx: &mut Context<Self>) {
        let generation = self.generation;
        if let Some(old) = self.timers.first_state.take() {
            ctx.cancel_future(old);
        }
        if !np_known && let Some(tv) = self.tv.clone() {
            let handle = ctx.spawn(
                async move { tv.wait_now_playing_known(FIRST_STATE_WAIT).await }
                    .into_span(self)
                    .map(move |known, act, ctx| act.first_state_done(generation, known, ctx)),
            );
            self.timers.first_state = Some(handle);
        }
        // The volume has no such check, and MRP alone may never make now playing known.
        ctx.run_later(FIRST_STATE_WAIT, move |act, ctx| {
            if act.generation == generation {
                let dirty = act.update_now_playing(ctx) | act.update_volume();
                act.emit(dirty);
            }
        });
    }

    /// End of the wait of [`first_state_wait`](Self::first_state_wait) for `generation`.
    /// Does nothing for an older generation.
    fn first_state_done(&mut self, generation: u64, known: bool, ctx: &mut Context<Self>) {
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
    fn watch_closed(&mut self, ctx: &mut Context<Self>) {
        let Some(tv) = self.tv.clone() else { return };
        let generation = self.generation;
        let fut = async move {
            // Both closed before this call: the callback sees no open protocol and reconnects.
            tv.closed_protocol()
                .await
                .unwrap_or((Protocol::Companion, None))
        };
        let handle = ctx.spawn(
            fut.into_span(self)
                .map(move |(protocol, reason), act, ctx| {
                    if act.generation != generation {
                        return;
                    }
                    act.timers.closed = None;
                    let open = act.tv.as_ref().is_some_and(|tv| {
                        tv.is_open(Protocol::Companion) || tv.is_open(Protocol::Mrp)
                    });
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
                        act.lost_connection(ctx);
                        act.schedule_reconnect(ctx);
                    }
                }),
        );
        self.timers.closed = Some(handle);
    }

    /// One protocol closed and the other is still open. Show what is gone and connect it again.
    /// This is not an MRP join: commands do not wait, and the full update clears the MRP fields,
    /// because a lost MRP can stay lost.
    fn protocol_lost(&mut self, protocol: Protocol, ctx: &mut Context<Self>) {
        let Some(tv) = &self.tv else { return };
        let mut dirty = Dirty::NONE;
        let siri = siri_available(tv, self.ctx.siri_mode());
        if self.s.siri != siri {
            self.s.siri = siri;
            dirty |= Dirty::CONNECTION;
        }
        dirty |= self.clear_protocol_state(protocol);
        self.emit(dirty);
        self.watch_closed(ctx);
        self.start_missing(None, ctx);
    }

    /// Clear the state that comes from `protocol`, which is not connected.
    fn clear_protocol_state(&mut self, protocol: Protocol) -> Dirty {
        match protocol {
            Protocol::Mrp => {
                // Results of requests to the closed client are not used.
                self.mrp_gen += 1;
                self.expected_mute = None;
                // A running fast forward or rewind would block the retry of MRP.
                self.seek = None;
                // The volume channel ends with MRP. Now playing goes on with Companion data.
                self.volume = None;
                self.s.update_volume(&Volume::default())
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
    fn start_missing(&mut self, ep: Option<Endpoints>, ctx: &mut Context<Self>) {
        self.missing_step = 0;
        self.schedule_missing(ctx);
        self.retry_missing_at(ep, ctx);
    }

    /// Try the missing protocols after the next wait in [`MISSING_RETRY_STEPS`], then again. A
    /// running timer is stopped.
    fn schedule_missing(&mut self, ctx: &mut Context<Self>) {
        if let Some(handle) = self.timers.missing.take() {
            ctx.cancel_future(handle);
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

    /// Drop the connection and mark the entities unavailable. Without `want`, a [`Disconnect`]
    /// waits for a running command: the loss is handled as that disconnect, and the entities
    /// keep their state.
    fn lost_connection(&mut self, ctx: &mut Context<Self>) {
        if !self.want {
            self.disconnect(ctx);
            return;
        }
        self.close(ctx);
        self.set_status(DeviceStatus::Disconnected);
        if self.s.connected {
            let dirty = self.s.disconnected();
            self.emit(dirty);
        }
    }

    /// Close the connection and stop all tasks of it.
    fn close(&mut self, ctx: &mut Context<Self>) {
        self.generation += 1;
        self.companion_gen += 1;
        self.mrp_gen += 1;
        self.attempt += 1;
        // A connection that drops at once keeps the reconnect delay growing.
        if self
            .connected_at
            .take()
            .is_some_and(|t| t.elapsed() >= STABLE_CONNECTION)
        {
            self.attempts = 0;
        }
        self.np = None;
        self.volume = None;
        self.seek = None;
        self.drop_siri(SiriDrop::Done);
        if self.home.take().is_some() {
            debug!(
                "[{}] Home Screen clear ended: connection closed",
                self.cfg.name
            );
        }
        self.http_base = None;
        self.expected_mute = None;
        self.expected_power = None;
        self.missing_running = false;
        self.missing_step = 0;
        self.stale_config = false;
        self.missing_network_end = None;
        self.end_mrp_join();
        self.artwork_after_mrp = false;
        self.refreshing = None;
        // No `..`: a new timer field must be handled here. The reconnect timer stays.
        let Timers {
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
        } = std::mem::take(&mut self.timers);
        self.timers.reconnect = reconnect;
        for handle in [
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
        ]
        .into_iter()
        .flatten()
        {
            ctx.cancel_future(handle);
        }
        // Dropping the handle closes the connection in the background, after running requests
        // that hold a clone end.
        self.tv = None;
    }

    /// Cancel the timers of a handle that is replaced. The reconnect, chapter and screen timers,
    /// the Companion stream, a running connect and a running try of the missing protocols stay.
    fn cancel_handle_timers(&mut self, ctx: &mut Context<Self>) {
        // No `..`: a new timer field must be handled here. The Companion stream goes on if
        // Companion stays open.
        let Timers {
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
        } = std::mem::take(&mut self.timers);
        self.timers = Timers {
            reconnect,
            chapter,
            screen,
            companion,
            connect,
            missing_try,
            ..Timers::default()
        };
        for handle in [
            poll,
            missing,
            closed,
            first_state,
            scan,
            now_playing,
            volume,
        ]
        .into_iter()
        .flatten()
        {
            ctx.cancel_future(handle);
        }
    }

    /// Cancel all timers and streams. A running connect and a running try of the missing
    /// protocols stay.
    fn cancel_timers(&mut self, ctx: &mut Context<Self>) {
        // No `..`: a new timer field must be handled here.
        let Timers {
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
        } = std::mem::take(&mut self.timers);
        self.timers.connect = connect;
        self.timers.missing_try = missing_try;
        for handle in [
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
        ]
        .into_iter()
        .flatten()
        {
            ctx.cancel_future(handle);
        }
    }

    fn schedule_reconnect(&mut self, ctx: &mut Context<Self>) {
        if !self.want {
            return;
        }
        self.cancel_timers(ctx);
        self.attempts = self.attempts.saturating_add(1);
        let delay = Duration::from_secs(u64::from(self.attempts) * 2).min(MAX_BACKOFF);
        debug!("[{}] reconnect in {}s", self.cfg.name, delay.as_secs());
        self.timers.reconnect = Some(ctx.run_later(delay, |act, ctx| {
            act.timers.reconnect = None;
            act.connect(ctx);
        }));
    }

    /// Connect again soon while the network is not ready. Returns `false` when the time for this
    /// is over.
    fn network_retry(&mut self, ctx: &mut Context<Self>) -> bool {
        if !retry_window_open(&mut self.network_retry_end, Instant::now()) {
            warn!("[{}] network not ready", self.cfg.name);
            return false;
        }
        self.status = DeviceStatus::Disconnected;
        self.timers.reconnect = Some(ctx.run_later(NETWORK_RETRY_INTERVAL, |act, ctx| {
            act.timers.reconnect = None;
            act.connect(ctx);
        }));
        true
    }

    /// Connect again if too many commands or state reads timed out in a short time.
    ///
    /// The connection can look open while one protocol does not answer.
    /// Commands that work do not reset the count, because they can use the other protocol.
    fn command_timed_out(&mut self, ctx: &mut Context<Self>) {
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
        self.lost_connection(ctx);
        self.connect(ctx);
    }

    /// Start a connect if none runs. A failed pairing is tried again. During the wait of a
    /// [`Disconnect`], keeps the connection.
    fn start_connect(&mut self, ctx: &mut Context<Self>) {
        if !self.want && self.status == DeviceStatus::Connected {
            self.want_again(ctx);
            return;
        }
        self.want = true;
        if self.status == DeviceStatus::AuthError {
            self.set_status(DeviceStatus::Disconnected);
        }
        if self.status == DeviceStatus::Disconnected {
            if let Some(handle) = self.timers.reconnect.take() {
                ctx.cancel_future(handle);
            }
            self.attempts = 0;
            // A running fast network retry keeps its end, so key presses cannot extend it.
            self.network_retry_end = running_window(self.network_retry_end, Instant::now());
            self.connect(ctx);
        }
    }

    /// Keep the connection during the wait of a [`Disconnect`]. The missing protocols are tried
    /// at once, because their timer can have skipped tries in the wait. After a change of
    /// address, pairing or device ids in the wait, connects again with the new values.
    fn want_again(&mut self, ctx: &mut Context<Self>) {
        self.want = true;
        if self.stale_config {
            self.reconnect_for_config(ctx);
            return;
        }
        if self.timers.missing.is_some() {
            self.retry_missing(ctx);
        }
    }

    /// Connect again after a change of address, pairing or device ids. A command from before the
    /// change that does not run yet is not sent (see [`Start::running`]). A voice start from
    /// before that has not started Siri does not start it (see [`SiriFlags::closed`]). A
    /// reconnect timer from before is stopped.
    fn reconnect_for_config(&mut self, ctx: &mut Context<Self>) {
        info!("[{}] configuration changed, reconnecting", self.cfg.name);
        self.disconnects.fetch_add(1, Ordering::Relaxed);
        if let Some(handle) = self.timers.reconnect.take() {
            ctx.cancel_future(handle);
        }
        self.lost_connection(ctx);
        self.attempts = 0;
        self.connect(ctx);
    }

    /// Connect the missing protocols: first at the known endpoints, then after a scan if the
    /// device refused the connect or an endpoint is not known. The open protocols stay connected.
    /// Skipped while Siri or a fast forward or rewind is active: a new handle restarts the tasks
    /// of the connection, and a new MRP connection does not know about a running fast forward.
    /// Not skipped when the MRP join starts: commands wait for it a short time, Siri over MRP
    /// until it ends, and no fast forward runs yet. The check holds only at the start: a fast
    /// forward that starts after the short wait can end through the new handle after the join.
    /// Later tries, after the join ended, are skipped as above.
    fn retry_missing(&mut self, ctx: &mut Context<Self>) {
        self.retry_missing_at(None, ctx);
    }

    /// [`Self::retry_missing`] with `ep` instead of the known endpoints, if set.
    fn retry_missing_at(&mut self, ep: Option<Endpoints>, ctx: &mut Context<Self>) {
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
        let generation = self.generation;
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
        let handle = ctx.spawn(fut.into_span(self).map(move |(cfg, ep, result), act, ctx| {
            // A newer try needs a new connection, so the slot does not hold the handle of a
            // newer try.
            act.timers.missing_try = None;
            if let Some(cfg) = cfg
                && act.cfg_version == version
            {
                act.set_config(cfg.clone());
                act.controller.do_send(DeviceEvent::Config {
                    key: act.key.clone(),
                    cfg,
                    version,
                });
            }
            if act.generation != generation {
                // Dropping the handle closes it in the background.
                return;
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
        }));
        self.timers.missing_try = Some(handle);
    }

    /// MRP did not connect after a connect with Companion only. Show what is missing and clear
    /// the MRP fields of now playing, as a connect without MRP does.
    fn mrp_join_failed(&mut self, e: &ratv::Error, ctx: &mut Context<Self>) {
        let Some(tv) = &self.tv else { return };
        warn!(
            "[{}] MRP did not connect: {e}. {}",
            self.cfg.name,
            lost_features(Protocol::Mrp)
        );
        let mut dirty = Dirty::NONE;
        let siri = siri_available(tv, self.ctx.siri_mode());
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
    fn missing_network_retry(&mut self, ctx: &mut Context<Self>) {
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
    fn stop_missing(&mut self, e: &ratv::Error, joined: bool, ctx: &mut Context<Self>) {
        self.missing_network_end = None;
        if let Some(handle) = self.timers.missing.take() {
            ctx.cancel_future(handle);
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
    fn use_handle(&mut self, tv: AppleTv, start: Instant, ctx: &mut Context<Self>) {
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
        // The connection did not drop, so the time for the reconnect delay stays.
        self.connected_at = connected_at;
    }

    /// Ask for the power state. `attempt` counts the tries, see [`NOT_READY_RETRY`]. With
    /// `then_poll`, the apps and accounts are fetched after it.
    fn query_power(&self, ctx: &mut Context<Self>, attempt: usize, then_poll: bool) {
        let Some(tv) = self.tv.clone() else { return };
        if !tv.is_open(Protocol::Companion) {
            return;
        }
        let companion_gen = self.companion_gen;
        ctx.spawn(async move { tv.power_state().await }.into_span(self).map(
            move |result, act, ctx| {
                if act.companion_gen != companion_gen {
                    return;
                }
                match result {
                    Ok(state) => act.set_attention(ctx, state),
                    Err(e) => {
                        if let Some(&delay) = NOT_READY_RETRY.get(attempt) {
                            debug!(
                                "[{}] power state failed: {e}, asking again in {}s",
                                act.cfg.name,
                                delay.as_secs()
                            );
                            ctx.run_later(delay, move |act, ctx| {
                                if act.companion_gen == companion_gen {
                                    act.query_power(ctx, attempt + 1, then_poll);
                                }
                            });
                            return;
                        }
                        warn!("[{}] power state failed: {e}", act.cfg.name);
                    }
                }
                if then_poll {
                    act.poll_companion(ctx, 0);
                }
            },
        ));
    }

    /// Read the power state that ratv keeps from the connect and from events. Ask the device only
    /// if it is not known. With `then_poll`, the apps and accounts are fetched after it.
    fn read_power(&mut self, ctx: &mut Context<Self>, then_poll: bool) {
        let Some(tv) = self
            .tv
            .as_ref()
            .filter(|tv| tv.is_open(Protocol::Companion))
        else {
            return;
        };
        match tv.last_power_state() {
            AttentionState::Unknown => self.query_power(ctx, 0, then_poll),
            state => {
                self.set_attention(ctx, state);
                if then_poll {
                    self.poll_companion(ctx, 0);
                }
            }
        }
    }

    fn set_attention(&mut self, ctx: &mut Context<Self>, state: AttentionState) {
        self.expected_power = None;
        // Only a sleep seen on this connection counts. After a reconnect the old state is not
        // known.
        let woke = self.asleep_gen == Some(self.companion_gen) && state.is_on();
        if state != AttentionState::Unknown {
            self.asleep_gen = (state == AttentionState::Asleep).then_some(self.companion_gen);
        }
        let mut dirty = self.s.set_power(state.into());
        // tvOS wakes to the Home Screen. The app that owns now playing keeps its item and its
        // media control flags, so the flags do not show the Home Screen. Without a playback
        // state nothing shows as paused.
        if woke && self.home.is_none() && self.s.state.is_some_and(|s| s != PlaybackState::Playing)
        {
            debug!(
                "[{}] woke from sleep: clearing now playing (state {:?}, rate {:?})",
                self.cfg.name, self.s.state, self.s.rate
            );
            let item = title_key(self.s.title.as_deref());
            dirty |= self.clear_for_home(ctx, Some(item));
        }
        self.emit(dirty);
        // After the clear: the answers go through the rules of the clear.
        if woke {
            self.refresh(ctx, "the Apple TV woke");
        }
    }

    /// Ask the Apple TV for now playing and the media control flags again. The answers come as
    /// watch changes and events. One request runs at a time. For the result, see
    /// [`Self::refresh_done`].
    fn refresh(&mut self, ctx: &mut Context<Self>, why: &str) {
        if self.refreshing.is_some() || self.status != DeviceStatus::Connected {
            return;
        }
        let Some(tv) = self.tv.clone() else { return };
        debug!("[{}] {why}: reading the state again", self.cfg.name);
        let generation = self.generation;
        self.refreshing = Some(generation);
        ctx.spawn(
            async move { tv.refresh().await }
                .into_span(self)
                .map(move |result, act, ctx| act.refresh_done(ctx, generation, result)),
        );
    }

    /// The [`Self::refresh`] that started at `generation` ended. A timeout that ratv reports
    /// counts like a command timeout, if the handle is still the same. ratv reports one error:
    /// a closed protocol can hide a timeout of the other one.
    fn refresh_done(
        &mut self,
        ctx: &mut Context<Self>,
        generation: u64,
        result: Result<(), ratv::Error>,
    ) {
        // After a `close`, the result belongs to an old connection.
        if self.refreshing != Some(generation) {
            return;
        }
        self.refreshing = None;
        if let Err(e) = result {
            // One protocol can have answered.
            debug!("[{}] state not fully read again: {e}", self.cfg.name);
            if self.generation == generation && crate::errors::timed_out(&e) {
                self.command_timed_out(ctx);
            }
        }
    }

    fn update_now_playing(&mut self, ctx: &mut Context<Self>) -> Dirty {
        if let Some(since) = self
            .home
            .map(|h| h.since)
            .filter(|t| t.elapsed() < HOME_GRACE)
        {
            // Read again when the wait ends, but only if something plays: the update can also
            // still be the app from before the Home Screen.
            if !self.home_dropped {
                self.home_dropped = true;
                // The Home Screen comes from Companion, so an MRP join does not stop the timer.
                let companion_gen = self.companion_gen;
                ctx.run_later(
                    HOME_GRACE.saturating_sub(since.elapsed()),
                    move |act, ctx| {
                        act.home_dropped = false;
                        let playing = act
                            .np
                            .as_ref()
                            .is_some_and(|rx| rx.borrow().state == Some(PlaybackState::Playing));
                        if act.companion_gen == companion_gen && act.home.is_some() && playing {
                            let dirty = act.update_now_playing(ctx);
                            act.emit(dirty);
                        }
                    },
                );
            }
            return Dirty::NONE;
        }
        let Some(rx) = &self.np else {
            return Dirty::NONE;
        };
        // After a wake clear, the device can send the old paused item again, for example after
        // an MRP reconnect. Only the title is compared: Companion data has no artist and album.
        if self.home.is_some_and(|h| h.holds(&rx.borrow())) {
            return Dirty::NONE;
        }
        if self.home.take().is_some() {
            debug!(
                "[{}] now playing again after the Home Screen",
                self.cfg.name
            );
        }
        let (state, rate) = (self.s.state, self.s.rate);
        let dirty = if self.joining() {
            self.s.update_companion_now_playing(&rx.borrow())
        } else {
            self.s.update_now_playing(&rx.borrow())
        };
        self.log_playback(state, rate);
        self.apply_now_playing(dirty, ctx)
    }

    /// Log a change of the playback state or rate. `state` and `rate` are the values before.
    fn log_playback(&self, state: Option<PlaybackState>, rate: Option<f32>) {
        if state != self.s.state || rate != self.s.rate {
            debug!(
                "[{}] playback: {state:?} at rate {rate:?} -> {:?} at rate {:?}",
                self.cfg.name, self.s.state, self.s.rate
            );
        }
    }

    fn apply_now_playing(&mut self, dirty: Dirty, ctx: &mut Context<Self>) -> Dirty {
        // A fast forward or rewind ended on the device, for example at the end of the item.
        if self.seek.is_some()
            && dirty.any(Dirty::RATE)
            && self
                .s
                .rate
                .is_some_and(|r| same_rate(r, 0.0) || same_rate(r, 1.0))
        {
            debug!("[{}] fast forward or rewind ended", self.cfg.name);
            self.seek = None;
        }
        if dirty.any(Dirty::LANGUAGES | Dirty::LANGUAGE) && log_enabled!(Level::Debug) {
            self.log_languages();
        }
        if dirty.any(Dirty::METADATA | Dirty::ARTWORK) {
            debug!(
                "[{}] item: {:?} / {:?} / {:?}, artwork id {:?}",
                self.cfg.name, self.s.title, self.s.artist, self.s.album, self.s.artwork_id
            );
        }
        if dirty.any(Dirty::ARTWORK) {
            // `dirty` already has the flag that `update_artwork` returns.
            self.update_artwork(ctx);
        }
        if dirty.any(Dirty::CHAPTERS | Dirty::POSITION | Dirty::PLAYBACK) {
            self.schedule_chapter(ctx);
        }
        dirty
    }

    /// The screen changed, or a new connection reports no player. If nothing plays and
    /// no app has media controls, the Home Screen (or an app without media) shows: clear now
    /// playing.
    fn screen_changed(&mut self, ctx: &mut Context<Self>) {
        if let Some(handle) = self.timers.screen.take() {
            ctx.cancel_future(handle);
        }
        // Screen events come from Companion, so an MRP join does not stop the timer.
        let companion_gen = self.companion_gen;
        self.timers.screen = Some(ctx.run_later(SCREEN_SETTLE, move |act, ctx| {
            act.timers.screen = None;
            // Another screen opened after the launch: the launched app may not be in front.
            if act.launched_at.is_some_and(|t| t.elapsed() > LAUNCH_GRACE)
                && act.s.launched_app.take().is_some()
            {
                act.launched_at = None;
                act.emit(Dirty::APP);
            }
            // A closed Companion gives no flags; its close is not handled yet.
            if act.companion_gen != companion_gen
                || !act
                    .tv
                    .as_ref()
                    .is_some_and(|tv| tv.is_open(Protocol::Companion))
                || act.home.is_some()
                || act.s.state == Some(PlaybackState::Playing)
                || act.player_shown()
            {
                return;
            }
            debug!(
                "[{}] Home Screen: clearing now playing (state {:?}, rate {:?})",
                act.cfg.name, act.s.state, act.s.rate
            );
            let dirty = act.clear_for_home(ctx, None);
            act.emit(dirty);
        }));
    }

    /// Clear now playing as on the Home Screen. An update that ends the clear shows now playing
    /// again, see [`Self::update_now_playing`]. `item` is [`HomeClear::item`], read before the
    /// clear. Callers log the reason.
    fn clear_for_home(&mut self, ctx: &mut Context<Self>, item: Option<u64>) -> Dirty {
        self.home = Some(HomeClear {
            since: Instant::now(),
            flags: self.tv.as_ref().and_then(AppleTv::media_controls),
            item,
        });
        let (state, rate) = (self.s.state, self.s.rate);
        let dirty = self.s.update_now_playing(&NowPlaying::default());
        self.log_playback(state, rate);
        self.apply_now_playing(dirty, ctx)
    }

    /// If no app shows a player, run the Home Screen check: now playing can still hold an old
    /// paused item. Called for each new handle. Each one adds Companion or MRP, and a new MRP
    /// connection sends now playing again.
    fn check_no_player(&mut self, ctx: &mut Context<Self>) {
        let flags = self.log_media_flags("at the connect");
        if flags.is_some_and(ratv::companion::MediaControlFlags::is_empty) {
            debug!(
                "[{}] no player at the connect, checking for the Home Screen",
                self.cfg.name
            );
            self.screen_changed(ctx);
        }
    }

    /// Read the live media control flags, log them as "media control flags {when}: ..." and
    /// return them.
    fn log_media_flags(&self, when: &str) -> Option<ratv::companion::MediaControlFlags> {
        let flags = self.tv.as_ref().and_then(AppleTv::media_controls);
        match flags {
            Some(f) => debug!("[{}] media control flags {when}: {:#x}", self.cfg.name, f.0),
            None => debug!("[{}] media control flags {when}: none", self.cfg.name),
        }
        flags
    }

    /// Returns `true` if the app that owns now playing has media controls, also when it is
    /// paused. It can stay `true` while the app is behind the Home Screen. ratv keeps the last
    /// media control flags of Companion, also those sent during the connect. `false` without an
    /// open Companion connection or if the device did not send the flags.
    fn player_shown(&self) -> bool {
        self.tv
            .as_ref()
            .and_then(AppleTv::media_controls)
            .is_some_and(|f| !f.is_empty())
    }

    /// The media control flags came: show now playing if they end the clear.
    fn leave_home(&mut self, ctx: &mut Context<Self>) {
        if self
            .home
            .is_some_and(|h| h.ended_by(self.tv.as_ref().and_then(AppleTv::media_controls)))
        {
            let dirty = self.update_now_playing(ctx);
            self.emit(dirty);
        }
    }

    fn update_volume(&mut self) -> Dirty {
        let Some(rx) = &self.volume else {
            return Dirty::NONE;
        };
        let dirty = self.s.update_volume(&rx.borrow());
        if dirty.any(Dirty::OUTPUTS) && log_enabled!(Level::Debug) {
            let outputs: Vec<(&str, &str)> = self
                .s
                .outputs
                .iter()
                .map(|o| (o.uid.as_str(), o.name.as_str()))
                .collect();
            debug!(
                "[{}] outputs: {outputs:?}, own uid: {:?}",
                self.cfg.name, self.s.own_output_uid
            );
        }
        dirty
    }

    /// Current and available languages, to compare the ids.
    fn log_languages(&self) {
        let ids = |list: &[LanguageOption]| -> Vec<(Option<String>, Option<String>)> {
            list.iter()
                .map(|o| (o.identifier.clone(), o.language_tag.clone()))
                .collect()
        };
        let id =
            |o: Option<&LanguageOption>| o.map(|o| (o.identifier.clone(), o.language_tag.clone()));
        debug!(
            "[{}] audio: {:?} of {:?}, subtitles: {:?} of {:?}, auto: {}, shown: {:?}",
            self.cfg.name,
            id(self.s.audio_language.as_ref()),
            ids(&self.s.audio_languages),
            id(self.s.subtitle_language.as_ref()),
            ids(&self.s.subtitle_languages),
            self.s
                .subtitle_language
                .as_ref()
                .is_some_and(LanguageOption::is_auto),
            self.s.captions_enabled
        );
    }

    /// Stop showing the image of an older item, unless `Snapshot::keep_artwork` keeps it.
    fn clear_older_artwork(&mut self) -> Dirty {
        let dirty = self.s.clear_older_artwork_url();
        if self.s.artwork_url.is_none() {
            self.shown_file = None;
        }
        dirty
    }

    /// Use the artwork URL, or serve the image from a file. The image comes from Companion, or is
    /// fetched over MRP.
    ///
    /// The image is also fetched without an artwork id: some apps send none, but the Apple TV
    /// has the image. It is not fetched for an item without title, subtitle, artist, album,
    /// series name and artwork id.
    ///
    /// Returns [`Dirty::ARTWORK`] if the shown image was cleared here.
    fn update_artwork(&mut self, ctx: &mut Context<Self>) -> Dirty {
        self.artwork_seq += 1;
        self.artwork_after_mrp = false;
        // No URL means no file is shown: the file before must not pass to this item.
        if self.s.artwork_url.is_none() {
            self.shown_file = None;
        }
        if !self.s.artwork_fetch {
            if let Some(url) = &self.s.artwork_url {
                debug!("[{}] artwork url: {url}", self.cfg.name);
                // A CDN URL is not a file.
                self.shown_file = None;
            }
            return Dirty::NONE;
        }
        let Some(tv) = self.tv.clone().filter(|_| self.s.state.is_some()) else {
            debug!("[{}] no artwork: nothing plays", self.cfg.name);
            return Dirty::NONE;
        };
        let id = self.s.artwork_id.clone();
        let seq = self.artwork_seq;
        let item = self.s.item_seq;
        let item_key = self.s.item_key();
        // Items without title, artist and album share one key: no image from the cache.
        let keyed = self.s.has_item_key();
        if let Some(data) = self.s.artwork_data.clone() {
            debug!("[{}] artwork {id:?} from Companion", self.cfg.name);
            let id = id.unwrap_or_else(|| format!("{:016x}", fnv1a(&data)));
            return self.save_artwork(&id, self.s.artwork_mime, data, (item, item_key));
        }
        // A fetch fails while the app has no player. The image of the item before must not stay.
        if self.s.item_has_no_artwork() {
            debug!(
                "[{}] no artwork: no item metadata and no artwork id",
                self.cfg.name
            );
            self.shown_file = None;
            return self.s.clear_artwork_url();
        }
        if !tv.is_open(Protocol::Mrp) {
            debug!(
                "[{}] artwork {id:?} is fetched when MRP connects",
                self.cfg.name
            );
            return self.wait_for_mrp_artwork(keyed, item, item_key);
        }
        debug!("[{}] fetching artwork {id:?}", self.cfg.name);
        let fetch = ArtworkFetch {
            mrp_gen: self.mrp_gen,
            seq,
            id,
            item,
            item_key,
            keyed,
        };
        // The Apple TV scales the image.
        ctx.spawn(
            async move { tv.artwork(ARTWORK_SIZE, 0).await }
                .into_span(self)
                .map(move |result, act, _| {
                    act.artwork_fetched(fetch, result.map(|a| a.map(|a| (a.data, a.mime_type))));
                }),
        );
        Dirty::NONE
    }

    /// Use the result of an artwork fetch: the image data and its MIME type. Not used if MRP
    /// connected again or a newer artwork update came after the start of the fetch. A new handle
    /// that keeps the MRP connection does not stop it.
    fn artwork_fetched(
        &mut self,
        fetch: ArtworkFetch,
        result: Result<Option<(Bytes, Option<String>)>, ratv::Error>,
    ) {
        let ArtworkFetch {
            mrp_gen,
            seq,
            id,
            item,
            item_key,
            keyed,
        } = fetch;
        if self.mrp_gen != mrp_gen || self.artwork_seq != seq {
            return;
        }
        match result {
            Ok(Some((data, mime_type))) => {
                // Without an artwork id, the image data gives a stable file name.
                let id = id.unwrap_or_else(|| format!("{:016x}", fnv1a(&data)));
                let dirty = self.save_artwork(&id, mime_type.as_deref(), data, (item, item_key));
                self.emit(dirty);
            }
            // Some apps drop the image of the same item. Keep it until the item changes.
            Ok(None) if self.s.artwork_item == item && self.s.artwork_url.is_some() => {
                debug!(
                    "[{}] no artwork, keeping the image of this item",
                    self.cfg.name
                );
            }
            Ok(None) if self.s.keep_artwork(item) => {
                debug!(
                    "[{}] no artwork, keeping the image of the short item before {:?}",
                    self.cfg.name, self.s.prev_item_lasted
                );
                self.s.artwork_item = item;
                self.s.artwork_kept = true;
                if let Some(name) = self.shown_file.clone() {
                    self.item_art.remember(item_key, name);
                }
            }
            Ok(None) => {
                if keyed
                    && let Some(name) = self.cached_art(item_key)
                    && self.show_file(name, item)
                {
                    debug!("[{}] no artwork, using the cached image", self.cfg.name);
                    return;
                }
                debug!(
                    "[{}] no artwork for this item, item before lasted {:?}",
                    self.cfg.name, self.s.prev_item_lasted
                );
                self.shown_file = None;
                if self.s.clear_artwork_url().any(Dirty::ARTWORK) {
                    self.emit(Dirty::ARTWORK);
                }
            }
            Err(e) if no_player(&e) => debug!("[{}] no artwork: no app plays", self.cfg.name),
            Err(e) => {
                warn!("[{}] artwork failed: {e}", self.cfg.name);
                let dirty = self.show_cached_or_clear_older(keyed, item, item_key);
                self.emit(dirty);
            }
        }
    }

    /// Fetch the artwork when MRP connects. Until then, the rule of
    /// [`Self::show_cached_or_clear_older`] applies. Returns its result.
    fn wait_for_mrp_artwork(&mut self, keyed: bool, item: u32, item_key: u64) -> Dirty {
        self.artwork_after_mrp = true;
        self.show_cached_or_clear_older(keyed, item, item_key)
    }

    /// The rule while no image can be fetched: show the image seen before for this item, else
    /// stop showing the image of an older item. `item` and `item_key` are the item sequence and
    /// the item key. Items without key get no image from the cache. The image of this item
    /// comes before the image of a short item before (see `Snapshot::keep_artwork`).
    /// Returns [`Dirty::ARTWORK`] if the image was cleared here.
    fn show_cached_or_clear_older(&mut self, keyed: bool, item: u32, item_key: u64) -> Dirty {
        let shown = self.s.artwork_item == item && self.s.artwork_url.is_some();
        if keyed
            && !shown
            && let Some(name) = self.cached_art(item_key)
            && self.show_file(name, item)
        {
            debug!(
                "[{}] showing the image seen before for this item",
                self.cfg.name
            );
            return Dirty::NONE;
        }
        self.clear_older_artwork()
    }

    /// Keep the image and show it. `item` is the item sequence and the item key at fetch time.
    /// Without a URL for the file, the image of an older item is not shown any more. Returns
    /// [`Dirty::ARTWORK`] if it was cleared here.
    fn save_artwork(
        &mut self,
        id: &str,
        mime_type: Option<&str>,
        data: Bytes,
        (item, item_key): (u32, u64),
    ) -> Dirty {
        let name = self.ctx.artwork.save(&self.key, id, mime_type, data);
        self.item_art.remember(item_key, name.clone());
        if self.show_file(name, item) {
            Dirty::NONE
        } else {
            self.clear_older_artwork()
        }
    }

    /// Show a kept artwork file. Returns `false` if there is no local address for the URL.
    #[must_use]
    fn show_file(&mut self, name: Box<str>, item: u32) -> bool {
        let remote = self.ctx.remote_ip();
        if self.http_base.as_ref().is_none_or(|(ip, _)| *ip != remote) {
            self.http_base = self.find_http_base(remote).map(|base| (remote, base));
        }
        let Some((_, base)) = &self.http_base else {
            warn!("[{}] no local address for the artwork URL", self.cfg.name);
            return false;
        };
        let url = format!("{base}/artwork/{}/{name}", self.key);
        debug!("[{}] artwork file: {url}", self.cfg.name);
        self.s.artwork_url = Some(url);
        self.s.artwork_item = item;
        self.s.artwork_kept = false;
        self.shown_file = Some(name);
        self.emit(Dirty::ARTWORK);
        true
    }

    /// The file seen before for the item, if it is still kept.
    fn cached_art(&self, item_key: u64) -> Option<Box<str>> {
        let name = self.item_art.get(item_key)?;
        self.ctx.artwork.touch(&self.key, name).then(|| name.into())
    }

    /// Base URL of the HTTP server. `remote`: local address of the last Remote connection.
    fn find_http_base(&self, remote: Option<IpAddr>) -> Option<String> {
        http_base(
            self.ctx.http_address,
            remote,
            self.cfg.address,
            self.ctx.http_ipv6,
            self.ctx.http_port,
        )
    }

    /// Update the chapter select when the next chapter starts.
    fn schedule_chapter(&mut self, ctx: &mut Context<Self>) {
        let delay = self.next_chapter_delay();
        // Most updates do not move the next chapter start: keep the timer.
        if let (Some(delay), Some(due), Some(_)) = (delay, self.chapter_due, &self.timers.chapter) {
            let new_due = Instant::now() + delay;
            let diff = new_due.max(due) - new_due.min(due);
            if diff < CHAPTER_TIMER_MARGIN {
                return;
            }
        }
        if let Some(handle) = self.timers.chapter.take() {
            ctx.cancel_future(handle);
        }
        self.chapter_due = None;
        let Some(delay) = delay else { return };
        self.chapter_due = Some(Instant::now() + delay);
        self.timers.chapter = Some(ctx.run_later(delay, |act, ctx| {
            act.timers.chapter = None;
            act.chapter_due = None;
            act.emit(Dirty::CHAPTER);
            act.schedule_chapter(ctx);
        }));
    }

    /// Time until the next chapter starts, if one starts while playing.
    fn next_chapter_delay(&self) -> Option<Duration> {
        let rate = f64::from(self.s.rate.unwrap_or(0.0));
        if rate <= 0.0 || self.s.chapters.is_empty() {
            return None;
        }
        let pos = self.s.position(now())?;
        let next = next_chapter_start(&self.s.chapters, pos)?;
        chapter_delay(next - pos, rate)
    }

    /// Fetch the apps, accounts and AirPlay devices.
    fn poll(&mut self, ctx: &mut Context<Self>) {
        self.poll_companion(ctx, 0);
        self.scan_outputs(ctx);
    }

    /// Fetch the apps and accounts. `attempt` counts the tries, see [`NOT_READY_RETRY`].
    fn poll_companion(&self, ctx: &mut Context<Self>, attempt: usize) {
        let Some(tv) = self.tv.clone().filter(|tv| tv.is_open(Protocol::Companion)) else {
            return;
        };
        let companion_gen = self.companion_gen;
        let fetch_apps = poll_due(self.apps_fetched);
        // One after the other, so the device gets one Companion request at a time.
        let fut = async move {
            let apps = if fetch_apps {
                Some(tv.apps().await)
            } else {
                None
            };
            (apps, tv.accounts().await)
        };
        ctx.spawn(fut.into_span(self).map(move |(apps, accounts), act, ctx| {
            if act.companion_gen != companion_gen {
                return;
            }
            let apps_error = act.apply_apps(apps);
            let accounts_error = match accounts {
                Ok(accounts) => {
                    let accounts = accounts
                        .into_iter()
                        .map(|a| AccountInfo {
                            id: a.id,
                            name: a.name,
                        })
                        .collect();
                    let dirty = act.s.set_accounts(accounts);
                    act.emit(dirty);
                    None
                }
                Err(e) => Some(e),
            };
            if apps_error.is_none() && accounts_error.is_none() {
                return;
            }
            if let Some(&delay) = NOT_READY_RETRY.get(attempt) {
                debug!(
                    "[{}] app list: {apps_error:?}, account list: {accounts_error:?}, \
                     asking again in {}s",
                    act.cfg.name,
                    delay.as_secs()
                );
                ctx.run_later(delay, move |act, ctx| {
                    if act.companion_gen == companion_gen {
                        act.poll_companion(ctx, attempt + 1);
                    }
                });
                return;
            }
            if let Some(e) = apps_error {
                warn!("[{}] app list failed: {e}", act.cfg.name);
            }
            if let Some(e) = accounts_error {
                warn!("[{}] account list failed: {e}", act.cfg.name);
            }
        }));
    }

    /// Find the AirPlay devices that can join the group, if the last scan is too old.
    fn scan_outputs(&mut self, ctx: &mut Context<Self>) {
        let Some(tv) = self.tv.as_ref() else { return };
        if self.timers.scan.is_some() || !poll_due(self.outputs_scanned) {
            return;
        }
        let generation = self.generation;
        if tv.is_open(Protocol::Mrp) {
            let own_uid = self.s.own_output_uid.clone();
            self.timers.scan = Some(
                ctx.spawn(
                    async move { discovery::scan_airplay_outputs(own_uid.as_deref()).await }
                        .into_span(self)
                        .map(move |result, act, _| {
                            act.timers.scan = None;
                            match result {
                                Ok(devices) if act.generation == generation => {
                                    act.outputs_scanned = Some(Instant::now());
                                    let dirty = act.s.set_airplay_devices(devices);
                                    if !dirty.is_empty() {
                                        act.save_cache();
                                        act.emit(dirty);
                                    }
                                }
                                Ok(_) => {}
                                Err(e) => warn!("[{}] AirPlay scan failed: {e}", act.cfg.name),
                            }
                        }),
                ),
            );
        }
    }

    /// Store the fetched apps. Returns the error, if the fetch failed.
    fn apply_apps(
        &mut self,
        result: Option<Result<Vec<ratv::companion::App>, ratv::Error>>,
    ) -> Option<ratv::Error> {
        match result {
            Some(Ok(apps)) => {
                self.apps_fetched = Some(Instant::now());
                let apps = apps
                    .into_iter()
                    .map(|a| AppInfo {
                        bundle_id: a.bundle_id,
                        name: a.name,
                    })
                    .collect();
                let dirty = self.s.set_apps(apps);
                if !dirty.is_empty() {
                    self.save_cache();
                    self.emit(dirty);
                }
                None
            }
            Some(Err(e)) => Some(e),
            None => None,
        }
    }

    fn save_cache(&self) {
        #[derive(Serialize)]
        struct CacheRef<'a> {
            apps: &'a [AppInfo],
            airplay_devices: &'a [(String, String)],
        }
        let cache = CacheRef {
            apps: &self.s.apps,
            airplay_devices: &self.s.airplay_devices,
        };
        if let Err(e) = self.ctx.store.save_cache(&self.key, &cache) {
            warn!("[{}] cache save failed: {e}", self.cfg.name);
        }
    }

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
                return Err(ServiceError::NotSupported(msg.cmd_id.clone()));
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

    /// Assistant event for the end of a Siri session with `flags`. See [`siri_event`]. A session
    /// that did not start Siri for [`NoStart::Closed`] gets the [`SIRI_CLOSED`] error.
    fn siri_end_event(
        &self,
        entity_id: String,
        session_id: u32,
        chunks: Result<Option<u32>, ratv::Error>,
        flags: &SiriFlags,
    ) -> AssistantEvent {
        if flags.no_start() == Some(NoStart::Closed) && matches!(chunks, Ok(None)) {
            info!(
                "[{}] Siri session {session_id} not started: connection closed",
                self.cfg.name
            );
            return siri_unavailable(entity_id, session_id, SIRI_CLOSED);
        }
        let replaced = flags.replaced.load(Ordering::Relaxed);
        let text = auth_error_text(self.status, &chunks);
        let mut event = siri_event(&self.cfg.name, entity_id, session_id, chunks, replaced);
        if let Some(text) = text
            && let AssistantEvent::Error { data, .. } = &mut event
        {
            data.message = text.into();
        }
        event
    }

    /// Let go of the Siri session. Every path that ends or replaces the session calls this. A
    /// replaced session is told so. Its audio queue closes when the returned session is dropped.
    fn drop_siri(&mut self, why: SiriDrop) -> Option<SiriSession> {
        let siri = self.siri.take()?;
        match why {
            SiriDrop::Replaced => siri.flags.replaced.store(true, Ordering::Relaxed),
            SiriDrop::Done => {}
        }
        Some(siri)
    }

    /// Replaces the Siri session. Returns its audio queue and flags.
    fn new_siri_session(
        &mut self,
        ws_id: Arc<str>,
        session_id: u32,
    ) -> (mpsc::Receiver<Bytes>, Arc<SiriFlags>) {
        if let Some(old) = self.drop_siri(SiriDrop::Replaced) {
            info!(
                "[{}] Siri session {} replaced by {session_id}",
                self.cfg.name, old.session_id
            );
        }
        let (audio, rx) = mpsc::channel::<Bytes>(SIRI_QUEUE);
        let flags = Arc::new(SiriFlags::default());
        self.siri = Some(SiriSession {
            ws_id,
            session_id,
            audio,
            flags: flags.clone(),
            got_audio: false,
        });
        (rx, flags)
    }

    /// Starts a Siri session for the Remote connection `remote`. Without a valid `session_id`
    /// or without `remote`, no connect starts.
    fn voice_start(
        &mut self,
        params: Option<&Map<String, Value>>,
        remote: Option<&Arc<str>>,
        ctx: &mut Context<Self>,
    ) -> Result<(), ServiceError> {
        let session_id = voice_session_id(params)?;
        // The assistant events go to this Remote.
        let ws_id = remote.cloned().ok_or_else(|| {
            ServiceError::InternalServerError("Voice command without a Remote".into())
        })?;
        self.connect_for_command(ctx);
        // As for entity commands: after a `Disconnect` or a reconnect for a new configuration,
        // the session does not start Siri.
        let disconnects = self.disconnect_count();
        let counter = self.disconnects.clone();
        let mode = self.ctx.siri_mode();
        // The voice button can wake the Remote. Siri then starts when the connect has ended.
        let connecting = self.running_connect();
        if connecting.is_none() {
            let tv = self.tv.as_ref().ok_or_else(|| not_connected(self.status))?;
            if !siri_available(tv, mode) {
                return Err(ServiceError::ServiceUnavailable(siri_needs(mode).into()));
            }
        }
        let (mut rx, flags) = self.new_siri_session(ws_id.clone(), session_id);

        debug!(
            "[{}] Siri session {session_id}: mode {}",
            self.cfg.name,
            mode.label()
        );
        let entity_id = EntityKind::VoiceAssistant.entity_id(&self.key);
        let controller = self.controller.clone();
        let ready_id = entity_id.clone();
        let ready_ws = ws_id.clone();
        let lock = self.siri_lock.clone();
        let ended = flags.clone();
        // Returns the number of audio chunks sent to the Apple TV.
        let fut = move |tv: Option<AppleTv>| async move {
            let no_start = || flags.no_start_after_wait(&counter, disconnects);
            // Closed, replaced or ended without audio during the wait for the connect.
            if let Some(no) = no_start() {
                return Ok(no.chunks());
            }
            // The error of ratv `start_siri` when no protocol is open.
            let tv = tv.ok_or(ratv::Error::NotConnected(Protocol::Companion))?;
            // ratv allows one session. The session before ends after its audio is sent.
            let _active = tokio::time::timeout(SIRI_WAIT, lock.lock_owned())
                .await
                .map_err(|_| ratv::Error::SiriActive)?;
            // The same during the wait for the session before.
            if let Some(no) = no_start() {
                return Ok(no.chunks());
            }
            let mut siri = start_siri(&tv, mode).await?;
            controller.do_send(DeviceEvent::Assistant {
                ws_id: ready_ws,
                event: AssistantEvent::Ready {
                    entity_id: ready_id,
                    session_id,
                },
            });
            let mut pcm = Vec::new();
            let mut chunks = 0_u32;
            loop {
                match tokio::time::timeout(SIRI_AUDIO_TIMEOUT, rx.recv()).await {
                    Ok(Some(chunk)) if !chunk.is_empty() => {
                        pcm.clear();
                        pcm.extend(
                            chunk
                                .as_chunks::<2>()
                                .0
                                .iter()
                                .map(|b| i16::from_le_bytes(*b)),
                        );
                        siri.push_pcm(&pcm).await?;
                        chunks += 1;
                        // The Apple TV ended Siri by itself.
                        if siri.ended() {
                            break;
                        }
                    }
                    // End of audio, session replaced or timeout.
                    _ => break,
                }
            }
            siri.finish().await?;
            Ok(Some(chunks))
        };
        // Siri over MRP needs MRP. Over Companion it starts after the short join wait.
        let join_wait = if mode == SiriMode::Mrp {
            JoinWait::Full
        } else {
            JoinWait::Deadline
        };
        let start = connect_ended(connecting, join_wait)
            .into_actor(self)
            .then(move |(), act, _| fut(act.tv.clone()).into_span(act));
        ctx.spawn(start.map(move |result, act, _| {
            // Compare the session, not the id: the Remote can use the same id again.
            let current = act.siri.as_ref().map(|s| &s.flags);
            if current.is_some_and(|r| Arc::ptr_eq(r, &ended)) {
                act.drop_siri(SiriDrop::Done);
            } else if act
                .siri
                .as_ref()
                .is_some_and(|s| s.session_id == session_id && s.ws_id == ws_id)
            {
                // The new session of this Remote with this id sends the end event.
                return;
            }
            let event = act.siri_end_event(entity_id, session_id, result, &ended);
            act.controller
                .do_send(DeviceEvent::Assistant { ws_id, event });
        }));
        Ok(())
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

/// The `session_id` parameter of a voice command.
fn voice_session_id(params: Option<&Map<String, Value>>) -> Result<u32, ServiceError> {
    media_player::param(params, "session_id")?
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| media_player::invalid_param("session_id"))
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

/// The protocol that `mode` needs for Siri is connected.
fn siri_available(tv: &AppleTv, mode: SiriMode) -> bool {
    match mode {
        SiriMode::Auto => tv.is_open(Protocol::Companion) || tv.is_open(Protocol::Mrp),
        SiriMode::Mrp => tv.is_open(Protocol::Mrp),
    }
}

/// Error text when [`siri_available`] is false for `mode`.
const fn siri_needs(mode: SiriMode) -> &'static str {
    match mode {
        SiriMode::Auto => "Siri needs Companion or MRP",
        SiriMode::Mrp => "Siri needs MRP (Siri mode: MRP only)",
    }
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

/// Starts Siri on the path of `mode`.
async fn start_siri(tv: &AppleTv, mode: SiriMode) -> Result<ratv::Siri, ratv::Error> {
    match mode {
        SiriMode::Auto => tv.start_siri().await,
        SiriMode::Mrp => {
            let mrp = tv.mrp().ok_or(ratv::Error::NotConnected(Protocol::Mrp))?;
            mrp.start_siri().await.map(ratv::Siri::Mrp)
        }
    }
}

/// Assistant event for the end of a Siri session. `chunks` is the number of audio chunks sent to
/// the Apple TV, `None` if Siri was not started.
fn siri_event(
    name: &str,
    entity_id: String,
    session_id: u32,
    chunks: Result<Option<u32>, ratv::Error>,
    replaced: bool,
) -> AssistantEvent {
    // ratv returns `SiriNoAudio` from `finish` when no audio was pushed.
    let no_audio = matches!(chunks, Ok(Some(0)) | Err(ratv::Error::SiriNoAudio));
    let message = match chunks {
        // No audio is an error, unless a newer session replaced this one.
        _ if no_audio && !replaced => {
            warn!("[{name}] Siri session {session_id}: no audio from the Remote");
            "no audio from the Remote".to_string()
        }
        Ok(_) | Err(ratv::Error::SiriNoAudio) => {
            return AssistantEvent::Finished {
                entity_id,
                session_id,
            };
        }
        Err(e @ ratv::Error::SiriDisabled) => {
            warn!("[{name}] Siri failed: {e}");
            return siri_unavailable(
                entity_id,
                session_id,
                "Siri is off on the Apple TV: Settings > General > Siri.",
            );
        }
        // Seen on MRP when Siri is off on the Apple TV.
        Err(e @ ratv::Error::SiriNotRecording) => {
            warn!("[{name}] Siri failed: {e}. Is Siri on in the Apple TV settings?");
            return siri_unavailable(
                entity_id,
                session_id,
                "Apple TV did not start listening. Check that Siri is on: Settings > General > \
                 Siri.",
            );
        }
        // No protocol is open: from ratv `start_siri`, or no handle.
        Err(e @ ratv::Error::NotConnected(Protocol::Companion)) => {
            warn!("[{name}] Siri failed: {e}");
            "Apple TV is not connected".to_string()
        }
        Err(e) => {
            warn!("[{name}] Siri failed: {e}");
            e.to_string()
        }
    };
    AssistantEvent::Error {
        entity_id,
        session_id,
        data: AssistantError {
            code: AssistantErrorCode::UnexpectedError,
            message,
        },
    }
}

/// Error event for a Siri session that cannot run.
fn siri_unavailable(entity_id: String, session_id: u32, message: &str) -> AssistantEvent {
    AssistantEvent::Error {
        entity_id,
        session_id,
        data: AssistantError {
            code: AssistantErrorCode::ServiceUnavailable,
            message: message.into(),
        },
    }
}

/// How long to wait for the MRP join.
#[derive(Clone, Copy)]
enum JoinWait {
    /// Until the end of the join wait, see [`MRP_JOIN_WAIT`].
    Deadline,
    /// Until the join ends.
    Full,
}

/// Wait until a running connect has ended and then for the MRP join. The whole wait is at most
/// [`CONNECT_WAIT`].
async fn connect_ended(wait: Option<ConnectWait>, join_wait: JoinWait) {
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

/// `true` if a list fetched at `last` is old enough to fetch again. `None` means not fetched yet.
fn poll_due(last: Option<Instant>) -> bool {
    last.is_none_or(|t| t.elapsed() + POLL_MARGIN >= POLL_INTERVAL)
}

/// Time until the next chapter, or `None` if it is not a valid duration.
fn chapter_delay(distance: f64, rate: f64) -> Option<Duration> {
    Duration::try_from_secs_f64((distance / rate).max(0.5)).ok()
}

/// `true` if the Apple TV answered that no app plays.
const fn no_player(e: &ratv::Error) -> bool {
    const NO_PLAYER: i32 = ErrorCodes::CouldNotFindNowPlayingClient as i32;
    matches!(e.mrp_device_code(), Some(NO_PLAYER))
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

impl Actor for AppleTvActor {
    type Context = Context<Self>;

    fn started(&mut self, _: &mut Self::Context) {
        self.emit(Dirty::ALL);
    }

    fn stopped(&mut self, ctx: &mut Self::Context) {
        // The session futures are dropped with the actor and send no end event. The controller
        // ends the voice sessions of a device when it stops the actor.
        self.close(ctx);
        self.ctx.artwork.remove(&self.key);
        // Messages and spawned futures do not run after this, so no save can follow the delete in
        // the write queue.
        if self.remove_cache {
            self.ctx.store.remove_cache(&self.key);
        }
    }
}

impl Handler<WatchChanged> for AppleTvActor {
    type Result = ();

    fn handle(&mut self, msg: WatchChanged, ctx: &mut Self::Context) {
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
}

impl Handler<CompanionEvent> for AppleTvActor {
    type Result = ();

    fn handle(&mut self, msg: CompanionEvent, ctx: &mut Self::Context) {
        // An event can wait in the mailbox while Companion closes. It must not undo the reset in
        // `protocol_lost`.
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
}

impl Handler<Connect> for AppleTvActor {
    type Result = ();

    fn handle(&mut self, _: Connect, ctx: &mut Self::Context) {
        // A Remote wants the device, for example after it woke. An open connection can have
        // missed changes, or the Apple TV does not answer on it.
        let connected = self.status == DeviceStatus::Connected;
        self.start_connect(ctx);
        if connected {
            self.refresh(ctx, "connect asked");
        }
    }
}

impl Handler<Disconnect> for AppleTvActor {
    type Result = ();

    fn handle(&mut self, _: Disconnect, ctx: &mut Self::Context) {
        self.want = false;
        self.disconnects.fetch_add(1, Ordering::Relaxed);
        // The other timers stop at the end of the wait: a connect that is asked for during the
        // wait keeps the connection and needs them.
        if let Some(handle) = self.timers.reconnect.take() {
            ctx.cancel_future(handle);
        }
        // Without a connection no command is being sent. `close` also stops a running connect.
        if self.status != DeviceStatus::Connected {
            self.disconnect(ctx);
            return;
        }
        // A command that holds the command lock, for example power off before standby, is sent
        // first. A command takes the lock when it comes, if no other command waits.
        let lock = self.cmd_lock.clone();
        let disconnects = self.disconnect_count();
        ctx.spawn(
            async move {
                tokio::time::timeout(DISCONNECT_WAIT, lock.lock_owned())
                    .await
                    .ok()
            }
            .into_actor(self)
            .map(move |guard, act, ctx| {
                drop(guard);
                // A connect that was asked for meanwhile keeps the connection. A later
                // `Disconnect` has its own wait.
                if !act.want && act.disconnect_count() == disconnects {
                    act.disconnect(ctx);
                }
            }),
        );
    }
}

impl AppleTvActor {
    /// Close the connection that is not wanted anymore.
    fn disconnect(&mut self, ctx: &mut Context<Self>) {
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
}

impl Handler<RemoteAddressChanged> for AppleTvActor {
    type Result = ();

    /// Show the shown image again with the new address. Without a URL before, use the image
    /// seen before for the item: its URL could not be built.
    fn handle(&mut self, _: RemoteAddressChanged, _: &mut Self::Context) {
        // With a listen address, the URL does not use the Remote address.
        if self.ctx.http_address.is_some() {
            return;
        }
        let shown = self.s.artwork_url.is_some();
        let (name, item, kept) = match &self.shown_file {
            Some(name) if shown => (name.clone(), self.s.artwork_item, self.s.artwork_kept),
            // Like `update_artwork`, but also without a connection, as in the case above: an
            // image from the cache only for a playing item with images that the driver fetches.
            None if !shown
                && self.s.artwork_fetch
                && self.s.state.is_some()
                && self.s.has_item_key() =>
            {
                let Some(name) = self.cached_art(self.s.item_key()) else {
                    return;
                };
                (name, self.s.item_seq, false)
            }
            _ => return,
        };
        if self.show_file(name, item) {
            self.s.artwork_kept = kept;
        }
    }
}

impl Handler<SiriModeChanged> for AppleTvActor {
    type Result = ();

    fn handle(&mut self, _: SiriModeChanged, _: &mut Self::Context) {
        let Some(tv) = &self.tv else { return };
        // Like at connect: in MRP mode also true while MRP joins.
        let siri = siri_available(tv, self.ctx.siri_mode()) || self.joining();
        if self.s.siri != siri {
            self.s.siri = siri;
            self.emit(Dirty::CONNECTION);
        }
    }
}

impl Handler<Stop> for AppleTvActor {
    type Result = ();

    fn handle(&mut self, msg: Stop, ctx: &mut Self::Context) {
        self.want = false;
        self.remove_cache = msg.remove_cache;
        ctx.stop();
    }
}

#[cfg(test)]
impl Handler<super::SaveCacheNow> for AppleTvActor {
    type Result = ();

    fn handle(&mut self, _: super::SaveCacheNow, _: &mut Self::Context) {
        self.save_cache();
    }
}

impl Handler<UpdateConfig> for AppleTvActor {
    type Result = ();

    fn handle(&mut self, msg: UpdateConfig, ctx: &mut Self::Context) {
        let cfg = msg.0;
        let reconnect = cfg.credentials != self.cfg.credentials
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

impl Handler<Command> for AppleTvActor {
    // Answered inside `handle`. A future answer can be lost when a `Stop` comes in the same
    // mailbox run.
    type Result = Result<(), ServiceError>;

    fn handle(&mut self, mut msg: Command, ctx: &mut Self::Context) -> Self::Result {
        let reply = msg.reply.take();
        let result = self.command(msg, reply.as_ref().map(|r| &r.ws_id), ctx);
        // The futures that the command spawned run only after `handle` returns, so this comes
        // before any event of the command. The controller handles both in order.
        if result.is_ok()
            && let Some(reply) = reply
        {
            self.controller.do_send(DeviceEvent::Accepted(reply));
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
        ctx: &mut Context<Self>,
    ) -> Result<(), ServiceError> {
        // `stop_send`, invalid parameters, unlisted shuffle or repeat and unknown voice commands
        // are answered before a connect starts.
        if msg.kind == EntityKind::Remote && msg.cmd_id == IntgRemoteCommand::StopSend.as_ref() {
            self.stop.send_modify(|n| *n = n.wrapping_add(1));
            debug!("[{}] stop_send: commands stopped", self.cfg.name);
            return Ok(());
        }
        if msg.kind == EntityKind::VoiceAssistant {
            return match msg.cmd_id.as_str() {
                "voice_start" => self.voice_start(msg.params.as_ref(), remote, ctx),
                _ => Err(ServiceError::NotSupported(msg.cmd_id)),
            };
        }
        let run = Self::parse(&msg)?;
        self.refuse_unlisted(&run)?;
        self.connect_for_command(ctx);
        // `stop_send` stops only long remote runs, so a single press is never lost.
        let epoch = (msg.kind == EntityKind::Remote && run.is_long()).then(|| *self.stop.borrow());
        let start = Start {
            queued: Instant::now(),
            epoch,
            disconnects: self.disconnect_count(),
            again: false,
            running: false,
        };
        self.start_run(msg, run, start, ctx)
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
    fn connect_for_command(&mut self, ctx: &mut Context<Self>) {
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
    fn start_run(
        &mut self,
        msg: Command,
        run: remote::RemoteRun,
        start: Start,
        ctx: &mut Context<Self>,
    ) -> Result<(), ServiceError> {
        // A command can come right after the Remote wakes up, while the connect still runs.
        let connecting = self.running_connect();
        if self.tv.is_none() && connecting.is_none() {
            return Err(not_connected(self.status));
        }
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
        let fut = async move {
            connect_ended(connecting, JoinWait::Deadline).await;
            match held {
                Some(guard) => guard,
                None => lock.lock_owned().await,
            }
        }
        .into_actor(self)
        .then(move |guard, act, _| {
            if !at_once {
                act.waiting_cmds -= 1;
            }
            // A `Disconnect` after the command waits for it if it runs (see `Start::running`).
            // Other commands from before a `Disconnect` or a reconnect for a new configuration
            // are not sent.
            let check = Start {
                running: at_once && act.status == DeviceStatus::Connected,
                ..start
            };
            if let Some(reason) = act.skip_reason(check) {
                info!("[{}] {} not sent: {reason}", act.cfg.name, msg.cmd_id);
                return Either::Left(fut::ready(()));
            }
            let generation = act.generation;
            let check = Start {
                running: act.status == DeviceStatus::Connected,
                ..check
            };
            Either::Right(
                act.run_command(&msg, &run, guard, check)
                    .then(move |end, act, _| match end.first_error {
                        None => Either::Left(fut::ready(())),
                        // The lock is kept, so a later command cannot run before this one.
                        Some(e) => {
                            Either::Right(act.send_again(msg, run, check, generation, e, end.guard))
                        }
                    }),
            )
        });
        ctx.spawn(fut);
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

    /// Send a command once more that was not sent, holding `guard`. It waits
    /// [`SEND_AGAIN_DELAY`], so that the actor has seen the closed connection, and then for the
    /// reconnect. Only a new connection can help: without a connect and with the handle of the
    /// first try (`generation`), it is not sent again. `error` is the error of the first try,
    /// for the log.
    fn send_again(
        &self,
        msg: Command,
        run: remote::RemoteRun,
        start: Start,
        generation: u64,
        error: ServiceError,
        guard: tokio::sync::OwnedMutexGuard<()>,
    ) -> fut::LocalBoxActorFuture<Self, ()> {
        let start = Start {
            again: true,
            ..start
        };
        tokio::time::sleep(SEND_AGAIN_DELAY)
            .into_actor(self)
            .then(move |(), act, ctx| {
                if let Some(reason @ (Skip::Stopped | Skip::Disconnect)) = act.skip_reason(start) {
                    info!("[{}] {} not sent: {reason}", act.cfg.name, msg.cmd_id);
                    return fut::ready(()).boxed_local();
                }
                // The Remote does not want the device now.
                if !act.want {
                    warn!(
                        "[{}] {} failed: {error} (device not wanted)",
                        act.cfg.name, msg.cmd_id
                    );
                    return fut::ready(()).boxed_local();
                }
                act.connect_for_command(ctx);
                let connecting = act.running_connect();
                if connecting.is_none() {
                    // No connect starts after a pairing error.
                    if act.tv.is_none() {
                        let e = not_connected(act.status);
                        warn!("[{}] {} failed: {e}", act.cfg.name, msg.cmd_id);
                        return fut::ready(()).boxed_local();
                    }
                    if act.generation == generation {
                        warn!(
                            "[{}] {} failed: {error} (no new connection)",
                            act.cfg.name, msg.cmd_id
                        );
                        return fut::ready(()).boxed_local();
                    }
                }
                info!("[{}] {} not sent, sending again", act.cfg.name, msg.cmd_id);
                async move { connect_ended(connecting, JoinWait::Deadline).await }
                    .into_actor(act)
                    .then(move |(), act, _| {
                        match act.skip_reason(start) {
                            // The user asked for the stop, the disconnect or the new
                            // configuration, so it is no failure.
                            Some(reason @ (Skip::Stopped | Skip::Disconnect)) => {
                                info!("[{}] {} not sent: {reason}", act.cfg.name, msg.cmd_id);
                                return fut::ready(()).boxed_local();
                            }
                            _ if !act.want => {
                                warn!(
                                    "[{}] {} failed: {error} (device not wanted)",
                                    act.cfg.name, msg.cmd_id
                                );
                                return fut::ready(()).boxed_local();
                            }
                            Some(reason @ Skip::TooLate) => {
                                warn!(
                                    "[{}] {} failed: {error} ({reason})",
                                    act.cfg.name, msg.cmd_id
                                );
                                return fut::ready(()).boxed_local();
                            }
                            None => {}
                        }
                        act.run_command(&msg, &run, guard, start)
                            .map(|_, _, _| ())
                            .boxed_local()
                    })
                    .boxed_local()
            })
            .boxed_local()
    }

    /// Log the error of a command. `send_again`: it is sent once more, so it is only info.
    fn log_failure(&self, cmd_id: &str, e: &ServiceError, send_again: bool) {
        match e {
            // The device refused it in its current state, or the item is gone, for example
            // from Up Next.
            e if e.is_refusal() => info!("[{}] {cmd_id} not run: {e}", self.cfg.name),
            _ if send_again => info!("[{}] {cmd_id} failed: {e}", self.cfg.name),
            _ => warn!("[{}] {cmd_id} failed: {e}", self.cfg.name),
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
}

/// Why a command is not sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Skip {
    Stopped,
    /// A [`Disconnect`] or a reconnect for a new configuration came after the command, and the
    /// command is not [`Start::running`].
    Disconnect,
    TooLate,
}

impl std::fmt::Display for Skip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Stopped => "stopped by stop_send",
            Self::Disconnect => "disconnect or new configuration",
            Self::TooLate => "waited too long",
        })
    }
}

/// The wait at `step` in [`MISSING_RETRY_STEPS`]. The last wait repeats.
fn missing_retry_wait(step: usize) -> Duration {
    MISSING_RETRY_STEPS[step.min(MISSING_RETRY_STEPS.len() - 1)]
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

/// When a command was queued, its `stop_send` epoch, the [`AppleTvActor::disconnects`] count
/// then, and whether it is sent again.
#[derive(Clone, Copy)]
struct Start {
    queued: Instant,
    epoch: Option<u64>,
    disconnects: u64,
    again: bool,
    /// Its run started while connected. A [`Disconnect`] waits for it and does not skip it:
    /// `want` decides about a second try. A command that took the command lock while connected
    /// is not skipped before its run either.
    running: bool,
}

/// Error text for a Siri session whose connect failed on the pairing. `None` keeps the text of
/// [`siri_event`].
fn auth_error_text(
    status: DeviceStatus,
    chunks: &Result<Option<u32>, ratv::Error>,
) -> Option<&'static str> {
    (status == DeviceStatus::AuthError && matches!(chunks, Err(ratv::Error::NotConnected(_))))
        .then_some(PAIRING_INVALID)
}

/// Error for a command without a connection.
fn not_connected(status: DeviceStatus) -> ServiceError {
    if status == DeviceStatus::AuthError {
        ServiceError::ServiceUnavailable(PAIRING_INVALID.into())
    } else {
        ServiceError::NotConnected
    }
}

/// Resolves when a `stop_send` came after `epoch`. Without `epoch` it never resolves.
async fn stopped(mut rx: watch::Receiver<u64>, epoch: Option<u64>) {
    let Some(epoch) = epoch else {
        return std::future::pending().await;
    };
    if rx.wait_for(|n| *n != epoch).await.is_err() {
        // The actor is gone, and its futures with it.
        std::future::pending::<()>().await;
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
    /// Plan and run a command. `guard` is held until the results are applied, and is returned.
    /// A `stop_send` after `start.epoch` stops the run; without it the run cannot be stopped.
    /// Sets [`RunEnd::first_error`] if nothing of a first try was sent (no connection, or see
    /// [`exec_all`]), a new connection can help and there is time left. That error is then
    /// logged at info, not warn.
    fn run_command(
        &mut self,
        msg: &Command,
        run: &remote::RemoteRun,
        guard: tokio::sync::OwnedMutexGuard<()>,
        start: Start,
    ) -> impl ActorFuture<Self, Output = RunEnd> + use<> {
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
                self.plan(run).map(|calls| (tv, calls))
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
        let fut = async move {
            // `missing`: the handle has no client for the protocol of the call.
            // `timed_out`: no answer, or the Apple TV does not read.
            let (result, unsent, missing, timed_out) = match prepared {
                // Dropping the run releases held keys.
                Ok((tv, calls)) => tokio::select! {
                    r = exec_all(&tv, calls) => match r {
                        Ok(()) => (Ok(true), false, false, false),
                        Err(e) => {
                            let missing = matches!(e.error, ratv::Error::NotConnected(_));
                            let timed_out = crate::errors::timed_out(&e.error);
                            (Err(ServiceError::from(e.error)), e.unsent, missing, timed_out)
                        }
                    },
                    () = stopped(stop, epoch) => (Ok(false), false, false, false),
                },
                Err(e) => (Err(e), no_tv, false, false),
            };
            (result, unsent, missing, timed_out, guard)
        };
        let cmd_id = msg.cmd_id.clone();
        fut.into_span(self).map(
            move |(result, unsent, missing, timed_out, guard), act, ctx| {
                let stays_missing = stays_missing(
                    missing,
                    act.generation == generation && act.tv.is_some(),
                    act.joining(),
                );
                let send_again = sends_again(unsent, stays_missing, start, start.queued.elapsed());
                let result = match result {
                    Ok(true) => Ok(()),
                    Ok(false) => {
                        info!("[{}] {cmd_id} stopped by stop_send", act.cfg.name);
                        // The device state after a partial run is not known.
                        Err(ServiceError::ServiceUnavailable("stopped".into()))
                    }
                    Err(e) => {
                        act.log_failure(&cmd_id, &e, send_again);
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
                if !ok {
                    let first_error = result.err().filter(|_| send_again);
                    return RunEnd { first_error, guard };
                }
                if let Some(id) = account {
                    act.s.current_account = Some(id);
                    act.emit(Dirty::ACCOUNTS);
                }
                if let Some(id) = launched {
                    act.s.launched_app = Some(id);
                    act.launched_at = Some(Instant::now());
                    act.emit(Dirty::APP);
                }
                RunEnd {
                    first_error: None,
                    guard,
                }
            },
        )
    }
}

impl Handler<Browse> for AppleTvActor {
    type Result = Result<uc_api::intg::ws::BrowseMediaResponseMsgData, ServiceError>;

    fn handle(&mut self, msg: Browse, _: &mut Self::Context) -> Self::Result {
        browse::browse(&self.s, msg.media_id.as_deref(), &msg.paging)
    }
}

impl Handler<AudioChunk> for AppleTvActor {
    type Result = ();

    fn handle(&mut self, msg: AudioChunk, _: &mut Self::Context) {
        let Some(siri) = &mut self.siri else {
            debug!(
                "[{}] audio for unknown session {}",
                self.cfg.name, msg.session_id
            );
            return;
        };
        if siri.session_id != msg.session_id || siri.ws_id != msg.ws_id {
            debug!(
                "[{}] audio for another session {}",
                self.cfg.name, msg.session_id
            );
            return;
        }
        let end = msg.data.is_empty();
        siri.note_chunk(end);
        if siri.audio.try_send(msg.data).is_err() {
            warn!("[{}] Siri audio queue full, chunk dropped", self.cfg.name);
        }
        if end {
            // Dropping the sender also ends the session if the end marker was dropped.
            self.drop_siri(SiriDrop::Done);
        }
    }
}

/// Start the retry window at the first call. Returns `false` when the window is over.
fn retry_window_open(end: &mut Option<Instant>, now: Instant) -> bool {
    now < *end.get_or_insert(now + NETWORK_RETRY_TIMEOUT)
}

/// The end of a window that still runs, else `None`.
fn running_window(end: Option<Instant>, now: Instant) -> Option<Instant> {
    end.filter(|end| now < *end)
}

/// Base URL of the HTTP server at `port`. The address is the first of:
/// - `http_address`, the address the server listens on;
/// - `remote`, the local address that the Remote connected to;
/// - the local address on the network of `device`. No packet is sent: connect only selects it.
///
/// A Remote or local address that is unspecified or link-local IPv6 is not used: for link-local,
/// the URL would need the zone of the Remote.
fn http_base(
    http_address: Option<IpAddr>,
    remote: Option<IpAddr>,
    device: Option<IpAddr>,
    ipv6: bool,
    port: u16,
) -> Option<String> {
    let usable = |ip: &IpAddr| {
        !ip.is_unspecified() && !matches!(ip, IpAddr::V6(v6) if v6.is_unicast_link_local())
    };
    let remote = remote.map(|ip| ip.to_canonical()).filter(usable);
    let ip = http_address.or(remote).or_else(|| {
        let device = device?;
        // An IPv6 address only if the server listens on `::`.
        let any = match device {
            IpAddr::V6(_) if ipv6 => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
            _ => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        };
        let socket = UdpSocket::bind((any, 0)).ok()?;
        socket.connect(SocketAddr::new(device, 9)).ok()?;
        Some(socket.local_addr().ok()?.ip()).filter(usable)
    })?;
    Some(format!("http://{}", SocketAddr::new(ip, port)))
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::config_store::ConfigStore;
    use crate::entities::SensorKind;
    use crate::server::ArtworkStore;
    use crate::test_support::until_async_within;
    use std::sync::Mutex;
    use std::sync::atomic::AtomicU8;

    #[test]
    fn device_span_only_with_debug_logs() {
        use tracing_subscriber::layer::SubscriberExt;
        let with = |filter: &str| {
            tracing_subscriber::registry().with(tracing_subscriber::EnvFilter::new(filter))
        };
        tracing::subscriber::with_default(with("info"), || {
            assert!(device_span("Apple TV").is_disabled());
        });
        tracing::subscriber::with_default(with("info,uc_intg_appletv=debug"), || {
            let span = device_span("Apple TV");
            assert!(!span.is_disabled());
            assert_eq!(Some("device"), span.metadata().map(tracing::Metadata::name));
        });
    }

    #[test]
    fn cache_with_a_missing_list_loads() {
        let cache: DeviceCache =
            serde_json::from_str(r#"{"apps":[{"bundle_id":"com.example","name":"App"}]}"#)
                .expect("cache");
        assert_eq!(1, cache.apps.len());
        assert_eq!(0, cache.airplay_devices.len());
        let empty: DeviceCache = serde_json::from_str("{}").expect("cache");
        assert_eq!(0, empty.apps.len());
    }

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
    fn http_base_address() {
        let lo = IpAddr::from([127, 0, 0, 1]);
        let fixed = IpAddr::from([192, 0, 2, 9]);
        let base = |a, d, v6| http_base(a, None, d, v6, 8080);
        assert_eq!(
            Some("http://192.0.2.9:8080".into()),
            base(Some(fixed), Some(lo), false)
        );
        assert_eq!(
            Some("http://127.0.0.1:8080".into()),
            base(None, Some(lo), false)
        );
        assert_eq!(None, base(None, None, false));
        let lo6 = IpAddr::V6(Ipv6Addr::LOCALHOST);
        assert_eq!(None, base(None, Some(lo6), false), "server not on ::");
        // Some test hosts have no IPv6.
        if UdpSocket::bind((lo6, 0)).is_ok() {
            assert_eq!(
                Some("http://[::1]:8080".into()),
                base(None, Some(lo6), true)
            );
        }
    }

    #[test]
    fn http_base_uses_the_remote_address() {
        let fixed = IpAddr::from([192, 0, 2, 9]);
        let remote = IpAddr::from([192, 0, 2, 20]);
        let v6_device = Some(IpAddr::from(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1)));
        let base = |a, r| http_base(a, r, v6_device, false, 8080);
        assert_eq!(
            Some("http://192.0.2.9:8080".into()),
            base(Some(fixed), Some(remote)),
            "listen address first"
        );
        assert_eq!(
            Some("http://192.0.2.20:8080".into()),
            base(None, Some(remote))
        );
        let mapped = IpAddr::V6(Ipv4Addr::new(192, 0, 2, 20).to_ipv6_mapped());
        assert_eq!(
            Some("http://192.0.2.20:8080".into()),
            base(None, Some(mapped))
        );
        let link_local = IpAddr::from(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1));
        // IPv6 device with the server on 0.0.0.0: no local address is found.
        assert_eq!(None, base(None, Some(link_local)), "link-local is skipped");
        assert_eq!(None, base(None, Some(IpAddr::from([0, 0, 0, 0]))));
        let global6 = IpAddr::from(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 0x20));
        assert_eq!(
            Some("http://[2001:db8::20]:8080".into()),
            base(None, Some(global6))
        );
    }

    #[actix::test]
    async fn new_remote_address_rebuilds_the_artwork_url() {
        let actor = idle_actor("art-remote", None);
        let url = |actor: &Addr<AppleTvActor>| {
            actor.send(Run(|act: &mut AppleTvActor| act.s.artwork_url.clone()))
        };
        actor
            .send(Run(|act: &mut AppleTvActor| {
                act.cfg.address = None;
                act.s.state = Some(PlaybackState::Playing);
                act.s.artwork_fetch = true;
                act.s.title = Some("Movie".into());
                act.s.item_seq = 1;
                let key = act.s.item_key();
                let name = act
                    .ctx
                    .artwork
                    .save(&act.key, "art", Some("image/png"), Bytes::new());
                act.item_art.remember(key, name.clone());
                // No address yet: the image could not be shown.
                assert!(!act.show_file(name, 1));
                assert!(act.ctx.set_remote_ip(IpAddr::from([192, 0, 2, 20])));
            }))
            .await
            .expect("send");
        actor.send(RemoteAddressChanged).await.expect("send");
        let first = url(&actor)
            .await
            .expect("send")
            .expect("cached image shown");
        assert!(first.starts_with("http://192.0.2.20:0/artwork/"), "{first}");

        actor
            .send(Run(|act: &mut AppleTvActor| {
                // The shown image keeps its item and its kept flag.
                act.s.artwork_item = 0;
                act.s.artwork_kept = true;
                assert!(act.ctx.set_remote_ip(IpAddr::from([192, 0, 2, 21])));
            }))
            .await
            .expect("send");
        actor.send(RemoteAddressChanged).await.expect("send");
        let (second, item, kept) = actor
            .send(Run(|act: &mut AppleTvActor| {
                let s = &act.s;
                (s.artwork_url.clone(), s.artwork_item, s.artwork_kept)
            }))
            .await
            .expect("send");
        let second = second.expect("image");
        assert!(
            second.starts_with("http://192.0.2.21:0/artwork/"),
            "{second}"
        );
        assert_eq!((0, true), (item, kept));

        // A device URL is not a file of the driver: it stays.
        actor
            .send(Run(|act: &mut AppleTvActor| {
                act.shown_file = None;
                act.s.artwork_url = Some("https://cdn.example/a.jpg".into());
                assert!(act.ctx.set_remote_ip(IpAddr::from([192, 0, 2, 22])));
            }))
            .await
            .expect("send");
        actor.send(RemoteAddressChanged).await.expect("send");
        let cdn = url(&actor).await.expect("send");
        assert_eq!(Some("https://cdn.example/a.jpg".into()), cdn);

        // An IPv4 address that comes as IPv6 is stored as IPv4.
        actor
            .send(Run(|act: &mut AppleTvActor| {
                let mapped = |ip: Ipv4Addr| IpAddr::V6(ip.to_ipv6_mapped());
                let lan = Ipv4Addr::new(192, 0, 2, 23);
                assert!(act.ctx.set_remote_ip(mapped(lan)));
                assert_eq!(Some(IpAddr::V4(lan)), act.ctx.remote_ip());
                assert!(!act.ctx.set_remote_ip(IpAddr::V4(lan)), "same address");
                assert!(
                    !act.ctx.set_remote_ip(mapped(Ipv4Addr::LOCALHOST)),
                    "loopback"
                );
            }))
            .await
            .expect("send");
    }

    /// A key press: check the command and plan its calls.
    #[actix::test]
    async fn alloc_command_parse_and_plan() {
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
    }

    /// A new position: build the attributes of all entities and send them to the controller.
    #[actix::test]
    async fn alloc_position_emit() {
        let actor = idle_actor("alloc-emit", None);
        let allocs = actor
            .send(Run(|act: &mut AppleTvActor| {
                act.s.power = Power::On;
                act.s.state = Some(PlaybackState::Playing);
                act.s.rate = Some(1.0);
                act.s.duration = Some(200.0);
                let mut elapsed = 0.0;
                crate::util::alloc_count::measure(|| {
                    elapsed += 1.0;
                    act.s.elapsed = Some(elapsed);
                    act.s.elapsed_timestamp = Some(now());
                    act.emit(Dirty::POSITION);
                })
                .1
            }))
            .await
            .expect("send");
        // The list of changes with the media player attributes, and the message to the
        // controller.
        assert!(
            (1..=6).contains(&allocs.blocks) && allocs.bytes <= 1150,
            "{allocs:?}"
        );
    }

    /// A new item: build the artwork URL with the cached base and send the image.
    #[actix::test]
    async fn alloc_artwork_url() {
        let actor = idle_actor("alloc-artwork", Some(IpAddr::from([192, 0, 2, 9])));
        let allocs = actor
            .send(Run(|act: &mut AppleTvActor| {
                act.s.power = Power::On;
                act.s.state = Some(PlaybackState::Playing);
                let save = |act: &AppleTvActor, id: &str| {
                    act.ctx.artwork.save(
                        &act.key,
                        id,
                        Some("image/png"),
                        Bytes::from_static(b"png"),
                    )
                };
                let first = save(act, "art1");
                assert!(act.show_file(first, 1));
                let second = save(act, "art2");
                let path = format!("/artwork/{}/{second}", act.key);
                // The names are made before the measure: the actor keeps the shown name.
                let mut names = vec![second; crate::util::alloc_count::RUNS as usize + 1];
                let mut item = 1;
                let allocs = crate::util::alloc_count::measure(|| {
                    item += 1;
                    let name = names.pop().expect("name");
                    assert!(act.show_file(name, item));
                })
                .1;
                let url = act.s.artwork_url.as_deref().expect("url");
                assert!(
                    url.starts_with("http://192.0.2.9:0/") && url.ends_with(&path),
                    "{url}"
                );
                allocs
            }))
            .await
            .expect("send");
        // The URL, and the attributes and the event of the image.
        assert!(allocs.blocks <= 9 && allocs.bytes <= 1320, "{allocs:?}");
    }

    #[actix::test]
    async fn listen_address_ignores_the_remote_address() {
        let actor = idle_actor("art-listen", Some(IpAddr::from([192, 0, 2, 9])));
        let url = actor
            .send(Run(|act: &mut AppleTvActor| {
                let name = act
                    .ctx
                    .artwork
                    .save(&act.key, "art", Some("image/png"), Bytes::new());
                assert!(act.show_file(name, 1));
                assert!(act.ctx.set_remote_ip(IpAddr::from([192, 0, 2, 20])));
                act.s.artwork_url.clone()
            }))
            .await
            .expect("send");
        actor.send(RemoteAddressChanged).await.expect("send");
        let after = actor
            .send(Run(|act: &mut AppleTvActor| act.s.artwork_url.clone()))
            .await
            .expect("send");
        assert_eq!(url, after);
        let url = url.expect("image");
        assert!(url.starts_with("http://192.0.2.9:0/artwork/"), "{url}");
    }

    /// Drops all device events.
    struct NoController;

    impl Actor for NoController {
        type Context = Context<Self>;
    }

    impl Handler<DeviceEvent> for NoController {
        type Result = ();
        fn handle(&mut self, _: DeviceEvent, _: &mut Context<Self>) {}
    }

    /// Keeps the assistant events: the Remote connection, and the error text or the kind of the
    /// event.
    #[derive(Default)]
    struct AssistantEvents(Vec<(String, String)>);

    impl Actor for AssistantEvents {
        type Context = Context<Self>;
    }

    impl Handler<DeviceEvent> for AssistantEvents {
        type Result = ();
        fn handle(&mut self, msg: DeviceEvent, _: &mut Context<Self>) {
            if let DeviceEvent::Assistant { ws_id, event } = msg {
                let text = match event {
                    AssistantEvent::Error { data, .. } => data.message,
                    AssistantEvent::Ready { .. } => "ready".into(),
                    AssistantEvent::Finished { .. } => "finished".into(),
                    _ => "other".into(),
                };
                self.0.push((ws_id.to_string(), text));
            }
        }
    }

    /// Returns the events so far.
    #[derive(Message)]
    #[rtype(result = "Vec<(String, String)>")]
    struct Events;

    impl Handler<Events> for AssistantEvents {
        type Result = MessageResult<Events>;
        fn handle(&mut self, _: Events, _: &mut Context<Self>) -> Self::Result {
            MessageResult(self.0.clone())
        }
    }

    /// An actor that is not connected. It does not connect until it gets `Connect`.
    fn idle_actor(name: &str, http_address: Option<IpAddr>) -> Addr<AppleTvActor> {
        idle_actor_with(name, http_address, NoController.start().recipient())
    }

    /// [`idle_actor`] that sends its events to `controller`.
    fn idle_actor_with(
        name: &str,
        http_address: Option<IpAddr>,
        controller: Recipient<DeviceEvent>,
    ) -> Addr<AppleTvActor> {
        let dir = std::env::temp_dir().join(format!(
            "uc-intg-appletv-actor-{name}-{}",
            std::process::id()
        ));
        let ctx = Arc::new(DeviceContext {
            client_name: "test".into(),
            http_address,
            http_ipv6: false,
            http_port: 0,
            store: ConfigStore::new(&dir),
            artwork: ArtworkStore::new(dir.join("artwork")),
            siri_mode: AtomicU8::new(0),
            remote_ip: Mutex::default(),
        });
        let cfg = crate::config_store::tests::device();
        AppleTvActor::new(
            cfg.key.as_str().into(),
            cfg,
            DeviceCache::default(),
            ctx,
            controller,
        )
        .start()
    }

    /// Makes the actor ignore the result of its running connect, so that a voice start that
    /// waits for the connect keeps waiting. Returns `true` if the actor is connecting.
    pub(crate) async fn hold_connect(actor: &Addr<AppleTvActor>) -> bool {
        let hold = Run(|act: &mut AppleTvActor| {
            act.attempt += 1;
            act.status == DeviceStatus::Connecting
        });
        actor.send(hold).await.expect("send")
    }

    /// Returns `true` if the actor holds a Siri session.
    pub(crate) async fn holds_siri(actor: &Addr<AppleTvActor>) -> bool {
        let siri = Run(|act: &mut AppleTvActor| act.siri.is_some());
        actor.send(siri).await.expect("send")
    }

    /// Sets the flag when it is dropped.
    struct DropFlag(Arc<AtomicBool>);

    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }

    /// Where a test task is kept.
    #[derive(Clone, Copy)]
    enum Slot {
        NowPlaying,
        Missing,
        FirstState,
        Reconnect,
        Connect,
        MissingTry,
    }

    /// Keeps a task that does not end in a slot. The flag is set when the task is stopped.
    #[derive(Message)]
    #[rtype(result = "()")]
    struct Task(Slot, Arc<AtomicBool>);

    impl Handler<Task> for AppleTvActor {
        type Result = ();
        fn handle(&mut self, msg: Task, ctx: &mut Context<Self>) {
            let flag = DropFlag(msg.1);
            match msg.0 {
                Slot::NowPlaying => {
                    let stream = futures::stream::poll_fn(move |_| {
                        let _ = &flag;
                        std::task::Poll::<Option<Connect>>::Pending
                    });
                    let h = spawn_stream(ctx, stream);
                    replace_handle(ctx, &mut self.timers.now_playing, h);
                }
                Slot::Missing => {
                    let task = async move {
                        let _flag = flag;
                        std::future::pending::<()>().await;
                    };
                    self.timers.missing = Some(ctx.spawn(task.into_actor(self)));
                    // Own limit: the retry window does not end in the test.
                    self.missing_network_end = Some(Instant::now() + LONG);
                }
                Slot::FirstState => {
                    let task = async move {
                        let _flag = flag;
                        std::future::pending::<()>().await;
                    };
                    self.timers.first_state = Some(ctx.spawn(task.into_actor(self)));
                }
                Slot::Reconnect => {
                    let task = async move {
                        let _flag = flag;
                        std::future::pending::<()>().await;
                    };
                    self.timers.reconnect = Some(ctx.spawn(task.into_actor(self)));
                }
                Slot::Connect => {
                    let task = async move {
                        let _flag = flag;
                        std::future::pending::<()>().await;
                    };
                    self.timers.connect = Some(ctx.spawn(task.into_actor(self)));
                }
                Slot::MissingTry => {
                    let task = async move {
                        let _flag = flag;
                        std::future::pending::<()>().await;
                    };
                    self.timers.missing_try = Some(ctx.spawn(task.into_actor(self)));
                }
            }
        }
    }

    /// Runs a step of the actor and returns `missing_network_end.is_some()`.
    #[derive(Message)]
    #[rtype(result = "bool")]
    enum Step {
        Close,
        CancelTimers,
        HandleTimers,
        StopMissing,
        LostConnection,
        WantAgain,
        StartMissing,
        ScheduleMissing,
        FirstStateWait,
        /// Ends the first state wait of the generation before the current one.
        FirstStateDoneOld,
        FirstStateDone,
        CommandTimedOut,
        PairingFailed,
        ConnectFailed,
        Nothing,
    }

    impl Handler<Step> for AppleTvActor {
        type Result = bool;
        fn handle(&mut self, msg: Step, ctx: &mut Context<Self>) -> bool {
            match msg {
                Step::Close => self.close(ctx),
                Step::CancelTimers => self.cancel_timers(ctx),
                Step::HandleTimers => self.cancel_handle_timers(ctx),
                Step::StopMissing => self.stop_missing(&ratv::Error::NoEndpoints, false, ctx),
                Step::LostConnection => self.lost_connection(ctx),
                Step::WantAgain => self.want_again(ctx),
                Step::StartMissing => self.start_missing(None, ctx),
                Step::ScheduleMissing => self.schedule_missing(ctx),
                Step::FirstStateWait => self.first_state_wait(true, ctx),
                Step::FirstStateDoneOld => {
                    self.first_state_done(self.generation.wrapping_sub(1), true, ctx);
                }
                Step::FirstStateDone => self.first_state_done(self.generation, true, ctx),
                Step::CommandTimedOut => self.command_timed_out(ctx),
                Step::PairingFailed => self.pairing_failed(ctx),
                Step::ConnectFailed => self.connect_failed(ctx),
                Step::Nothing => {}
            }
            self.missing_network_end.is_some()
        }
    }

    /// Start a task in `slot`. Returns its flag.
    async fn task(actor: &Addr<AppleTvActor>, slot: Slot) -> Arc<AtomicBool> {
        let flag = Arc::new(AtomicBool::new(false));
        actor
            .send(Task(slot, Arc::clone(&flag)))
            .await
            .expect("send");
        flag
    }

    /// Run `step`, then let the actor drop the stopped tasks.
    async fn step(actor: &Addr<AppleTvActor>, step: Step) -> bool {
        let r = actor.send(step).await.expect("send");
        actor.send(Step::Nothing).await.expect("send");
        r
    }

    #[actix::test]
    async fn streams_stop_on_replace_close_and_cancel() {
        let actor = idle_actor("streams", None);
        let old = task(&actor, Slot::NowPlaying).await;
        let new = task(&actor, Slot::NowPlaying).await;
        let _ = step(&actor, Step::Nothing).await;
        assert!(old.load(Ordering::Relaxed), "replaced stream stopped");
        assert!(!new.load(Ordering::Relaxed));
        let _ = step(&actor, Step::Close).await;
        assert!(new.load(Ordering::Relaxed), "close stops the stream");
        let next = task(&actor, Slot::NowPlaying).await;
        let _ = step(&actor, Step::CancelTimers).await;
        assert!(
            next.load(Ordering::Relaxed),
            "cancel_timers stops the stream"
        );
    }

    #[actix::test]
    async fn first_state_wait_stops_on_close_cancel_handle_and_restart() {
        let actor = idle_actor("first state", None);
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
    }

    /// Only `close` stops a running connect and a running try of the missing protocols.
    #[actix::test]
    async fn connect_and_missing_try_stop_only_on_close() {
        let actor = idle_actor("connect tasks", None);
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
    }

    /// A missing `session_id` and one with a wrong type or value give different texts.
    #[test]
    fn voice_session_id_missing_or_invalid() {
        let id = |v: Value| voice_session_id(v.as_object());
        let missing = Err(ServiceError::BadRequest(
            "Missing parameter: session_id".into(),
        ));
        let invalid = Err(ServiceError::BadRequest(
            "Invalid parameter: session_id".into(),
        ));
        assert_eq!(missing, voice_session_id(None));
        assert_eq!(missing, id(serde_json::json!({})));
        assert_eq!(Ok(5), id(serde_json::json!({ "session_id": 5 })));
        for bad in [
            serde_json::json!("5"),
            serde_json::json!(-1),
            serde_json::json!(u64::from(u32::MAX) + 1),
            Value::Null,
        ] {
            assert_eq!(invalid, id(serde_json::json!({ "session_id": bad })));
        }
    }

    #[test]
    fn siri_needs_names_the_protocol_of_the_mode() {
        assert_eq!("Siri needs Companion or MRP", siri_needs(SiriMode::Auto));
        assert!(!siri_needs(SiriMode::Mrp).contains("Companion"));
        assert!(siri_needs(SiriMode::Mrp).contains(SiriMode::Mrp.label()));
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

    /// A connect keeps its handle while it runs, and `close` clears it.
    #[actix::test]
    async fn running_connect_keeps_its_handle_until_close() {
        let actor = idle_actor("connect-handle", None);
        let kept = || actor.send(Run(|a: &mut AppleTvActor| a.timers.connect.is_some()));
        actor.send(Connect).await.expect("send");
        assert!(kept().await.expect("send"), "connect runs");
        let _ = step(&actor, Step::Close).await;
        assert!(!kept().await.expect("send"), "close clears the handle");
    }

    /// Without a connection, a now playing channel does not refuse.
    #[actix::test]
    async fn unlisted_without_connection_does_not_refuse() {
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
    }

    #[actix::test]
    async fn first_state_done_ignores_old_generation() {
        let actor = idle_actor("first state done", None);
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
    }

    /// Runs the function on the actor and returns its result.
    struct Run<F>(F);

    impl<F, R> Message for Run<F>
    where
        F: FnOnce(&mut AppleTvActor) -> R,
        R: 'static,
    {
        type Result = R;
    }

    impl<F, R> Handler<Run<F>> for AppleTvActor
    where
        F: FnOnce(&mut Self) -> R,
        R: 'static,
    {
        type Result = MessageResult<Run<F>>;
        fn handle(&mut self, msg: Run<F>, _: &mut Context<Self>) -> Self::Result {
            MessageResult(msg.0(self))
        }
    }

    /// Like [`Run`], with the actor context.
    struct RunCtx<F>(F);

    impl<F, R> Message for RunCtx<F>
    where
        F: FnOnce(&mut AppleTvActor, &mut Context<AppleTvActor>) -> R,
        R: 'static,
    {
        type Result = R;
    }

    impl<F, R> Handler<RunCtx<F>> for AppleTvActor
    where
        F: FnOnce(&mut Self, &mut Context<Self>) -> R,
        R: 'static,
    {
        type Result = MessageResult<RunCtx<F>>;
        fn handle(&mut self, msg: RunCtx<F>, ctx: &mut Context<Self>) -> Self::Result {
            MessageResult(msg.0(self, ctx))
        }
    }

    #[test]
    fn home_clear_ends_only_on_new_player_flags() {
        use ratv::companion::MediaControlFlags as F;
        let clear = |flags| HomeClear {
            since: Instant::now(),
            flags,
            item: None,
        };
        let shown = Some(F(0x633));
        assert!(clear(None).ended_by(shown));
        assert!(clear(Some(F(0))).ended_by(shown));
        assert!(clear(Some(F(0x603))).ended_by(shown));
        assert!(!clear(shown).ended_by(shown));
        assert!(!clear(None).ended_by(Some(F(0))));
        assert!(!clear(Some(F(0x633))).ended_by(None));
    }

    #[test]
    fn wake_clear_holds_the_same_item_that_does_not_play() {
        let np = |title: Option<&str>, state| {
            let mut np = NowPlaying::default();
            np.title = title.map(Into::into);
            np.state = Some(state);
            np
        };
        let wake = HomeClear {
            since: Instant::now(),
            flags: None,
            item: Some(title_key(Some("old"))),
        };
        let home = HomeClear { item: None, ..wake };
        assert!(wake.holds(&np(Some("old"), PlaybackState::Paused)));
        assert!(wake.holds(&np(None, PlaybackState::Paused)));
        assert!(!wake.holds(&np(Some("new"), PlaybackState::Paused)));
        assert!(!wake.holds(&np(Some("old"), PlaybackState::Playing)));
        assert!(!wake.holds(&np(None, PlaybackState::Playing)));
        assert!(!wake.holds(&np(Some("old"), PlaybackState::Seeking)));
        assert!(!home.holds(&np(Some("old"), PlaybackState::Paused)));
        // The value of ratv when nothing plays after Home.
        assert!(wake.holds(&NowPlaying::default()));
        assert!(!home.holds(&NowPlaying::default()));
    }

    /// tvOS wakes to the Home Screen: a wake from sleep clears an item that does not play.
    #[actix::test]
    async fn wake_from_sleep_clears_an_item_that_does_not_play() {
        use AttentionState::{Asleep, Awake, Idle, Screensaver};
        let (paused, stopped, playing) = (
            Some(PlaybackState::Paused),
            Some(PlaybackState::Stopped),
            Some(PlaybackState::Playing),
        );
        // Asleep on this connection, playback state, a clear is active, new attention state,
        // cleared.
        let rows = [
            (true, paused, false, Awake, true),
            (true, paused, false, Screensaver, true),
            (true, paused, false, Idle, true),
            (true, stopped, false, Awake, true),
            (true, playing, false, Awake, false),
            (true, None, false, Awake, false),
            (true, paused, true, Awake, false),
            (true, paused, false, Asleep, false),
            (true, paused, false, AttentionState::Unknown, false),
            (false, paused, false, Awake, false),
        ];
        let actor = idle_actor("wake-clear", None);
        actor
            .send(RunCtx(
                move |act: &mut AppleTvActor, ctx: &mut Context<AppleTvActor>| {
                    let earlier = HomeClear {
                        since: Instant::now(),
                        flags: None,
                        item: None,
                    };
                    for (i, (asleep, state, home, to, cleared)) in rows.into_iter().enumerate() {
                        act.home = home.then_some(earlier);
                        act.asleep_gen = asleep.then_some(act.companion_gen);
                        act.s.state = state;
                        act.s.title = Some("old".into());
                        act.set_attention(ctx, to);
                        let changed = act.home.map(|h| h.since) != home.then_some(earlier.since);
                        let got = (act.s.title.as_deref(), act.s.state, act.s.power, changed);
                        let want = if cleared {
                            (None, None, Power::On, true)
                        } else {
                            (Some("old"), state, Power::from(to), false)
                        };
                        assert_eq!(want, got, "row {i}");
                    }
                    // A sleep seen on an older connection is not a wake.
                    act.home = None;
                    act.asleep_gen = Some(act.companion_gen.wrapping_sub(1));
                    act.s.state = paused;
                    act.s.title = Some("old".into());
                    act.set_attention(ctx, Awake);
                    assert_eq!(Some("old"), act.s.title.as_deref(), "older connection");
                },
            ))
            .await
            .expect("send");
    }

    /// Without a connection nothing is asked. A close resets the flag of a running request.
    #[actix::test]
    async fn refresh_needs_a_connection_and_close_resets_it() {
        let actor = idle_actor("refresh", None);
        actor
            .send(RunCtx(
                |act: &mut AppleTvActor, ctx: &mut Context<AppleTvActor>| {
                    act.refresh(ctx, "test");
                    assert_eq!(None, act.refreshing, "not connected");
                    act.refreshing = Some(act.generation);
                    act.close(ctx);
                    assert_eq!(None, act.refreshing, "closed");
                },
            ))
            .await
            .expect("send");
    }

    /// Only the result of the running request counts, and a timeout only on the same handle.
    #[actix::test]
    async fn refresh_result_counts_a_timeout_only_on_the_same_handle() {
        let actor = idle_actor("refresh-done", None);
        actor
            .send(RunCtx(
                |act: &mut AppleTvActor, ctx: &mut Context<AppleTvActor>| {
                    let no_answer = || Err(ratv::Error::NoAnswer("x"));
                    let generation = act.generation;
                    let state = |act: &AppleTvActor| (act.refreshing, act.command_timeouts.len());

                    // A result from before a close, with a newer request running.
                    act.refreshing = Some(generation + 1);
                    act.refresh_done(ctx, generation, no_answer());
                    assert_eq!((Some(generation + 1), 0), state(act), "old result");

                    act.refreshing = Some(generation);
                    act.refresh_done(ctx, generation, Ok(()));
                    assert_eq!((None, 0), state(act), "answer");

                    act.refreshing = Some(generation);
                    act.refresh_done(ctx, generation, Err(ratv::Error::Closed));
                    assert_eq!((None, 0), state(act), "closed protocol");

                    act.refreshing = Some(generation);
                    act.refresh_done(ctx, generation, no_answer());
                    assert_eq!((None, 1), state(act), "no answer");

                    // A new handle came while the request ran.
                    act.refreshing = Some(generation);
                    act.generation += 1;
                    act.refresh_done(ctx, generation, no_answer());
                    assert_eq!((None, 1), state(act), "new handle");
                },
            ))
            .await
            .expect("send");
    }

    /// The attention events in order: only the first on state after a sleep is a wake.
    #[actix::test]
    async fn wake_needs_a_sleep_before_it() {
        use AttentionState::{Asleep, Awake, Unknown};
        let actor = idle_actor("wake-order", None);
        actor
            .send(RunCtx(
                |act: &mut AppleTvActor, ctx: &mut Context<AppleTvActor>| {
                    let mut run = |act: &mut AppleTvActor, events: &[AttentionState]| {
                        act.home = None;
                        act.asleep_gen = None;
                        act.s.state = Some(PlaybackState::Paused);
                        act.s.title = Some("old".into());
                        for &e in events {
                            act.set_attention(ctx, e);
                        }
                        act.s.title.is_none()
                    };
                    assert!(run(act, &[Asleep, Awake]), "sleep, wake");
                    assert!(run(act, &[Asleep, Asleep, Awake]), "sleep twice");
                    assert!(run(act, &[Asleep, Unknown, Awake]), "unknown between");
                    assert!(!run(act, &[Awake]), "no sleep");
                    // After a wake, a new paused item and one more on state: not a wake.
                    assert!(run(act, &[Asleep, Awake]));
                    act.home = None;
                    act.s.state = Some(PlaybackState::Paused);
                    act.s.title = Some("new".into());
                    act.set_attention(ctx, Awake);
                    assert_eq!(Some("new"), act.s.title.as_deref(), "second on state");
                },
            ))
            .await
            .expect("send");
    }

    /// After a wake clear, the same paused item sent again keeps the clear, also as Companion
    /// data without the artist. A new item or play ends it. A Home Screen clear ends on any
    /// update.
    #[actix::test]
    async fn wake_clear_holds_until_the_item_changes_or_plays() {
        let actor = idle_actor("wake-hold", None);
        actor
            .send(RunCtx(
                |act: &mut AppleTvActor, ctx: &mut Context<AppleTvActor>| {
                    let item = |title: &str, state| {
                        let mut np = NowPlaying::default();
                        np.title = Some(title.into());
                        np.state = Some(state);
                        np
                    };
                    let mut with_artist = item("old", PlaybackState::Paused);
                    with_artist.artist = Some("band".into());
                    let (tx, rx) = watch::channel(with_artist);
                    act.np = Some(rx);
                    let clear =
                        |act: &mut AppleTvActor, ctx: &mut Context<AppleTvActor>, wake: bool| {
                            act.home = None;
                            act.s.update_now_playing(&tx.borrow());
                            if wake {
                                act.asleep_gen = Some(act.companion_gen);
                                act.set_attention(ctx, AttentionState::Awake);
                            } else {
                                let dirty = act.clear_for_home(ctx, None);
                                act.emit(dirty);
                            }
                            assert_eq!(None, act.s.title, "cleared");
                            // Past the grace time.
                            let since = Instant::now().checked_sub(HOME_GRACE * 2).expect("time");
                            act.home = act.home.map(|h| HomeClear { since, ..h });
                        };
                    let send = |act: &mut AppleTvActor, ctx: &mut Context<AppleTvActor>, np| {
                        tx.send_replace(np);
                        act.update_now_playing(ctx);
                        (act.s.title.clone(), act.home.is_some())
                    };

                    clear(act, ctx, true);
                    let same = send(act, ctx, item("old", PlaybackState::Paused));
                    assert_eq!((None, true), same, "same paused item");
                    let new = send(act, ctx, item("new", PlaybackState::Paused));
                    assert_eq!((Some("new".into()), false), new, "new item");

                    tx.send_replace(item("old", PlaybackState::Paused));
                    clear(act, ctx, true);
                    let plays = send(act, ctx, item("old", PlaybackState::Playing));
                    assert_eq!((Some("old".into()), false), plays, "same item plays");

                    tx.send_replace(item("old", PlaybackState::Paused));
                    clear(act, ctx, false);
                    let home = send(act, ctx, item("old", PlaybackState::Paused));
                    assert_eq!((Some("old".into()), false), home, "Home Screen clear");
                },
            ))
            .await
            .expect("send");
    }

    #[actix::test]
    async fn cached_image_is_shown_until_mrp_connects() {
        let actor = idle_actor("art-wait", Some(IpAddr::from([127, 0, 0, 1])));
        let url = actor
            .send(Run(|act: &mut AppleTvActor| {
                act.s.title = Some("Movie".into());
                act.s.item_seq = 2;
                let key = act.s.item_key();
                let name = act
                    .ctx
                    .artwork
                    .save(&act.key, "art", Some("image/png"), Bytes::new());
                act.item_art.remember(key, name);
                // The image of a short item before is shown. The image of this item comes first.
                act.s.artwork_url = Some("http://old".into());
                act.s.artwork_item = 1;
                act.s.prev_item_lasted = Some(Duration::from_millis(500));
                assert!(act.s.keep_artwork(2));
                assert_eq!(Dirty::NONE, act.wait_for_mrp_artwork(true, 2, key));
                assert!(act.artwork_after_mrp);
                assert_eq!(2, act.s.artwork_item);
                assert!(!act.s.artwork_kept);
                assert!(act.shown_file.is_some());
                act.s.artwork_url.clone()
            }))
            .await
            .expect("send");
        let url = url.expect("cached image");
        assert!(url.starts_with("http://127.0.0.1:0/artwork/"), "{url}");

        let (no_key, not_kept, shown) = actor
            .send(Run(|act: &mut AppleTvActor| {
                let key = act.s.item_key();
                let mut run = |keyed, item_key, url: &str, artwork_item| {
                    act.s.artwork_url = Some(url.into());
                    act.s.artwork_item = artwork_item;
                    act.s.item_seq = 3;
                    let dirty = act.wait_for_mrp_artwork(keyed, 3, item_key);
                    assert!(act.artwork_after_mrp);
                    (dirty, act.s.artwork_url.clone())
                };
                (
                    // An item without key gets no image from the cache.
                    run(false, key, "http://old", 1),
                    // No image is kept for the item.
                    run(true, key ^ 1, "http://old", 1),
                    // The item shows an image already.
                    run(true, key, "http://this", 3),
                )
            }))
            .await
            .expect("send");
        assert_eq!((Dirty::ARTWORK, None), no_key);
        assert_eq!((Dirty::ARTWORK, None), not_kept);
        assert_eq!((Dirty::NONE, Some("http://this".into())), shown);
    }

    /// Companion joins during an artwork fetch: the new handle keeps MRP, so the image is used.
    /// After a new MRP connection the result of an older fetch is not used.
    #[actix::test]
    async fn artwork_fetch_goes_on_when_companion_joins() {
        let actor = idle_actor("art-join", Some(IpAddr::from([127, 0, 0, 1])));
        let (joined, reconnected) = actor
            .send(Run(|act: &mut AppleTvActor| {
                let fetch = |act: &AppleTvActor| ArtworkFetch {
                    mrp_gen: act.mrp_gen,
                    seq: act.artwork_seq,
                    id: Some("art".into()),
                    item: act.s.item_seq,
                    item_key: act.s.item_key(),
                    keyed: true,
                };
                let image = || Ok(Some((Bytes::from_static(b"png"), Some("image/png".into()))));
                act.s.title = Some("Movie".into());
                act.s.item_seq = 2;
                let running = fetch(act);
                let generation = act.generation;
                let link = Link::Missing {
                    added: "Companion",
                    keep_companion: false,
                    keep_mrp: true,
                };
                assert_eq!(generation + 1, act.count_handle(link, true));
                act.artwork_fetched(running, image());
                let joined = act.s.artwork_url.take();

                let running = fetch(act);
                let link = Link::New {
                    via: "test",
                    join: None,
                };
                act.count_handle(link, true);
                act.artwork_fetched(running, image());
                (joined, act.s.artwork_url.clone())
            }))
            .await
            .expect("send");
        let joined = joined.expect("image used");
        assert!(
            joined.starts_with("http://127.0.0.1:0/artwork/"),
            "{joined}"
        );
        assert_eq!(None, reconnected, "older MRP connection");
    }

    /// An MRP device error with `code` (1 to 127), as decoded from an answer of the Apple TV.
    fn device_error(code: u8) -> ratv::Error {
        // Field 4 (error code) as varint.
        let env = ratv::mrp::Envelope::decode(Bytes::copy_from_slice(&[0x20, code]));
        env.expect("decode").error().expect("device error").into()
    }

    #[test]
    fn no_player_is_device_code_35() {
        assert!(no_player(&device_error(35)));
        assert!(!no_player(&device_error(6)));
        assert!(!no_player(&ratv::Error::Closed));
    }

    /// The answer that no app plays keeps the shown image and its URL, also where an answer
    /// without image clears both.
    #[actix::test]
    async fn no_player_answer_keeps_the_image() {
        let actor = idle_actor("art-no-player", None);
        let (kept, cleared) = actor
            .send(Run(|act: &mut AppleTvActor| {
                let mut run = |result| {
                    act.s.artwork_url = Some("http://shown".into());
                    act.shown_file = Some("art.png".into());
                    // The image belongs to an older item, and no rule keeps it.
                    act.s.item_seq = 2;
                    act.s.artwork_item = 1;
                    assert_eq!(None, act.s.prev_item_lasted);
                    let fetch = ArtworkFetch {
                        mrp_gen: act.mrp_gen,
                        seq: act.artwork_seq,
                        id: None,
                        item: act.s.item_seq,
                        item_key: act.s.item_key(),
                        keyed: true,
                    };
                    assert_eq!(None, act.cached_art(fetch.item_key));
                    act.artwork_fetched(fetch, result);
                    (act.s.artwork_url.clone(), act.shown_file.clone())
                };
                (run(Err(device_error(35))), run(Ok(None)))
            }))
            .await
            .expect("send");
        assert_eq!((Some("http://shown".into()), Some("art.png".into())), kept);
        assert_eq!((None, None), cleared);
    }

    /// A failed fetch shows the image seen before for this item.
    #[actix::test]
    async fn fetch_error_shows_the_cached_image() {
        let actor = idle_actor("art-error-cache", Some(IpAddr::from([127, 0, 0, 1])));
        let (name, url, shown) = actor
            .send(Run(|act: &mut AppleTvActor| {
                act.s.title = Some("Movie".into());
                act.s.item_seq = 2;
                let key = act.s.item_key();
                let name = act
                    .ctx
                    .artwork
                    .save(&act.key, "art", Some("image/png"), Bytes::new());
                act.item_art.remember(key, name.clone());
                act.s.artwork_url = Some("http://old".into());
                act.shown_file = Some("old.png".into());
                act.s.artwork_item = 1;
                let fetch = ArtworkFetch {
                    mrp_gen: act.mrp_gen,
                    seq: act.artwork_seq,
                    id: None,
                    item: 2,
                    item_key: key,
                    keyed: true,
                };
                act.artwork_fetched(fetch, Err(ratv::Error::Closed));
                (name, act.s.artwork_url.clone(), act.shown_file.clone())
            }))
            .await
            .expect("send");
        let url = url.expect("cached image shown");
        assert!(url.ends_with(&*name), "{url}");
        assert_eq!(Some(name), shown);
    }

    /// A failed fetch without an image seen before clears the image of an older item and keeps
    /// the image of this item.
    #[actix::test]
    async fn fetch_error_clears_the_older_image() {
        let actor = idle_actor("art-error", None);
        let (older, same) = actor
            .send(Run(|act: &mut AppleTvActor| {
                let mut run = |artwork_item| {
                    act.s.artwork_url = Some("http://shown".into());
                    act.shown_file = Some("art.png".into());
                    act.s.item_seq = 2;
                    act.s.artwork_item = artwork_item;
                    assert_eq!(None, act.s.prev_item_lasted);
                    let fetch = ArtworkFetch {
                        mrp_gen: act.mrp_gen,
                        seq: act.artwork_seq,
                        id: None,
                        item: act.s.item_seq,
                        item_key: act.s.item_key(),
                        keyed: true,
                    };
                    assert_eq!(None, act.cached_art(fetch.item_key));
                    act.artwork_fetched(fetch, Err(ratv::Error::Closed));
                    (act.s.artwork_url.clone(), act.shown_file.clone())
                };
                (run(1), run(2))
            }))
            .await
            .expect("send");
        assert_eq!((None, None), older);
        assert_eq!((Some("http://shown".into()), Some("art.png".into())), same);
    }

    #[actix::test]
    async fn cached_image_without_url_clears_the_older_image() {
        let actor = idle_actor("art-no-url", None);
        let (dirty, url) = actor
            .send(Run(|act: &mut AppleTvActor| {
                // No local address for the artwork URL.
                act.cfg.address = None;
                act.s.title = Some("Movie".into());
                act.s.item_seq = 2;
                let key = act.s.item_key();
                let name = act
                    .ctx
                    .artwork
                    .save(&act.key, "art", Some("image/png"), Bytes::new());
                act.item_art.remember(key, name);
                act.s.artwork_url = Some("http://old".into());
                act.s.artwork_item = 1;
                let dirty = act.wait_for_mrp_artwork(true, 2, key);
                assert!(act.artwork_after_mrp);
                (dirty, act.s.artwork_url.clone())
            }))
            .await
            .expect("send");
        assert_eq!((Dirty::ARTWORK, None), (dirty, url));

        let (older, current) = actor
            .send(Run(|act: &mut AppleTvActor| {
                let mut run = |url: &str, artwork_item| {
                    act.s.artwork_url = Some(url.into());
                    act.s.artwork_item = artwork_item;
                    let dirty = act.save_artwork("art", None, Bytes::new(), (2, 7));
                    (dirty, act.s.artwork_url.clone())
                };
                (
                    // An image of an older item is cleared.
                    run("http://old", 1),
                    // A CDN URL of this item stays.
                    run("https://cdn", 2),
                )
            }))
            .await
            .expect("send");
        assert_eq!((Dirty::ARTWORK, None), older);
        assert_eq!((Dirty::NONE, Some("https://cdn".into())), current);
    }

    #[actix::test]
    async fn siri_mode_change_without_connection_changes_nothing() {
        let actor = idle_actor("siri-mode", None);
        // Without a connection, a new computation would give false.
        let set = actor.send(Run(|act: &mut AppleTvActor| act.s.siri = true));
        set.await.expect("send");
        actor.send(SiriModeChanged).await.expect("send");
        let siri = actor.send(Run(|act: &mut AppleTvActor| act.s.siri));
        assert!(siri.await.expect("send"), "not changed");
    }

    /// Without a connection, `want_again` starts no retry and keeps the retry timer.
    #[actix::test]
    async fn want_again_keeps_the_retry_timer() {
        let actor = idle_actor("want-again", None);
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
    }

    /// Only [`MAX_COMMAND_TIMEOUTS`] timeouts in [`COMMAND_TIMEOUT_WINDOW`] close the connection.
    #[actix::test]
    async fn command_timeouts_reconnect_only_within_the_window() {
        let actor = idle_actor("command-timeouts", None);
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
    }

    /// Audio of another Remote with the same session id is not taken, and its end marker does
    /// not end the session.
    #[actix::test]
    async fn siri_audio_of_another_remote_is_not_taken() {
        let actor = idle_actor("siri-two-remotes", None);
        let _queue = actor
            .send(Run(|act: &mut AppleTvActor| {
                act.new_siri_session("a".into(), 5)
            }))
            .await
            .unwrap();
        let chunk = |ws_id: &str, data: &'static [u8]| AudioChunk {
            ws_id: ws_id.into(),
            session_id: 5,
            data: Bytes::from_static(data),
        };
        let got_audio = || {
            actor.send(Run(|act: &mut AppleTvActor| {
                act.siri.as_ref().map(|s| s.got_audio)
            }))
        };
        actor.send(chunk("b", b"pcm")).await.unwrap();
        actor.send(chunk("b", b"")).await.unwrap();
        assert_eq!(Some(false), got_audio().await.unwrap(), "other Remote");
        actor.send(chunk("a", b"pcm")).await.unwrap();
        assert_eq!(Some(true), got_audio().await.unwrap());
        actor.send(chunk("a", b"")).await.unwrap();
        assert_eq!(None, got_audio().await.unwrap(), "ended");
    }

    /// An actor with a running connect, and a voice start of Remote "a" that waits for it. The
    /// result of the connect itself is not used: the test ends the connect.
    async fn waiting_voice_start(name: &str) -> (Addr<AppleTvActor>, Addr<AssistantEvents>) {
        let events = AssistantEvents::default().start();
        let actor = idle_actor_with(name, None, events.clone().recipient());
        let mut cmd = command(
            EntityKind::VoiceAssistant,
            "voice_start",
            serde_json::json!({ "session_id": 5 }),
        );
        cmd.reply = Some(crate::device::Reply {
            ws_id: "a".into(),
            req_id: 1,
        });
        actor.send(cmd).await.unwrap().expect("accepted");
        let connecting = actor
            .send(Run(|act: &mut AppleTvActor| {
                act.attempt += 1;
                (act.status, act.want, act.siri.is_some())
            }))
            .await
            .unwrap();
        assert_eq!((DeviceStatus::Connecting, true, true), connecting);
        (actor, events)
    }

    /// The one assistant event of the session.
    async fn one_event(events: &Addr<AssistantEvents>) -> (String, String) {
        let mut all = crate::test_support::until_async(
            "the end event of the session",
            async || events.send(Events).await.unwrap(),
            |all| !all.is_empty(),
        )
        .await;
        assert_eq!(1, all.len(), "{all:?}");
        all.remove(0)
    }

    /// A new configuration with another address.
    fn new_address() -> UpdateConfig {
        let mut cfg = crate::config_store::tests::device();
        cfg.address = Some("192.0.2.7".parse().expect("ip"));
        UpdateConfig(cfg)
    }

    /// A voice start waits for the connect, and the connect fails: the session goes on to the
    /// start of Siri, which needs a connection.
    #[actix::test]
    async fn waiting_voice_start_goes_on_when_the_connect_ends() {
        let (actor, events) = waiting_voice_start("siri-connect-end").await;
        let _ = step(&actor, Step::ConnectFailed).await;
        let event = one_event(&events).await;
        assert_eq!(("a".into(), "Apple TV is not connected".into()), event);
    }

    #[actix::test]
    async fn waiting_voice_start_tells_to_pair_when_the_pairing_fails() {
        let (actor, events) = waiting_voice_start("siri-pairing").await;
        let _ = step(&actor, Step::PairingFailed).await;
        assert_eq!(
            ("a".into(), PAIRING_INVALID.into()),
            one_event(&events).await
        );
    }

    /// A new configuration closes the connection: Siri is not started on the next one, and the
    /// Remote of the session gets an error.
    #[actix::test]
    async fn waiting_voice_start_ends_at_a_config_reconnect() {
        let (actor, events) = waiting_voice_start("siri-config").await;
        actor.send(new_address()).await.unwrap();
        // The connect with the new configuration ends.
        let _ = step(&actor, Step::ConnectFailed).await;
        assert_eq!(("a".into(), SIRI_CLOSED.into()), one_event(&events).await);
    }

    /// The same when all audio came before the new configuration: the actor has let go of the
    /// session, and its future still waits.
    #[actix::test]
    async fn waiting_voice_start_with_all_audio_ends_at_a_config_reconnect() {
        let (actor, events) = waiting_voice_start("siri-config-audio").await;
        for data in [&b"pcm!"[..], b""] {
            let chunk = AudioChunk {
                ws_id: "a".into(),
                session_id: 5,
                data: Bytes::from_static(data),
            };
            actor.send(chunk).await.unwrap();
        }
        let dropped = actor.send(Run(|act: &mut AppleTvActor| act.siri.is_none()));
        assert!(dropped.await.unwrap(), "all audio came");
        actor.send(new_address()).await.unwrap();
        let _ = step(&actor, Step::ConnectFailed).await;
        assert_eq!(("a".into(), SIRI_CLOSED.into()), one_event(&events).await);
    }

    #[actix::test]
    async fn waiting_voice_start_ends_at_a_disconnect() {
        let (actor, events) = waiting_voice_start("siri-disconnect").await;
        actor.send(Disconnect).await.unwrap();
        assert_eq!(("a".into(), SIRI_CLOSED.into()), one_event(&events).await);
        assert_eq!(
            (DeviceStatus::Disconnected, false),
            status_and_want(&actor).await
        );
    }

    /// A `Disconnect` and a `Connect` in one mailbox run: the new connect is not the one that
    /// the session waited for.
    #[actix::test]
    async fn waiting_voice_start_ends_at_a_disconnect_and_connect() {
        let (actor, events) = waiting_voice_start("siri-disconnect-connect").await;
        actor.do_send(Disconnect);
        actor.do_send(Connect);
        let _ = step(&actor, Step::ConnectFailed).await;
        assert_eq!(("a".into(), SIRI_CLOSED.into()), one_event(&events).await);
    }

    /// What `no_start` gives for a session dropped with `Done`, a closed one, a replaced one and
    /// one that ended without audio.
    #[actix::test]
    async fn dropped_siri_session_tells_if_it_may_start() {
        let actor = idle_actor("siri-drop", None);
        let reasons = actor
            .send(Run(|act: &mut AppleTvActor| {
                let session = |act: &mut AppleTvActor| act.new_siri_session("a".into(), 1).1;
                let done = session(act);
                act.drop_siri(SiriDrop::Done);
                // The session future does this after a wait before the start.
                let closed = session(act);
                let count = act.disconnect_count();
                assert_eq!(None, closed.no_start_after_wait(&act.disconnects, count));
                act.disconnects.fetch_add(1, Ordering::Relaxed);
                assert_eq!(
                    Some(NoStart::Closed),
                    closed.no_start_after_wait(&act.disconnects, count)
                );
                let replaced = session(act);
                let aborted = session(act);
                act.siri.as_mut().expect("session").note_chunk(true);
                let active = [done, closed, replaced, aborted].map(|f| f.no_start());
                (active, act.siri.is_some())
            }))
            .await
            .unwrap();
        let expected = [
            None,
            Some(NoStart::Closed),
            Some(NoStart::Replaced),
            Some(NoStart::NoAudio),
        ];
        assert_eq!((expected, true), reasons);
    }

    /// A `voice_start` that fails its checks leaves the running session as it is.
    #[actix::test]
    async fn failed_voice_start_keeps_the_running_session() {
        let actor = idle_actor("siri-failed-start", None);
        let (_queue, flags) = actor
            .send(Run(|act: &mut AppleTvActor| {
                // No connect starts in this state, so the start fails. The test sets the state
                // by hand, because it cannot hold a connection.
                act.status = DeviceStatus::AuthError;
                act.new_siri_session("a".into(), 5)
            }))
            .await
            .unwrap();
        let mut cmd = command(
            EntityKind::VoiceAssistant,
            "voice_start",
            serde_json::json!({ "session_id": 5 }),
        );
        cmd.reply = Some(crate::device::Reply {
            ws_id: "a".into(),
            req_id: 1,
        });
        assert!(actor.send(cmd).await.unwrap().is_err());
        let kept = actor
            .send(Run(move |act: &mut AppleTvActor| {
                let same = act
                    .siri
                    .as_ref()
                    .is_some_and(|s| Arc::ptr_eq(&s.flags, &flags));
                same && !flags.replaced.load(Ordering::Relaxed)
            }))
            .await
            .unwrap();
        assert!(kept);
    }

    /// A voice command with an invalid parameter, an unknown name or no Remote starts no connect.
    #[actix::test]
    async fn invalid_voice_command_does_not_connect() {
        let actor = idle_actor("voice-invalid", None);
        for cmd_id in ["voice_start", "voice_end"] {
            let cmd = command(EntityKind::VoiceAssistant, cmd_id, Value::Null);
            assert!(actor.send(cmd).await.unwrap().is_err(), "{cmd_id}");
        }
        // No Remote to send the assistant events to.
        let params = serde_json::json!({ "session_id": 1 });
        let cmd = command(EntityKind::VoiceAssistant, "voice_start", params);
        assert!(matches!(
            actor.send(cmd).await.unwrap(),
            Err(ServiceError::InternalServerError(_))
        ));
        assert_eq!(
            (DeviceStatus::Disconnected, false),
            status_and_want(&actor).await
        );
    }

    #[actix::test]
    async fn stop_missing_ends_the_retries() {
        let actor = idle_actor("stop-missing", None);
        let retry = task(&actor, Slot::Missing).await;
        assert!(!retry.load(Ordering::Relaxed));
        assert!(
            !step(&actor, Step::StopMissing).await,
            "missing network end cleared"
        );
        assert!(retry.load(Ordering::Relaxed), "retry timer stopped");
    }

    fn command(kind: EntityKind, cmd_id: &str, params: Value) -> Command {
        Command {
            kind,
            cmd_id: cmd_id.into(),
            params: params.as_object().cloned(),
            reply: None,
        }
    }

    #[test]
    fn siri_text_after_auth_error() {
        let not_connected = || Err(ratv::Error::NotConnected(Protocol::Companion));
        assert_eq!(
            Some(PAIRING_INVALID),
            auth_error_text(DeviceStatus::AuthError, &not_connected())
        );
        assert_eq!(
            None,
            auth_error_text(DeviceStatus::Disconnected, &not_connected())
        );
        assert_eq!(None, auth_error_text(DeviceStatus::AuthError, &Ok(Some(0))));
        assert_eq!(
            None,
            auth_error_text(DeviceStatus::AuthError, &Err(ratv::Error::Timeout))
        );
    }

    #[test]
    fn end_before_audio_aborts_siri() {
        let session = |got_audio| SiriSession {
            ws_id: "a".into(),
            session_id: 1,
            audio: mpsc::channel(1).0,
            flags: Arc::default(),
            got_audio,
        };
        let mut s = session(false);
        s.note_chunk(true);
        assert!(s.flags.aborted.load(Ordering::Relaxed));

        let mut s = session(false);
        s.note_chunk(false);
        s.note_chunk(true);
        assert!(!s.flags.aborted.load(Ordering::Relaxed));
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
    fn missing_retry_waits_grow_to_30_s() {
        let waits: Vec<u64> = (0..7).map(|i| missing_retry_wait(i).as_secs()).collect();
        assert_eq!(vec![1, 2, 5, 10, 30, 30, 30], waits);
        assert_eq!(Duration::from_secs(30), missing_retry_wait(usize::MAX));
    }

    #[actix::test]
    async fn running_missing_try_keeps_the_retry_step() {
        tokio::time::pause();
        let actor = idle_actor("missing-step", None);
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
    }

    #[actix::test]
    async fn new_missing_retries_start_at_the_first_step() {
        let actor = idle_actor("missing-restart", None);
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
    }

    #[actix::test]
    async fn missing_tick_in_the_disconnect_wait_keeps_the_retry_step() {
        tokio::time::pause();
        let actor = idle_actor("missing-step-wait", None);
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
    #[actix::test]
    async fn unsent_command_keeps_lock_until_it_is_dropped() {
        tokio::time::pause();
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
    }

    /// A command that waits for the connect is not sent after a `Disconnect`, also not again.
    #[actix::test]
    async fn command_before_disconnect_is_not_sent() {
        tokio::time::pause();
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
    }

    /// A command and a `Disconnect` in the same mailbox run, while MRP joins: the command takes
    /// the lock when it comes, so the `Disconnect` waits for it and the command runs.
    #[actix::test]
    async fn command_in_the_same_run_as_disconnect_runs() {
        tokio::time::pause();
        let actor = idle_actor("disconnect-same-run", None);
        actor
            .send(Run(|act: &mut AppleTvActor| {
                act.want = true;
                act.set_status(DeviceStatus::Connected);
                // Own limit: the deadline of the MRP join does not come in the test.
                act.mrp_join
                    .send_replace(Some(tokio::time::Instant::now() + LONG));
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
    }

    /// A running command that failed is sent again after a `Disconnect` and a `Connect` in the
    /// wait.
    #[actix::test]
    async fn running_command_is_sent_again_after_disconnect_and_connect() {
        // The connect at the end is the only IO. Paused time keeps the order of the steps.
        tokio::time::pause();
        let actor = idle_actor("disconnect-resend", None);
        actor
            .send(Run(|act: &mut AppleTvActor| {
                act.want = true;
                act.set_status(DeviceStatus::Connected);
                // Own limit: the deadline of the MRP join does not come in the test.
                act.mrp_join
                    .send_replace(Some(tokio::time::Instant::now() + LONG));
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
    }

    /// A command that waited for the lock runs once it has it: after a `Disconnect` and a
    /// `Connect` in the wait, it is sent again.
    #[actix::test]
    async fn waiting_command_runs_once_it_has_the_lock() {
        // The connect at the end is the only IO. Paused time keeps the order of the steps.
        tokio::time::pause();
        let actor = idle_actor("disconnect-waited", None);
        let guard = connected_with_running_command(&actor).await;
        actor
            .send(Run(|act: &mut AppleTvActor| {
                // Own limit: the deadline of the MRP join does not come in the test.
                act.mrp_join
                    .send_replace(Some(tokio::time::Instant::now() + LONG));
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
    }

    /// A command during a connect does not count as running: a `Disconnect` closes at once, and
    /// the command is not sent after the next connect.
    #[actix::test]
    async fn command_during_connect_is_not_sent_after_disconnect_and_connect() {
        tokio::time::pause();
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
    }

    /// A new command does not take the free lock while an older one waits for it.
    #[actix::test]
    async fn waiting_command_keeps_its_place() {
        let actor = idle_actor("command-order", None);
        let guard = connected_with_running_command(&actor).await;
        actor
            .send(Run(|act: &mut AppleTvActor| {
                // Own limit: the deadline of the MRP join does not come in the test.
                act.mrp_join
                    .send_replace(Some(tokio::time::Instant::now() + LONG));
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
    }

    /// The actor looks connected, and the test holds the command lock like a running command.
    async fn connected_with_running_command(
        actor: &Addr<AppleTvActor>,
    ) -> tokio::sync::OwnedMutexGuard<()> {
        actor
            .send(Run(|act: &mut AppleTvActor| {
                act.want = true;
                act.set_status(DeviceStatus::Connected);
                act.cmd_lock.clone().try_lock_owned().expect("free")
            }))
            .await
            .unwrap()
    }

    async fn status_and_want(actor: &Addr<AppleTvActor>) -> (DeviceStatus, bool) {
        actor
            .send(Run(|act: &mut AppleTvActor| (act.status, act.want)))
            .await
            .unwrap()
    }

    #[actix::test]
    async fn disconnect_waits_for_the_running_command() {
        tokio::time::pause();
        let actor = idle_actor("disconnect-wait", None);
        let guard = connected_with_running_command(&actor).await;
        actor.send(Disconnect).await.unwrap();
        // Time for a close that must not come while the command runs.
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            (DeviceStatus::Connected, false),
            status_and_want(&actor).await
        );
        drop(guard);
        until_async_within(
            "the close after the command",
            DISCONNECT_WAIT / 4,
            async || status_and_want(&actor).await,
            |&state| state == (DeviceStatus::Disconnected, false),
        )
        .await;
    }

    #[actix::test]
    async fn disconnect_waits_at_most_disconnect_wait() {
        tokio::time::pause();
        let actor = idle_actor("disconnect-limit", None);
        let _guard = connected_with_running_command(&actor).await;
        actor.send(Disconnect).await.unwrap();
        // Part of the time check: just before the end of `DISCONNECT_WAIT`.
        tokio::time::sleep(DISCONNECT_WAIT.saturating_sub(Duration::from_millis(10))).await;
        assert_eq!(DeviceStatus::Connected, status_and_want(&actor).await.0);
        // Part of the time check: just after the end of `DISCONNECT_WAIT`.
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(DeviceStatus::Disconnected, status_and_want(&actor).await.0);
    }

    /// A command queued before `Disconnect` gets the lock first, but is not sent.
    #[actix::test]
    async fn queued_command_does_not_delay_the_disconnect() {
        tokio::time::pause();
        let actor = idle_actor("disconnect-queued", None);
        let guard = connected_with_running_command(&actor).await;
        // A join that has ended its wait lets the command go on to the lock.
        actor
            .send(Run(|act: &mut AppleTvActor| {
                act.mrp_join.send_replace(Some(tokio::time::Instant::now()));
            }))
            .await
            .unwrap();
        let cmd = command(
            EntityKind::Remote,
            "send_cmd",
            serde_json::json!({ "command": "CURSOR_UP" }),
        );
        actor.send(cmd).await.unwrap().expect("accepted");
        // Only orders the steps: with paused time, the command waits for the lock before the
        // `Disconnect`.
        tokio::time::sleep(Duration::from_millis(10)).await;
        actor.send(Disconnect).await.unwrap();
        drop(guard);
        // Part of the time check: a command that runs keeps the lock for `SEND_AGAIN_DELAY`.
        tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
        assert_eq!(
            (DeviceStatus::Disconnected, false),
            status_and_want(&actor).await
        );
    }

    /// A loss during the `Disconnect` wait is the disconnect: the entities keep their state.
    #[actix::test]
    async fn loss_during_the_disconnect_wait_keeps_the_state() {
        tokio::time::pause();
        let actor = idle_actor("disconnect-loss", None);
        let guard = connected_with_running_command(&actor).await;
        let connected = || {
            actor.send(Run(|act: &mut AppleTvActor| {
                act.want = true;
                act.s.connected = true;
                act.set_status(DeviceStatus::Connected);
            }))
        };
        let state = || actor.send(Run(|act: &mut AppleTvActor| (act.s.connected, act.status)));
        connected().await.unwrap();
        step(&actor, Step::LostConnection).await;
        assert_eq!(
            (false, DeviceStatus::Disconnected),
            state().await.unwrap(),
            "a loss while wanted"
        );

        connected().await.unwrap();
        actor.send(Disconnect).await.unwrap();
        assert_eq!(
            (true, DeviceStatus::Connected),
            state().await.unwrap(),
            "waits for the command"
        );
        step(&actor, Step::LostConnection).await;
        assert_eq!(
            (true, DeviceStatus::Disconnected),
            state().await.unwrap(),
            "a loss during the wait"
        );
        drop(guard);
        // Time for a change at the end of the wait that must not come.
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(
            (true, DeviceStatus::Disconnected),
            state().await.unwrap(),
            "the end of the wait changes nothing"
        );
    }

    /// Only the wait of the last `Disconnect` closes the connection.
    #[actix::test]
    async fn older_disconnect_wait_does_not_close() {
        tokio::time::pause();
        let actor = idle_actor("disconnect-twice", None);
        let _guard = connected_with_running_command(&actor).await;
        actor.send(Disconnect).await.unwrap();
        // Part of the time check: the second `Disconnect` comes in the wait of the first one.
        tokio::time::sleep(DISCONNECT_WAIT / 2).await;
        actor.send(Connect).await.unwrap();
        actor.send(Disconnect).await.unwrap();
        // Part of the time check: the wait of the first `Disconnect` has ended, the second one
        // runs.
        tokio::time::sleep(DISCONNECT_WAIT / 2 + Duration::from_millis(10)).await;
        assert_eq!(DeviceStatus::Connected, status_and_want(&actor).await.0);
        // Part of the time check: the wait of the second `Disconnect` has ended.
        tokio::time::sleep(DISCONNECT_WAIT / 2).await;
        assert_eq!(DeviceStatus::Disconnected, status_and_want(&actor).await.0);
    }

    #[actix::test]
    async fn connect_during_the_disconnect_wait_keeps_the_connection() {
        tokio::time::pause();
        let actor = idle_actor("disconnect-connect", None);
        let guard = connected_with_running_command(&actor).await;
        actor.send(Disconnect).await.unwrap();
        actor.send(Connect).await.unwrap();
        drop(guard);
        // Time for a close at the end of the wait that must not come.
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(
            (DeviceStatus::Connected, true),
            status_and_want(&actor).await
        );
    }

    #[actix::test]
    async fn config_change_during_the_disconnect_wait_reconnects_on_connect() {
        let actor = idle_actor("disconnect-config", None);
        let guard = connected_with_running_command(&actor).await;
        actor.send(Disconnect).await.unwrap();
        let mut cfg = crate::config_store::tests::device();
        cfg.address = Some("192.0.2.7".parse().expect("ip"));
        actor.send(UpdateConfig(cfg)).await.unwrap();
        let stale = actor
            .send(Run(|act: &mut AppleTvActor| (act.status, act.stale_config)))
            .await
            .unwrap();
        assert_eq!((DeviceStatus::Connected, true), stale);
        actor.send(Connect).await.unwrap();
        drop(guard);
        // Time for a close at the end of the wait that must not come. Real time: the connect
        // does IO in this wait, and with paused time its timers could fire early.
        tokio::time::sleep(Duration::from_millis(20)).await;
        let after = actor
            .send(Run(|act: &mut AppleTvActor| {
                (*act.status_tx.borrow(), act.want, act.stale_config)
            }))
            .await
            .unwrap();
        // The shown status stays Connecting also when the network is not reachable.
        assert_eq!((DeviceStatus::Connecting, true, false), after);
    }

    /// A reconnect for a new configuration skips the commands from before and stops the reconnect
    /// timer from before.
    #[actix::test]
    async fn config_reconnect_skips_older_commands_and_stops_the_timer() {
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
    }

    #[actix::test]
    async fn config_change_during_the_disconnect_wait_closes_after_it() {
        tokio::time::pause();
        let actor = idle_actor("disconnect-config-close", None);
        let guard = connected_with_running_command(&actor).await;
        actor.send(Disconnect).await.unwrap();
        let mut cfg = crate::config_store::tests::device();
        cfg.address = Some("192.0.2.7".parse().expect("ip"));
        actor.send(UpdateConfig(cfg)).await.unwrap();
        drop(guard);
        until_async_within(
            "the close after the wait",
            DISCONNECT_WAIT / 4,
            async || {
                actor
                    .send(Run(|act: &mut AppleTvActor| {
                        (act.status, act.want, act.stale_config)
                    }))
                    .await
                    .unwrap()
            },
            |&after| after == (DeviceStatus::Disconnected, false, false),
        )
        .await;
    }

    #[actix::test]
    async fn command_during_the_disconnect_wait_keeps_the_connection() {
        tokio::time::pause();
        let actor = idle_actor("disconnect-command", None);
        let guard = connected_with_running_command(&actor).await;
        actor.send(Disconnect).await.unwrap();
        let cmd = command(
            EntityKind::Remote,
            "send_cmd",
            serde_json::json!({ "command": "CURSOR_UP" }),
        );
        // Without a real connection the command itself fails.
        let _ = actor.send(cmd).await.unwrap();
        drop(guard);
        // Time for a close at the end of the wait that must not come.
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(
            (DeviceStatus::Connected, true),
            status_and_want(&actor).await
        );
    }

    #[actix::test]
    async fn skip_reason_after_disconnect() {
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

    type ConnectOutcome = Result<&'static str, &'static str>;
    const LONG: Duration = Duration::from_secs(3600);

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

    #[tokio::test(start_paused = true)]
    async fn command_waits_for_mrp_join() {
        use tokio::time::Instant as TokioInstant;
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
        join.send_replace(Some(TokioInstant::now() + LONG));
        let task = spawn(JoinWait::Deadline);
        settle().await;
        assert!(!task.is_finished(), "MRP join runs");
        join.send_replace(None);
        settle().await;
        assert!(task.is_finished(), "MRP joined");

        // A stalled join holds commands until one end time, not a full wait per command.
        // Own limit: the end time of the join that the test checks.
        let until = TokioInstant::now() + MRP_JOIN_WAIT;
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
        join.send_replace(Some(TokioInstant::now()));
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

    #[test]
    fn siri_without_audio_is_an_error() {
        let event = |chunks, replaced| match siri_event("tv", "voice".into(), 1, chunks, replaced) {
            AssistantEvent::Finished { .. } => None,
            AssistantEvent::Error { data, .. } => Some(data.message),
            _ => Some(String::new()),
        };
        assert_eq!(
            Some("no audio from the Remote".into()),
            event(Ok(Some(0)), false)
        );
        assert_eq!(None, event(Ok(Some(0)), true));
        assert_eq!(
            Some("no audio from the Remote".into()),
            event(Err(ratv::Error::SiriNoAudio), false)
        );
        assert_eq!(None, event(Err(ratv::Error::SiriNoAudio), true));
        assert_eq!(None, event(Ok(Some(3)), false));
        assert_eq!(None, event(Ok(None), false));
        assert!(event(Err(ratv::Error::Timeout), false).is_some());
        assert!(
            event(Err(ratv::Error::SiriNotRecording), false)
                .is_some_and(|m| m.contains("Siri is on"))
        );
        assert_eq!(
            Some("Apple TV is not connected".into()),
            event(Err(ratv::Error::NotConnected(Protocol::Companion)), false)
        );
        assert_eq!(
            Some("MRP is not connected".into()),
            event(Err(ratv::Error::NotConnected(Protocol::Mrp)), false)
        );
    }

    #[test]
    fn chapter_delay_is_valid() {
        assert_eq!(Some(Duration::from_secs(10)), chapter_delay(20.0, 2.0));
        assert_eq!(Some(Duration::from_millis(500)), chapter_delay(0.1, 1.0));
        assert_eq!(None, chapter_delay(f64::INFINITY, 1.0));
        assert_eq!(None, chapter_delay(1e300, 1e-10));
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
