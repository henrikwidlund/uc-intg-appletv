// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Apple TV devices: one actor per device, discovery and state.

mod actor;
mod browse;
mod commands;
pub mod discovery;
pub mod state;

#[cfg(test)]
pub(crate) use actor::tests::{TestFn, hold_connect, holds_siri};
pub use actor::{AppleTvActor, DeviceCache};

use crate::artwork::ArtworkStore;
use crate::config_store::{ConfigStore, DeviceConfig, SiriMode};
use crate::entities::EntityKind;
use crate::entities::remote::RemoteRun;
use crate::errors::ServiceError;
use bytes::Bytes;
use serde_json::{Map, Value};
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use tokio::sync::{mpsc, oneshot};
use uc_api::intg::AssistantEvent;
use uc_api::intg::ws::BrowseMediaResponseMsgData;
use uc_api::model::Paging;

/// Shared settings of all device actors.
#[derive(Debug)]
pub struct DeviceContext {
    /// Name shown on the Apple TV.
    pub client_name: String,
    /// Address of the artwork listener. `None` if it listens on all addresses.
    pub artwork_address: Option<IpAddr>,
    /// The artwork listener listens on `::`, so it can also be reached over IPv6.
    pub artwork_ipv6: bool,
    /// Port of the artwork listener.
    pub artwork_port: u16,
    pub store: ConfigStore,
    pub artwork: ArtworkStore,
    /// [`SiriMode`] as `u8`. The setup can change it.
    pub siri_mode: AtomicU8,
}

impl DeviceContext {
    pub fn siri_mode(&self) -> SiriMode {
        SiriMode::from_u8(self.siri_mode.load(Ordering::Relaxed))
    }

    pub fn set_siri_mode(&self, mode: SiriMode) {
        self.siri_mode.store(mode as u8, Ordering::Relaxed);
    }
}

/// The artwork URL settings for a listener bound to `ip`: the address for the URL host, `None`
/// for an unspecified address, and whether the listener also takes IPv6 (only for `::`).
pub fn artwork_host(ip: IpAddr) -> (Option<IpAddr>, bool) {
    let any = ip.is_unspecified();
    ((!any).then_some(ip), any && ip.is_ipv6())
}

/// The pairing does not work with the device at this address: the device rejected the
/// credentials, or another device has the address. Pair again or find the device again.
pub const fn pairing_not_valid(e: &ratv::Error) -> bool {
    e.is_auth() || e.is_other_device()
}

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

/// Event from a device actor to the controller.
// `Config` is rare. A box would cost an allocation for each save.
#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
pub enum DeviceEvent {
    /// Attributes that might have changed, per entity.
    Changes {
        key: Arc<str>,
        changes: Vec<(EntityKind, Map<String, Value>)>,
    },
    /// The configuration changed and must be saved.
    Config {
        key: Arc<str>,
        cfg: DeviceConfig,
        /// Number of [`UpdateConfig`] messages the actor has handled.
        version: u64,
    },
    /// The connection status changed. Also sent when the status stays
    /// [`DeviceStatus::Disconnected`] and `wanted` changes: a disconnect was asked for after the
    /// connection was lost.
    Status {
        key: Arc<str>,
        status: DeviceStatus,
        /// A connection is wanted: a Remote or a command asked for it, and no disconnect was asked
        /// for since. With [`DeviceStatus::Disconnected`], `true` means that the connection was
        /// lost, could not be made, or is made again for a new configuration.
        wanted: bool,
    },
    /// A connect has ended while a connection is wanted, with or without a connection, and the
    /// states of the connection that the actor has at that time are sent. Also sent when a
    /// missing protocol connects later. The controller answers held `get_entity_states` requests
    /// then.
    Settled { key: Arc<str> },
}

/// Connect, and stay connected. If connected, read the state again.
#[derive(Debug)]
pub struct Connect;

/// Disconnect, and stay disconnected until the next `Connect` or command. When connected, waits
/// up to 2 s for a command that is running.
#[derive(Debug)]
pub struct Disconnect;

