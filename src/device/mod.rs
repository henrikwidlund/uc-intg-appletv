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

use crate::config_store::{ConfigStore, DeviceConfig, SiriMode};
use crate::entities::EntityKind;
use crate::errors::ServiceError;
use crate::server::ArtworkStore;
use bytes::Bytes;
use serde_json::{Map, Value};
use std::net::IpAddr;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use tokio::sync::{mpsc, oneshot};
use uc_api::intg::AssistantEvent;
use uc_api::intg::ws::BrowseMediaResponseMsgData;
use uc_api::model::Paging;

/// Shared settings of all device actors.
#[derive(Debug)]
pub struct DeviceContext {
    /// Name shown on the Apple TV.
    pub client_name: String,
    /// Address of the HTTP server for the artwork route. `None` if it listens on all interfaces.
    pub http_address: Option<IpAddr>,
    /// The HTTP server listens on `::`, so it can also be reached over IPv6.
    pub http_ipv6: bool,
    pub http_port: u16,
    pub store: ConfigStore,
    pub artwork: ArtworkStore,
    /// [`SiriMode`] as `u8`. The setup can change it.
    pub siri_mode: AtomicU8,
    /// Local address of the last Remote connection, for artwork URLs. The Remote can reach the
    /// driver there.
    pub(crate) remote_ip: Mutex<Option<IpAddr>>,
}

impl DeviceContext {
    pub fn siri_mode(&self) -> SiriMode {
        SiriMode::from_u8(self.siri_mode.load(Ordering::Relaxed))
    }

    pub fn set_siri_mode(&self, mode: SiriMode) {
        self.siri_mode.store(mode as u8, Ordering::Relaxed);
    }

    pub fn remote_ip(&self) -> Option<IpAddr> {
        *self
            .remote_ip
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Store the address of a new Remote connection. A loopback address does not replace an
    /// address that is not loopback: otherwise a program on the same host would break the
    /// artwork of a Remote on the network. Returns `true` if the stored address changed.
    pub fn set_remote_ip(&self, ip: IpAddr) -> bool {
        // An IPv4 address can come as an IPv6 address on a `::` listener.
        let ip = ip.to_canonical();
        let mut stored = self
            .remote_ip
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let replace = replaces_remote_ip(*stored, ip);
        if replace {
            *stored = Some(ip);
        }
        replace
    }
}

/// A new Remote address `new` replaces `old`, unless it is the same, or it is a loopback address
/// and `old` is an address that is not loopback. Both are canonical (see
/// [`IpAddr::to_canonical`]).
fn replaces_remote_ip(old: Option<IpAddr>, new: IpAddr) -> bool {
    old != Some(new) && (!new.is_loopback() || old.is_none_or(|o| o.is_loopback()))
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
    Status {
        key: Arc<str>,
        status: DeviceStatus,
    },
    /// For the Remote connection `ws_id`, which started the voice session.
    Assistant {
        ws_id: Arc<str>,
        event: AssistantEvent,
    },
    /// A command with a [`Reply`] started. Sent before the events of the command.
    Accepted(Reply),
    /// A connect has ended while a connection is wanted, with or without a connection, and the
    /// states of the connection that the actor has at that time are sent. Also sent when a
    /// missing protocol connects later. The controller answers held `get_entity_states` requests
    /// then.
    Settled {
        key: Arc<str>,
    },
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

/// The Remote address in [`DeviceContext`] changed: build the artwork URL again.
#[derive(Debug)]
pub struct RemoteAddressChanged;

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

/// Entity command. Answered after the parameters are checked; the command runs later.
#[derive(Debug)]
pub struct Command {
    pub kind: EntityKind,
    pub cmd_id: String,
    pub params: Option<Map<String, Value>>,
    /// The request to answer with [`DeviceEvent::Accepted`] when the command started. Set for
    /// voice assistant commands: the answer must come before their assistant events. The
    /// controller can send an error event first when it stops the device.
    pub reply: Option<Reply>,
}

/// Remote request of a command.
#[derive(Debug)]
pub struct Reply {
    pub ws_id: Arc<str>,
    pub req_id: u32,
}

/// Browse the apps and the Up Next queue.
#[derive(Debug)]
pub struct Browse {
    pub media_id: Option<String>,
    pub paging: Paging,
}

/// PCM audio for a Siri session. Empty data ends the session.
#[derive(Debug)]
pub struct AudioChunk {
    /// The Remote connection that sends the audio.
    pub ws_id: Arc<str>,
    /// Session id of that Remote.
    pub session_id: u32,
    pub data: Bytes,
}

/// Message to a device actor. The actor handles one message at a time, in the order they came.
pub enum DeviceMsg {
    Connect,
    Disconnect,
    SiriModeChanged,
    RemoteAddressChanged,
    Stop(Stop),
    UpdateConfig(UpdateConfig),
    /// With the channel for the answer, if the sender wants it.
    Command(Command, Option<oneshot::Sender<Result<(), ServiceError>>>),
    Browse(
        Browse,
        oneshot::Sender<Result<BrowseMediaResponseMsgData, ServiceError>>,
    ),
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

device_msg_from!(Connect, Disconnect, SiriModeChanged, RemoteAddressChanged);
device_msg_from!(
    Stop(Stop),
    UpdateConfig(UpdateConfig),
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

    #[test]
    fn loopback_does_not_replace_a_network_address() {
        let lan = IpAddr::from([192, 0, 2, 20]);
        let other = IpAddr::from([192, 0, 2, 21]);
        let lo = IpAddr::from([127, 0, 0, 1]);
        let lo6 = IpAddr::V6(std::net::Ipv6Addr::LOCALHOST);
        assert!(replaces_remote_ip(None, lo), "first address");
        assert!(replaces_remote_ip(Some(lo), lan));
        assert!(replaces_remote_ip(Some(lan), other));
        assert!(replaces_remote_ip(Some(lo), lo6));
        assert!(!replaces_remote_ip(Some(lan), lan), "same address");
        assert!(!replaces_remote_ip(Some(lan), lo));
        assert!(!replaces_remote_ip(Some(lan), lo6));
    }

    #[test]
    fn mapped_loopback_does_not_replace_a_network_address() {
        let mapped = |ip: std::net::Ipv4Addr| IpAddr::V6(ip.to_ipv6_mapped());
        let lan = std::net::Ipv4Addr::new(192, 0, 2, 20);
        let canonical = |ip: IpAddr| ip.to_canonical();
        assert_eq!(IpAddr::V4(lan), canonical(mapped(lan)));
        let lo = canonical(mapped(std::net::Ipv4Addr::LOCALHOST));
        assert!(
            !replaces_remote_ip(Some(IpAddr::V4(lan)), lo),
            "mapped loopback"
        );
        assert!(!replaces_remote_ip(
            Some(IpAddr::V4(lan)),
            canonical(mapped(lan))
        ));
    }
}
