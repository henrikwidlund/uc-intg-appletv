// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Apple TV devices: one actor per device, discovery and state.

mod actor;
mod browse;
pub(crate) mod commands;
pub mod discovery;
pub mod state;

#[cfg(test)]
pub(crate) use actor::tests::{
    MAX_WAITING, TestFn, connecting_actor, local, panic_msg, save_cache_now, volume_control_msg,
    waiting_commands,
};
pub use actor::{AppleTvActor, DeviceCache};
pub use commands::Seek;

use crate::apple_music::AppleMusic;
use crate::apple_music::token::DeveloperToken;
use crate::config_store::{DeviceConfig, FileStore};
use crate::entities::media_player::MediaFeatures;
use crate::entities::remote::{PressAndHold, RemoteRun};
use crate::entities::{Change, EntityKind};
use crate::errors::ServiceError;
use bytes::Bytes;
use std::cell::Cell;
use std::convert::Infallible;
use std::fmt;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;
use ucr_integration::artwork::ArtworkStore;
use ucr_integration::entity::{Entity, MediaPlayer};
use ucr_integration::media::{BrowseResult, Paging, SearchResult};
use ucr_integration::voice::VoiceError;

/// Shared settings of all device actors.
#[derive(Debug)]
pub struct DeviceContext {
    /// Name shown on the Apple TV.
    pub client_name: String,
    /// The settings and cache files.
    pub store: FileStore,
    /// The artwork store of the library. It scales, caches and serves the images that have no
    /// URL. Each device uses its own scope, named by the device key.
    pub artwork: ArtworkStore,
    /// The remote entities and the media players have the press-and-hold feature, see
    /// [`ENV_PRESS_AND_HOLD`](crate::configuration::ENV_PRESS_AND_HOLD).
    pub press_and_hold: bool,
    /// The stored Apple Music developer token. The search features of the media players follow
    /// it (ADR 0039).
    pub developer_token: watch::Receiver<Option<DeveloperToken>>,
    /// The client of the Apple Music API and the languages of the Remotes.
    pub apple_music: AppleMusic,
}

impl DeviceContext {
    /// A developer token is stored: the media players have the search features.
    pub fn search(&self) -> bool {
        self.developer_token.borrow().is_some()
    }
}

/// The pairing does not work with the device at this address: the device rejected the
/// credentials, or another device has the address. Pair again or find the device again.
pub const fn pairing_not_valid(e: &ratv::Error) -> bool {
    e.is_auth() || e.is_other_device()
}

/// An MRP connect failed because of the AirPlay password: the Apple TV asks for one that the
/// connect did not have, did not accept the one of the connect, or has locked its password
/// check after wrong passwords. Storing the password in the setup fixes it.
pub const fn password_error(e: &ratv::Error) -> bool {
    e.is_password_required() || e.is_password_rejected() || e.is_password_locked()
}

/// Text of the error for a request to a device actor that has stopped. See [`crate::panics`].
pub const DEVICE_STOPPED: &str = "The Apple TV is not available";

/// Current time in MRP time, for playback positions.
pub fn now() -> f64 {
    ratv::mrp::cocoa_time(std::time::SystemTime::now())
}

/// Connection status of an Apple TV. Diagram: `docs/ARCHITECTURE.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceStatus {
    Disconnected,
    Connecting,
    Connected,
    /// Pairing is not valid anymore. No reconnect until the next connect request or a change
    /// of pairing, address or device ids.
    AuthError,
}