/// The Siri mode in [`DeviceContext`] changed.
#[derive(Debug)]
pub struct SiriModeChanged;

/// Disconnect and stop the actor.
#[derive(Debug)]
pub struct Stop {
    /// Delete the cache file when the actor stops, after its last save.
    pub remove_cache: bool,
}

/// Save the cache file now.
#[cfg(test)]
#[derive(Debug)]
pub struct SaveCacheNow;

/// New configuration of the device.
#[derive(Debug)]
pub struct UpdateConfig(pub DeviceConfig);

/// Entity command with checked parameters, see [`crate::entities::command::parse`]. Answered
/// when it started; most commands run later.
#[derive(Debug)]
pub struct Command {
    pub kind: EntityKind,
    /// Command name, for the log.
    pub cmd_id: &'static str,
    /// A [`CommandOp::VoiceStart`] is refused: a voice session needs [`VoiceStart`].
    pub op: CommandOp,
}

/// What an entity command does.
#[derive(Debug, Clone, PartialEq)]
pub enum CommandOp {
    /// A media player, remote or select command.
    Run(RemoteRun),
    /// A `voice_start` with the session id of the Remote. The controller sends it to the actor
    /// as [`VoiceStart`].
    VoiceStart { session_id: u32 },
}

/// Id of a voice session, made by the driver. Unique in the driver, so equal session ids of two
/// Remotes stay apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VoiceToken(u64);

impl VoiceToken {
    /// A new token, unique in the driver.
    pub fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// Start a Siri session. Answered when the session started; Siri starts later. The session
/// sends its assistant events on the receiver that [`Self::new`] returns:
/// [`AssistantEvent::Ready`] when Siri listens, if it starts, then one
/// [`AssistantEvent::Finished`] or [`AssistantEvent::Error`] at the end. After an error answer,
/// no event is sent. Otherwise the actor closes the channel without an end event only when it
/// stops.
#[derive(Debug)]
pub struct VoiceStart {
    token: VoiceToken,
    /// Session id of the Remote, for the assistant events.
    session_id: u32,
    events: mpsc::UnboundedSender<AssistantEvent>,
}

impl VoiceStart {
    /// A start for the session `session_id` of the Remote, with a new [`VoiceToken`], and the
    /// receiver of its assistant events.
    pub fn new(session_id: u32) -> (Self, mpsc::UnboundedReceiver<AssistantEvent>) {
        let (events, rx) = mpsc::unbounded_channel();
        let token = VoiceToken::next();
        let start = Self {
            token,
            session_id,
            events,
        };
        (start, rx)
    }

    /// The token for the [`AudioChunk`] and [`VoiceAbort`] messages of the session.
    pub const fn token(&self) -> VoiceToken {
        self.token
    }

