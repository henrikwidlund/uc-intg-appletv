// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Test helpers: a controller with a temporary configuration directory, and Remotes that collect
//! the messages they get.

use crate::config_store::DriverSettings;
use crate::configuration::{HeartbeatSettings, Settings};
use crate::controller::{Controller, NewR2Session, SendWsMessage};
use crate::device::{DeviceAddr, DeviceEvent};
use crate::server::ArtworkStore;
use crate::test_support::until;
use actix::{Actor, Addr, Context, Handler, Message, MessageResult, Recipient};
use serde_json::{Value, json};
use std::ops::Deref;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

/// Collects all messages sent to a Remote, as JSON.
struct Remote(Arc<Mutex<Vec<Value>>>);

impl Actor for Remote {
    type Context = Context<Self>;
}

impl Handler<SendWsMessage> for Remote {
    type Result = ();
    fn handle(&mut self, msg: SendWsMessage, _: &mut Context<Self>) {
        let value = match msg {
            SendWsMessage::Msg(m) => serde_json::to_value(m).expect("json"),
            SendWsMessage::Text(t) => serde_json::from_str(&t).expect("json"),
        };
        self.0.lock().expect("lock").push(value);
    }
}

/// Does nothing. The answer comes after all messages that were queued before it.
#[derive(Message)]
#[rtype(result = "()")]
struct Probe;

impl Handler<Probe> for Remote {
    type Result = ();
    fn handle(&mut self, _: Probe, _: &mut Context<Self>) {}
}

impl Handler<Probe> for Controller {
    type Result = ();
    fn handle(&mut self, _: Probe, _: &mut Context<Self>) {}
}

/// The actor of the device with this key.
#[derive(Message)]
#[rtype(result = "Option<DeviceAddr>")]
pub(crate) struct DeviceActor(pub String);

impl Handler<DeviceActor> for Controller {
    type Result = Option<DeviceAddr>;
    fn handle(&mut self, msg: DeviceActor, _: &mut Context<Self>) -> Self::Result {
        self.devices.get(msg.0.as_str()).map(|d| d.addr.clone())
    }
}

/// The sender of the device events, which the device actors use.
#[derive(Message)]
#[rtype(result = "mpsc::UnboundedSender<DeviceEvent>")]
struct DeviceEvents;

impl Handler<DeviceEvents> for Controller {
    type Result = MessageResult<DeviceEvents>;
    fn handle(&mut self, _: DeviceEvents, _: &mut Context<Self>) -> Self::Result {
        MessageResult(self.device_events.clone())
    }
}

/// Device events that actix handles each time it polls the stream of device events.
const EVENTS_PER_POLL: usize = 16;

/// The sender of the device events, which the device actors use.
pub(crate) async fn device_event_sender(
    controller: &Addr<Controller>,
) -> mpsc::UnboundedSender<DeviceEvent> {
    controller.send(DeviceEvents).await.expect("send")
}

/// Send `events` as a device actor does, on the channel of the device events. Then wait with
/// [`settle`] until the controller handled them. The events are sent after the controller
/// handled the messages that were queued before this call.
pub(crate) async fn device_events(
    controller: &Addr<Controller>,
    events: impl IntoIterator<Item = DeviceEvent>,
    remotes: &[&TestRemote],
) {
    let tx = device_event_sender(controller).await;
    let mut sent = 0_usize;
    for event in events {
        tx.send(event).expect("send");
        sent += 1;
    }
    for _ in 0..sent.div_ceil(EVENTS_PER_POLL).max(1) {
        settle(controller, remotes).await;
    }
}

/// The stored address of the last Remote connection.
#[derive(Message)]
#[rtype(result = "Option<std::net::IpAddr>")]
pub(crate) struct RemoteIp;

impl Handler<RemoteIp> for Controller {
    type Result = Option<std::net::IpAddr>;
    fn handle(&mut self, _: RemoteIp, _: &mut Context<Self>) -> Self::Result {
        self.device_ctx.remote_ip()
    }
}