/// Event from a device actor to the link of its device.
#[derive(Debug)]
pub enum DeviceEvent {
    /// Attributes of one entity that might have changed. The actor sends the changes of one
    /// state update in a row, without a wait between them, so the link finds them queued
    /// together.
    Change(Change),
    /// The connection status changed. Also sent when the status stays
    /// [`DeviceStatus::Disconnected`] and `wanted` changes: a disconnect was asked for after the
    /// connection was lost.
    Status {
        status: DeviceStatus,
        /// A connection is wanted: a Remote or a command asked for it, and no disconnect was asked
        /// for since. With [`DeviceStatus::Disconnected`], `true` means that the connection was
        /// lost, could not be made, or is made again for a new configuration.
        wanted: bool,
        /// The device rejected the credentials: pairing again fixes it. Only with
        /// [`DeviceStatus::AuthError`]. `false` when another device has the address.
        rejected: bool,
    },
    /// A new definition of the media player: its features or its name changed, or the actor
    /// started. The library sends nothing for a definition that the entity has.
    MediaPlayer(Box<Entity<MediaPlayer>>),
    /// The mark of the device for a needed AirPlay password changed. `true`: the last MRP connect
    /// ended with a password error (see [`password_error`]), and MRP is left out. It is not a
    /// status: the device stays connected with Companion.
    PasswordNeeded(bool),
    /// The mark of the device for an Apple TV that allows only people of its home changed.
    /// `true`: the Apple TV refused the last MRP connect because of its `Allow Access` setting
    /// (see [`ratv::Error::is_access_denied`]). It is not a status: the device stays connected
    /// with Companion.
    AccessDenied(bool),
    /// Makes the link panic.
    #[cfg(test)]
    Panic,
}

/// The device found new values on the network: the configuration changed and must be saved.
/// Sent by a device actor to the device manager.
#[derive(Debug)]
pub struct ConfigChanged {
    /// The key of the actor that sent it.
    pub key: Arc<str>,
    /// The configuration with the new values.
    pub cfg: DeviceConfig,
    /// Number of [`DeviceMsg::UpdateConfig`] messages the actor has handled.
    pub version: u64,
}

/// Where a device actor sends its events: each [`DeviceEvent`] goes to the link of the device,
/// each [`ConfigChanged`] to the device manager.
pub struct EventSink {
    events: mpsc::UnboundedSender<DeviceEvent>,
    configs: mpsc::UnboundedSender<ConfigChanged>,
}

impl EventSink {
    /// A sink that sends configurations to `configs`, and the receiver of its [`DeviceEvent`]s.
    pub fn channel(
        configs: mpsc::UnboundedSender<ConfigChanged>,
    ) -> (Self, mpsc::UnboundedReceiver<DeviceEvent>) {
        let (events, rx) = mpsc::unbounded_channel();
        (Self { events, configs }, rx)
    }

    /// Queue `event` for the link. It is dropped if the link is gone.
    pub fn send_event(&self, event: DeviceEvent) {
        let _ = self.events.send(event);
    }

    /// Queue `changed` for the device manager. It is dropped if the device manager is gone.
    pub fn send_config(&self, changed: ConfigChanged) {
        let _ = self.configs.send(changed);
    }
}

/// What a new device actor gets.
pub struct ActorStart {
    /// Shared with the device manager, which uses it to tell this actor from an older one.
    pub key: Arc<str>,
    pub cfg: DeviceConfig,
    pub cache: DeviceCache,
    pub ctx: Arc<DeviceContext>,
    /// To the link of the device and to the device manager.
    pub sink: EventSink,
    /// The features of the media player definition that the entity has. Shared by the actors of
    /// the device: each new actor reads it, and the actor writes it at each update.
    pub features: Rc<Cell<MediaFeatures>>,
}

/// Entity command with checked parameters. Answered when it started; most commands run later.
#[derive(Debug)]
pub struct Command {
    pub kind: EntityKind,
    /// Command name, for the log.
    pub name: &'static str,
    /// What the media player, remote or select command does.
    pub run: RemoteRun,
}

impl Command {
    /// A command that runs as a command of the remote entity.
    pub(crate) const fn remote(name: &'static str, run: RemoteRun) -> Self {
        Self {
            kind: EntityKind::Remote,
            name,
            run,
        }
    }
}