    /// The sender of the assistant events, as the actor uses it.
    #[cfg(test)]
    pub(crate) const fn events(&self) -> &mpsc::UnboundedSender<AssistantEvent> {
        &self.events
    }
}

/// End the voice session with this token, at any stage. Siri does not start, or it ends with
/// the audio that was sent. The session still sends its end event. An [`AssistantEvent::Ready`]
/// can still come before it, when Siri was starting.
#[derive(Debug)]
pub struct VoiceAbort {
    pub token: VoiceToken,
}

/// Browse the apps and the Up Next queue.
#[derive(Debug)]
pub struct Browse {
    pub media_id: Option<String>,
    pub paging: Paging,
}

/// PCM audio for a Siri session. Empty data ends the audio.
#[derive(Debug)]
pub struct AudioChunk {
    pub token: VoiceToken,
    pub data: Bytes,
}

/// Message to a device actor. The actor handles one message at a time, in the order they came.
pub enum DeviceMsg {
    Connect,
    Disconnect,
    SiriModeChanged,
    Stop(Stop),
    UpdateConfig(UpdateConfig),
    /// With the channel for the answer, if the sender wants it.
    Command(Command, Option<oneshot::Sender<Result<(), ServiceError>>>),
    Browse(
        Browse,
        oneshot::Sender<Result<BrowseMediaResponseMsgData, ServiceError>>,
    ),
    VoiceStart(VoiceStart, oneshot::Sender<Result<(), ServiceError>>),
    VoiceAbort(VoiceAbort),
    AudioChunk(AudioChunk),
    /// Runs the function on the actor.
    #[cfg(test)]
    Run(TestFn),
}

macro_rules! device_msg_from {
    ($($name:ident),*) => {
        $(impl From<$name> for DeviceMsg {
            fn from(_: $name) -> Self {
                Self::$name
            }
        })*
    };
    ($($name:ident($inner:ident)),*) => {
        $(impl From<$inner> for DeviceMsg {
            fn from(msg: $inner) -> Self {
                Self::$name(msg)
            }
        })*
    };
}

device_msg_from!(Connect, Disconnect, SiriModeChanged);
device_msg_from!(
    Stop(Stop),
    UpdateConfig(UpdateConfig),
    VoiceAbort(VoiceAbort),
    AudioChunk(AudioChunk)
);

impl From<Command> for DeviceMsg {
    fn from(msg: Command) -> Self {
        Self::Command(msg, None)
    }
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
        DeviceMsg::Command(self, Some(reply))
    }
}

impl Request for VoiceStart {
    type Reply = Result<(), ServiceError>;

    fn into_msg(self, reply: oneshot::Sender<Self::Reply>) -> DeviceMsg {
        DeviceMsg::VoiceStart(self, reply)
    }
}

impl Request for Browse {
    type Reply = Result<BrowseMediaResponseMsgData, ServiceError>;

    fn into_msg(self, reply: oneshot::Sender<Self::Reply>) -> DeviceMsg {
        DeviceMsg::Browse(self, reply)
    }
}

/// The device actor has stopped: a message was not handled, or its answer did not come.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceStopped;

/// Address of a device actor. Clones send to the same actor. The channel has no limit, so a
/// message is queued at once.
#[derive(Clone)]
pub struct DeviceAddr {
    tx: mpsc::UnboundedSender<DeviceMsg>,
}

impl DeviceAddr {
    pub(crate) const fn new(tx: mpsc::UnboundedSender<DeviceMsg>) -> Self {
        Self { tx }
    }

    /// Queue a message. It is dropped if the actor has stopped.
    pub fn do_send(&self, msg: impl Into<DeviceMsg>) {
        let _ = self.tx.send(msg.into());
    }

    /// Queue a message now and return its answer. The message is queued before the returned
    /// future runs, so it keeps its place before later messages.
    pub fn send<M: Request>(
        &self,
        msg: M,
    ) -> impl Future<Output = Result<M::Reply, DeviceStopped>> + use<M> {
        let (reply, answer) = oneshot::channel();
        // A stopped actor drops the message, and with it the reply channel.
        let _ = self.tx.send(msg.into_msg(reply));
        async move { answer.await.map_err(|_| DeviceStopped) }
    }

    /// `false` when the actor has stopped.
    #[cfg(test)]
    pub(crate) fn connected(&self) -> bool {
        !self.tx.is_closed()
    }

    /// An address without an actor. Messages to it are dropped.
    #[cfg(test)]
    pub(crate) fn closed() -> Self {
        Self::new(mpsc::unbounded_channel().0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    #[test]
    fn artwork_host_of_the_listen_address() {
        let v4 = IpAddr::from([192, 0, 2, 9]);
        let v6 = IpAddr::from(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 9));
        assert_eq!((None, false), artwork_host(Ipv4Addr::UNSPECIFIED.into()));
        assert_eq!((None, true), artwork_host(Ipv6Addr::UNSPECIFIED.into()));
        assert_eq!((Some(v4), false), artwork_host(v4));
        assert_eq!((Some(v6), false), artwork_host(v6));
    }
}