/// The number of connected Remotes.
#[derive(Message)]
#[rtype(result = "usize")]
pub(crate) struct SessionCount;

impl Handler<SessionCount> for Controller {
    type Result = usize;
    fn handle(&mut self, _: SessionCount, _: &mut Context<Self>) -> Self::Result {
        self.sessions.len()
    }
}

/// Answer when the store has done all queued file jobs.
#[derive(Message)]
#[rtype(result = "()")]
pub(crate) struct FlushStore;

impl Handler<FlushStore> for Controller {
    type Result = ();
    fn handle(&mut self, _: FlushStore, _: &mut Context<Self>) {
        self.store.flush();
    }
}

/// Wait until the actor has stopped, then until the store has done all queued file jobs.
pub(crate) async fn wait_stopped(controller: &Addr<Controller>, actor: &DeviceAddr) {
    until("the actor to stop", || !actor.connected()).await;
    controller.send(FlushStore).await.expect("send");
}

/// A connected test Remote. Derefs to the list of received messages.
pub(crate) struct TestRemote {
    messages: Arc<Mutex<Vec<Value>>>,
    addr: Addr<Remote>,
}

impl TestRemote {
    /// A Remote that is not connected to a controller.
    pub(crate) fn start() -> Self {
        let messages = Arc::default();
        let addr = Remote(Arc::clone(&messages)).start();
        Self { messages, addr }
    }

    /// Where the controller sends the messages for this Remote.
    pub(crate) fn recipient(&self) -> Recipient<SendWsMessage> {
        self.addr.clone().recipient()
    }

    /// Wait until the Remote handled all messages that were sent to it.
    pub(crate) async fn flush(&self) {
        self.addr.send(Probe).await.expect("send");
    }
}

impl Deref for TestRemote {
    type Target = Mutex<Vec<Value>>;
    fn deref(&self) -> &Self::Target {
        &self.messages
    }
}

/// Temporary configuration directory of a test.
pub(crate) fn test_dir(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("uc-intg-appletv-{name}-{}", std::process::id()))
}

/// Start a controller that uses [`test_dir`].
pub(crate) fn controller(name: &str) -> Addr<Controller> {
    new_controller(name).start()
}

/// A controller that uses [`test_dir`] and is not started.
pub(crate) fn new_controller(name: &str) -> Controller {
    let dir = test_dir(name);
    let settings = Settings {
        interface: "127.0.0.1".into(),
        http_port: 0,
        http_port_invalid: false,
        config_home: dir.clone(),
        client_name: "test".into(),
        client_name_changed: false,
        heartbeat: HeartbeatSettings::default(),
    };
    let metadata = serde_json::from_value(json!({})).expect("metadata");
    Controller::new(
        settings,
        DriverSettings::default(),
        metadata,
        ArtworkStore::new(dir.join("artwork")),
    )
}

/// Connect a Remote with the session id `id`.
pub(crate) async fn connect(controller: &Addr<Controller>, id: &str) -> TestRemote {
    let remote = TestRemote::start();
    controller
        .send(NewR2Session {
            addr: remote.recipient(),
            id: id.into(),
            local_ip: None,
        })
        .await
        .expect("send");
    remote
}

/// Wait until the controller handled all queued messages, and then until the Remotes handled
/// all messages from the controller. Timers and spawned tasks are not waited for.
///
/// Device events come on a stream, not in the mailbox. Actix handles up to [`EVENTS_PER_POLL`]
/// stream items each time it polls the stream, and it polls the stream at least once after the
/// mailbox in each poll of the controller. So one call covers up to that many device events that
/// were queued before the controller handled the probe. Use
/// [`device_events`] to send device events.
pub(crate) async fn settle(controller: &Addr<Controller>, remotes: &[&TestRemote]) {
    controller.send(Probe).await.expect("send");
    for remote in remotes {
        remote.flush().await;
    }
}