/// Press-and-hold command of the remote entity or the media player. Answered when it started: the
/// hold of a button runs later, and a release ends it later.
#[derive(Debug)]
pub struct HoldCommand {
    /// Command name, for the log.
    pub name: &'static str,
    pub command: PressAndHold,
}

/// Id of a voice session, made by the driver. Unique in the driver. A Remote can use a session
/// id again, and the abort of one session and the start of the next one can reach the actor in
/// any order: the token tells which session an abort is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VoiceToken(u64);

impl VoiceToken {
    /// A new token, unique in the driver.
    fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// Event of a Siri session, from the device actor to the voice handler.
#[derive(Debug)]
pub enum SiriEvent {
    /// Siri listens, or the Apple TV is asleep and the actor wakes it for Siri. The handler sends
    /// the PCM audio of the Remote on this queue and waits while it is full. Audio that comes
    /// during the wake stays in the queue until Siri has started. Dropping the sender ends the
    /// audio. The queue closes when the session ends on the actor: the end event follows.
    Ready(mpsc::Sender<Bytes>),
    /// The session has ended on the actor, with this result for the Remote.
    End(Result<(), VoiceError>),
}

/// Start a Siri session. Answered when the session started; Siri starts later. The session
/// sends its events on the receiver that [`Self::new`] returns: [`SiriEvent::Ready`] when Siri
/// listens or the wake of a sleeping Apple TV starts, if the session comes that far, then one
/// [`SiriEvent::End`]. After an error answer, no event is sent. Otherwise the actor closes the
/// channel without an end event only when it stops.
#[derive(Debug)]
pub struct VoiceStart {
    token: VoiceToken,
    /// Session id of the Remote, for the log.
    session_id: u32,
    events: mpsc::UnboundedSender<SiriEvent>,
    /// The start of the voice handler plus the time limit of the voice session. The library ends
    /// the session at this time or earlier. `None` for a time that the clock cannot hold.
    ends: Option<Instant>,
}

impl VoiceStart {
    /// A start for the session `session_id` of the Remote, with a new [`VoiceToken`], and the
    /// receiver of its events. `limit` is the time limit of the voice session, from now.
    pub fn new(session_id: u32, limit: Duration) -> (Self, mpsc::UnboundedReceiver<SiriEvent>) {
        let (events, rx) = mpsc::unbounded_channel();
        let token = VoiceToken::next();
        let start = Self {
            token,
            session_id,
            events,
            ends: Instant::now().checked_add(limit),
        };
        (start, rx)
    }

    /// The token for the [`DeviceMsg::VoiceAbort`] message of the session.
    pub const fn token(&self) -> VoiceToken {
        self.token
    }

    /// The sender of the events, as the actor uses it.
    #[cfg(test)]
    pub(crate) const fn events(&self) -> &mpsc::UnboundedSender<SiriEvent> {
        &self.events
    }

    /// The end of the voice session, as the handler gave it.
    #[cfg(test)]
    pub(crate) const fn ends(&self) -> Option<Instant> {
        self.ends
    }
}

/// Browse the apps, the Up Next queue and Apple Music.
#[derive(Debug)]
pub struct Browse {
    pub media_id: Option<String>,
    /// Checked by the library: the page is 1 or more, the limit is 1 to 100.
    pub paging: Paging,
}

/// Search Apple Music. `Debug` leaves out the search text.
pub struct Search {
    /// What the user typed. Never logged.
    pub query: String,
    /// The folder to search in. `None` for all media.
    pub media_id: Option<String>,
    /// The media classes to search for. Empty for all.
    pub media_classes: Vec<String>,
    /// Checked by the library: the page is 1 or more, the limit is 1 to 100.
    pub paging: Paging,
}

impl fmt::Debug for Search {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Search")
            .field("media_id", &self.media_id)
            .field("media_classes", &self.media_classes)
            .field("paging", &self.paging)
            .finish_non_exhaustive()
    }
}

/// Message to a device actor. The actor handles one message at a time, in the order they came.
pub enum DeviceMsg {
    /// Connect, and stay connected. If connected, read the state again. If a connect runs and
    /// fails for another reason than the pairing, the next one starts without the reconnect
    /// delay.
    Connect,
    /// Disconnect, and stay disconnected until the next `Connect`, `StandbyEnded` or command.
    /// Long remote runs end. When connected, waits up to 2 s for a single command that is
    /// running.
    Disconnect,
    /// The Remote went to standby and left it before the link saw the standby, for example
    /// while the driver was suspended with the Remote. The release can also be another release
    /// of the last Remote, such as a disconnect or an unsubscribe. Long remote runs that send end,
    /// and so does a kept hold whose run started. Commands, long runs and hold begins that wait are
    /// kept and sent. Then as `Connect`: connect, or read the state again when connected.
    /// Nothing closes.
    StandbyEnded,
    /// Disconnect and stop the actor.
    Stop {
        /// Delete the cache file when the actor stops, after its last save.
        remove_cache: bool,
        /// Dropped when the actor has stopped and the send of its lost ends at the stop has
        /// ended, so its receiver can wait for both. Nothing can be sent on it.
        done: Option<oneshot::Sender<Infallible>>,
    },
    /// New configuration of the device.
    UpdateConfig(DeviceConfig),
    /// The setup stored the AirPlay password that the device has, entered again. The
    /// configuration stays. MRP is tried with the password as after another password in
    /// `UpdateConfig`.
    PasswordStored,
    /// With the channel for the answer.
    Command(Command, oneshot::Sender<Result<(), ServiceError>>),
    /// With the channel for the answer.
    Hold(HoldCommand, oneshot::Sender<Result<(), ServiceError>>),
    /// With the channel for the answer.
    Browse(Browse, oneshot::Sender<Result<BrowseResult, ServiceError>>),
    /// With the channel for the answer.
    Search(Search, oneshot::Sender<Result<SearchResult, ServiceError>>),
    /// With the channel for the answer.
    VoiceStart(VoiceStart, oneshot::Sender<Result<(), ServiceError>>),
    /// End the voice session with this token, at any stage. Siri does not start, or it ends with
    /// the audio that was sent. The session still sends its end event. A [`SiriEvent::Ready`]
    /// can still come before it, when Siri was starting.
    VoiceAbort(VoiceToken),
    /// Runs the function on the actor.
    #[cfg(test)]
    Run(TestFn),
}

/// A message with an answer, see [`DeviceAddr::send`].
pub trait Request {
    type Reply;

    /// The message, with the channel for the answer.
    fn into_msg(self, reply: oneshot::Sender<Self::Reply>) -> DeviceMsg;
}

impl Request for Command {
    type Reply = Result<(), ServiceError>;

    fn into_msg(self, reply: oneshot::Sender<Self::Reply>) -> DeviceMsg {
        DeviceMsg::Command(self, reply)
    }
}

impl Request for HoldCommand {
    type Reply = Result<(), ServiceError>;

    fn into_msg(self, reply: oneshot::Sender<Self::Reply>) -> DeviceMsg {
        DeviceMsg::Hold(self, reply)
    }
}

impl Request for VoiceStart {
    type Reply = Result<(), ServiceError>;

    fn into_msg(self, reply: oneshot::Sender<Self::Reply>) -> DeviceMsg {
        DeviceMsg::VoiceStart(self, reply)
    }
}

impl Request for Browse {
    type Reply = Result<BrowseResult, ServiceError>;

    fn into_msg(self, reply: oneshot::Sender<Self::Reply>) -> DeviceMsg {
        DeviceMsg::Browse(self, reply)
    }
}

impl Request for Search {
    type Reply = Result<SearchResult, ServiceError>;

    fn into_msg(self, reply: oneshot::Sender<Self::Reply>) -> DeviceMsg {
        DeviceMsg::Search(self, reply)
    }
}

/// The device actor has stopped: a message was not handled, or its answer did not come.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceStopped;

/// Address of a device actor. Clones share the address: when the device manager restarts the
/// device, after a panic or for a setup of a device that failed, it points the address to the
/// new actor, see [`Self::repoint`]. The channel has no limit, so a message is queued at once.
#[derive(Clone)]
pub struct DeviceAddr {
    tx: Arc<Mutex<mpsc::UnboundedSender<DeviceMsg>>>,
}

impl DeviceAddr {
    pub(crate) fn new(tx: mpsc::UnboundedSender<DeviceMsg>) -> Self {
        Self {
            tx: Arc::new(Mutex::new(tx)),
        }
    }

    /// Queue a message. It is dropped if the actor has stopped.
    pub fn do_send(&self, msg: impl Into<DeviceMsg>) {
        let msg = msg.into();
        let _ = self.sender().send(msg);
    }

    /// Queue a message now and return its answer. The message is queued before the returned
    /// future runs, so it keeps its place before later messages.
    pub fn send<M: Request>(
        &self,
        msg: M,
    ) -> impl Future<Output = Result<M::Reply, DeviceStopped>> + use<M> {
        let (reply, answer) = oneshot::channel();
        let msg = msg.into_msg(reply);
        // A stopped actor drops the message, and with it the reply channel.
        let _ = self.sender().send(msg);
        async move { answer.await.map_err(|_| DeviceStopped) }
    }

    /// Send the messages of this address and of each clone to `tx`. Messages that were sent
    /// before stay with the old receiver.
    pub(crate) fn repoint(&self, tx: mpsc::UnboundedSender<DeviceMsg>) {
        *self.sender() = tx;
    }

    /// The sender of the actor. Nothing panics while the lock is held, so a poisoned lock is
    /// used as it is.
    fn sender(&self) -> MutexGuard<'_, mpsc::UnboundedSender<DeviceMsg>> {
        self.tx.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `false` when the actor has stopped.
    #[cfg(test)]
    pub(crate) fn connected(&self) -> bool {
        !self.sender().is_closed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config_store::tests::device;
    use crate::entities::media_player::PlayerChange;

    /// The sink sends each configuration to the device manager, and each status and change to
    /// the link, in the order of the sends.
    #[test]
    fn the_sink_sends_configs_to_the_manager_and_the_rest_to_the_link() {
        let (configs, mut configs_rx) = mpsc::unbounded_channel();
        let (sink, mut events) = EventSink::channel(configs);
        let key: Arc<str> = "A".into();
        sink.send_event(DeviceEvent::Status {
            status: DeviceStatus::Connected,
            wanted: true,
            rejected: false,
        });
        sink.send_config(ConfigChanged {
            key: key.clone(),
            cfg: device(),
            version: 3,
        });
        sink.send_event(DeviceEvent::Change(Change::MediaPlayer(
            PlayerChange::default(),
        )));

        let changed = configs_rx.try_recv().expect("a configuration");
        assert!(Arc::ptr_eq(&key, &changed.key));
        assert_eq!((3, device()), (changed.version, changed.cfg));
        assert!(configs_rx.try_recv().is_err());
        assert!(matches!(
            events.try_recv(),
            Ok(DeviceEvent::Status {
                status: DeviceStatus::Connected,
                wanted: true,
                rejected: false,
            })
        ));
        assert!(matches!(
            events.try_recv(),
            Ok(DeviceEvent::Change(Change::MediaPlayer(_)))
        ));
        assert!(events.try_recv().is_err());
    }

    /// A send after the link and the device manager are gone is dropped.
    #[test]
    fn a_send_without_a_receiver_is_dropped() {
        let (configs, configs_rx) = mpsc::unbounded_channel();
        let (sink, events) = EventSink::channel(configs);
        drop((configs_rx, events));
        sink.send_event(DeviceEvent::Change(Change::MediaPlayer(
            PlayerChange::default(),
        )));
        sink.send_config(ConfigChanged {
            key: "A".into(),
            cfg: device(),
            version: 0,
        });
    }
}
