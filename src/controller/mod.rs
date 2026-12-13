// Copyright (c) 2022 Unfolded Circle ApS, Markus Zehnder <markus.z@unfoldedcircle.com>
// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Central controller: handles the Integration-API messages and the Apple TV device actors.

mod devices;
mod handler;
mod messages;
#[cfg(test)]
pub(crate) mod test_util;

pub(crate) use handler::driver_version;
pub use messages::*;

use crate::artwork::ArtworkStore;
use crate::config_store::{ConfigStore, DriverSettings};
use crate::configuration::{DEF_SETUP_TIMEOUT_SEC, ENV_SETUP_TIMEOUT, Settings};
use crate::controller::devices::{Device, HeldStates, VoiceSession};
use crate::controller::handler::{AbortDriverSetup, SetupState};
use crate::device::{DeviceContext, DeviceEvent, VoiceToken, artwork_host};
use crate::errors::ServiceError;
use actix::prelude::{Actor, Context, Recipient, SendError};
use actix::{AsyncContext, SpawnHandle};
use bytestring::ByteString;
use log::{debug, error, info, warn};
use rust_fsm::state_machine;
use serde::Serialize;
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::env;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::AtomicU8;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_stream::wrappers::UnboundedReceiverStream;
use uc_api::intg::{DeviceState, IntegrationDriverUpdate};
use uc_api::ws::{EventCategory, WsMessage};

// Driver operation mode. Diagram: `docs/ARCHITECTURE.md`.
state_machine! {
    #[derive(Debug, Clone, PartialEq, Eq)]
    pub operation_mode(RequireSetup)

    RequireSetup => {
        ConfigurationAvailable => Running,
        AbortSetup => RequireSetup,
        SetupDriverRequest => SetupFlow [SetupFlowTimer],
    },
    Running => {
        SetupDriverRequest => SetupFlow [SetupFlowTimer],
        AbortSetup => RequireSetup,
    },
    SetupFlow => {
        RequestUserInput => WaitSetupUserData,
        Successful => Running [CancelSetupFlowTimer],
        SetupError => SetupError [CancelSetupFlowTimer],
        AbortSetup => RequireSetup [CancelSetupFlowTimer],
    },
    WaitSetupUserData => {
        SetupUserData => SetupFlow,
        SetupError => SetupError [CancelSetupFlowTimer],
        AbortSetup => RequireSetup [CancelSetupFlowTimer],
    },
    SetupError => {
        ConfigurationAvailable => Running,
        AbortSetup => RequireSetup,
        SetupDriverRequest => SetupFlow [SetupFlowTimer],
        SetupError => SetupError,
    }
}

/// One connected Remote.
#[allow(clippy::struct_excessive_bools)]
struct R2Session {
    recipient: Recipient<SendWsMessage>,
    /// Id of the last request message from the driver to the Remote.
    last_req_id: u32,
    standby: bool,
    /// The Remote sent the `disconnect` event and wants no device connections until `connect`,
    /// `exit_standby` or its next request.
    devices_off: bool,
    subscribed_entities: HashSet<String>,
    /// Subscribed to all entities: `subscribe_events` without entity ids.
    subscribe_all: bool,
    /// The Remote read the entity states. Before that, `subscribe_events` sends nothing,
    /// because the Remote reads all states anyway, and changes in standby are not kept.
    states_read: bool,
    /// Entities whose current state the Remote may not have: changed after the states were read
    /// while not subscribed or while in standby, or left out of the answer. They are sent when
    /// subscribed, or when the Remote wakes up if subscribed already.
    stale: HashSet<String>,
}

impl R2Session {
    fn new(recipient: Recipient<SendWsMessage>) -> Self {
        Self {
            recipient,
            last_req_id: 0,
            standby: false,
            devices_off: false,
            subscribed_entities: HashSet::default(),
            subscribe_all: false,
            states_read: false,
            stale: HashSet::default(),
        }
    }

    /// The Remote is awake and wants device connections.
    const fn awake(&self) -> bool {
        !self.standby && !self.devices_off
    }

    /// The Remote subscribed to an entity of the device with `key`. No subscription means no
    /// connection, also when `get_entity_states` returns all entities.
    fn uses(&self, key: &str) -> bool {
        self.subscribe_all
            || self
                .subscribed_entities
                .iter()
                .any(|id| devices::is_of_device(id, key))
    }

    /// The Remote gets events of this entity.
    fn wants(&self, entity_id: &str) -> bool {
        self.subscribe_all || self.subscribed_entities.contains(entity_id)
    }

    /// Changes of this entity must be kept: for a later subscription, or until the Remote wakes
    /// up.
    fn tracks(&self, entity_id: &str) -> bool {
        self.keeps(self.wants(entity_id))
    }

    /// [`Self::tracks`] for an entity, with `wants` from [`Self::wants`].
    /// A subscribed entity is kept only in standby, and only [`Controller::wake`] ends standby.
    const fn keeps(&self, wants: bool) -> bool {
        self.states_read && (self.standby || !wants)
    }

    const fn new_msg_id(&mut self) -> u32 {
        self.last_req_id += 1;
        self.last_req_id
    }
}

/// Central controller handling the Integration-API messages.
pub struct Controller {
    /// Connected Remotes.
    sessions: HashMap<Arc<str>, R2Session>,
    /// Driver state reported to the Remote: error while one device has invalid credentials.
    /// Apple TV availability is shown with the entity states.
    device_state: DeviceState,
    drv_metadata: IntegrationDriverUpdate,
    /// State machine for the driver state: setup flow or running.
    machine: operation_mode::StateMachine,
    /// Driver setup timeout handle.
    setup_timeout: Option<SpawnHandle>,
    /// State of the active setup flow.
    setup: Option<SetupState>,
    /// Session that started the active setup flow.
    setup_owner: Option<Arc<str>>,
    /// Id of the setup flow. Changes on each start and end, so that old setup tasks are ignored.
    setup_flow: u32,
    /// Running pairing of the setup flow. An abort stops it, so it cannot finish later.
    pairing: Option<SpawnHandle>,
    /// A first setup or a reset: when an Apple TV is paired, a matching configured device keeps
    /// its key, id and name, and all other devices are removed. Nothing is removed if no Apple TV
    /// is paired. Discovery also shows configured devices. A restore replaces all devices on its
    /// own.
    setup_replace: bool,
    store: ConfigStore,
    driver_settings: DriverSettings,
    device_ctx: Arc<DeviceContext>,
    /// Configured Apple TVs by device key.
    devices: HashMap<Arc<str>, Device>,
    /// Where the device actors send their events. One channel for all of them keeps the order
    /// in which they were sent.
    device_events: mpsc::UnboundedSender<DeviceEvent>,
    /// The receiver of `device_events`, until the controller starts.
    device_events_rx: Option<mpsc::UnboundedReceiver<DeviceEvent>>,
    /// Last sent attributes by entity id.
    entities: HashMap<String, serde_json::Map<String, serde_json::Value>>,
    /// Active voice sessions, by the token that the driver made for each.
    voice_sessions: HashMap<VoiceToken, VoiceSession>,
    /// The latest voice session of each Remote connection and its session id. The audio of the
    /// Remote goes to it. Each Remote counts its own session ids.
    voice_ids: HashMap<(Arc<str>, u32), VoiceToken>,
    /// The `get_entity_states` requests that wait for a connect, oldest first, see
    /// [`Controller::hold_states`].
    held_states: Vec<HeldStates>,
    /// The id of the last held request.
    last_held: u64,
}

impl Controller {
    pub fn new(
        settings: Settings,
        driver_settings: DriverSettings,
        drv_metadata: IntegrationDriverUpdate,
        artwork: ArtworkStore,
        artwork_listener: SocketAddr,
    ) -> Self {
        let store = ConfigStore::new(settings.config_home.clone());
        let (artwork_address, artwork_ipv6) = artwork_host(artwork_listener.ip());
        let device_ctx = Arc::new(DeviceContext {
            client_name: settings.client_name,
            artwork_address,
            artwork_ipv6,
            artwork_port: artwork_listener.port(),
            store: store.clone(),
            artwork,
            siri_mode: AtomicU8::new(driver_settings.siri_mode as u8),
        });
        let (device_events, device_events_rx) = mpsc::unbounded_channel();
        Self {
            sessions: HashMap::default(),
            device_state: DeviceState::Connected,
            drv_metadata,
            machine: operation_mode::StateMachine::new(),
            setup_timeout: None,
            setup: None,
            setup_owner: None,
            setup_flow: 0,
            pairing: None,
            setup_replace: false,
            store,
            driver_settings,
            device_ctx,
            devices: HashMap::default(),
            device_events,
            device_events_rx: Some(device_events_rx),
            entities: HashMap::default(),
            voice_sessions: HashMap::default(),
            voice_ids: HashMap::default(),
            held_states: Vec::new(),
            last_held: 0,
        }
    }

    /// Send a WebSocket message to a Remote. Messages are dropped while the Remote is in standby.
    fn send_r2_msg(&self, ws_id: &str, message: impl Into<SendWsMessage>) {
        if let Some(session) = self.sessions.get(ws_id) {
            Self::send_to_session(ws_id, session, message.into());
        } else {
            warn!("Attempting to send message but couldn't find session: {ws_id}");
        }
    }

    /// [`Self::send_r2_msg`] for a session that the caller found already.
    fn send_to_session(ws_id: &str, session: &R2Session, message: SendWsMessage) {
        if session.standby {
            if let SendWsMessage::Msg(m) = &message {
                debug!(
                    "[{ws_id}] Remote is in standby, not sending message: {:?}",
                    m.msg
                );
            }
            return;
        }
        match session.recipient.try_send(message) {
            Ok(()) => {}
            // The sender actor of the Remote stopped, for example at shutdown.
            Err(SendError::Closed(_)) => {
                debug!("[{ws_id}] Remote sender stopped, message dropped");
            }
            Err(SendError::Full(_)) => {
                error!("[{ws_id}] Remote mailbox full, message dropped");
            }
        }
    }

    /// Send the answer to a request. It uses the same queue as the events, so a later event cannot
    /// be sent first. It is never dropped: not in standby and not with a full mailbox.
    fn send_r2_response(&self, ws_id: &str, message: impl Into<SendWsMessage>) {
        if let Some(session) = self.sessions.get(ws_id) {
            session.recipient.do_send(message.into());
        } else {
            warn!("Attempting to send response but couldn't find session: {ws_id}");
        }
    }

    /// Mark the Remote awake: not in standby and not after `disconnect`.
    /// Returns `None` if there is no session, else whether it was not awake before.
    fn wake(&mut self, ws_id: &str) -> Option<bool> {
        let session = self.sessions.get_mut(ws_id)?;
        let woke = !session.awake();
        session.standby = false;
        session.devices_off = false;
        Some(woke)
    }

    /// Send a `device_state` event to a Remote.
    fn send_device_state(&self, ws_id: &str) {
        debug!("[{ws_id}] sending device_state: {}", self.device_state);
        self.send_r2_msg(ws_id, device_state_event(self.device_state));
    }

    /// Perform a state machine transition for the given input.
    ///
    /// Returns an error if the transition is not allowed in the current state.
    fn sm_consume(
        &mut self,
        ws_id: &str,
        input: &operation_mode::Input,
        ctx: &mut Context<Self>,
    ) -> Result<(), ServiceError> {
        let old_state = self.machine.state().clone();
        match self.machine.consume(input) {
            Ok(output) => {
                let state = self.machine.state();
                if *state != old_state {
                    info!("State machine transition: {old_state:?} -> {state:?}");
                }
                match output {
                    Some(operation_mode::Output::SetupFlowTimer) => {
                        if let Some(handle) = self.setup_timeout.take() {
                            ctx.cancel_future(handle);
                        }
                        if let Some(timeout) = setup_timeout() {
                            debug!("Starting SetupFlowTimer: {} sec", timeout.as_secs());
                            self.setup_timeout = Some(ctx.notify_later(
                                AbortDriverSetup {
                                    ws_id: ws_id.to_string(),
                                    timeout: true,
                                },
                                timeout,
                            ));
                        }
                    }
                    Some(operation_mode::Output::CancelSetupFlowTimer) => {
                        if let Some(handle) = self.setup_timeout.take() {
                            ctx.cancel_future(handle);
                        }
                    }
                    None => {}
                }
                Ok(())
            }
            Err(_) => Err(ServiceError::BadRequest(format!(
                "Transition {input:?} not allowed in state {old_state:?}"
            ))),
        }
    }
}

/// Mailbox size of the controller. The actix default is 16.
const CONTROLLER_MAILBOX_CAPACITY: usize = 1024;

/// Successful response, the same as [`WsMessage::response`] gives. Borrows the data, so that it
/// is not copied to serialize it.
#[derive(Serialize)]
struct ResponseRef<'a, T> {
    kind: &'static str,
    req_id: u32,
    msg: &'a str,
    code: u16,
    msg_data: T,
}

/// Serialize a successful response.
fn response_text<T: Serialize>(
    req_id: u32,
    msg: &str,
    msg_data: T,
) -> Result<ByteString, ServiceError> {
    let response = ResponseRef {
        kind: "resp",
        req_id,
        msg,
        code: 200,
        msg_data,
    };
    serde_json::to_string(&response)
        .map(ByteString::from)
        .map_err(|e| ServiceError::InternalServerError(format!("Error serializing {msg}: {e}")))
}

fn device_state_event(state: DeviceState) -> WsMessage {
    WsMessage::event(
        "device_state",
        EventCategory::Device,
        json!({ "state": state }),
    )
}

/// Get the setup flow timeout. `None` if disabled with `UC_SETUP_TIMEOUT=0`.
fn setup_timeout() -> Option<Duration> {
    let timeout = env::var(ENV_SETUP_TIMEOUT).map_or(DEF_SETUP_TIMEOUT_SEC, |value| {
        value.trim().parse().unwrap_or_else(|_| {
            warn!("Invalid {ENV_SETUP_TIMEOUT} value '{value}', using default: {DEF_SETUP_TIMEOUT_SEC}");
            DEF_SETUP_TIMEOUT_SEC
        })
    });
    (timeout > 0).then(|| Duration::from_secs(timeout))
}

impl Actor for Controller {
    type Context = Context<Self>;

    fn started(&mut self, ctx: &mut Self::Context) {
        // A request waits when the mailbox is full. Remote events, responses and audio are queued
        // with `do_send`, which has no limit. Device events come on their own channel, which has
        // no limit either.
        ctx.set_mailbox_capacity(CONTROLLER_MAILBOX_CAPACITY);
        if let Some(rx) = self.device_events_rx.take() {
            ctx.add_stream(UnboundedReceiverStream::new(rx));
        }
        let devices = self.store.load_devices();
        info!("{} configured Apple TV devices", devices.len());
        if !devices.is_empty() {
            let _ = self.sm_consume("", &operation_mode::Input::ConfigurationAvailable, ctx);
        }
        for cfg in devices {
            let cache = self.store.load_cache(&cfg.key).unwrap_or_default();
            self.add_device(cfg, cache);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{R2Session, SendWsMessage};
    use actix::{Actor, Context, Handler};

    struct Sink;

    impl Actor for Sink {
        type Context = Context<Self>;
    }

    impl Handler<SendWsMessage> for Sink {
        type Result = ();
        fn handle(&mut self, _: SendWsMessage, _: &mut Context<Self>) {}
    }

    #[actix::test]
    async fn session_awake_and_uses() {
        let mut s = R2Session::new(Sink.start().recipient());
        assert!(s.awake());
        assert!(!s.uses("abc"), "no subscription connects nothing");

        s.subscribed_entities.insert("media_player.abc".into());
        assert!(s.uses("abc"));
        assert!(!s.uses("ab"), "key must match the whole key part");

        s.subscribed_entities.clear();
        s.subscribed_entities
            .insert("select.abc.playback_speed".into());
        assert!(s.uses("abc"));

        s.subscribed_entities.clear();
        s.subscribe_all = true;
        assert!(s.uses("xyz"));

        s.standby = true;
        assert!(!s.awake());
        s.standby = false;
        s.devices_off = true;
        assert!(!s.awake());
    }

    mod flow {
        use crate::config_store::DeviceConfig;
        use crate::config_store::tests::device;
        use crate::controller::devices::{
            Device, StartedVoiceSession, VoiceEvent, VoiceSession, VoiceStarted,
        };
        use crate::controller::test_util::{
            DeviceActor, TestRemote, connect, controller, device_event_sender, device_events,
            settle, test_dir, wait_stopped,
        };
        use crate::controller::{
            Controller, R2AudioChunkMsg, R2EventMsg, R2RequestMsg, R2SessionDisconnect,
            SendWsMessage,
        };
        use crate::device::{
            DeviceAddr, DeviceCache, DeviceEvent, DeviceStatus, VoiceToken, hold_connect,
            holds_siri,
        };
        use crate::entities::EntityKind;
        use crate::errors::ServiceError;
        use actix::{Addr, Context, Handler, Message};
        use bytes::Bytes;
        use serde_json::{Map, Value, json};
        use std::sync::{Arc, Mutex};
        use uc_api::intg::AssistantEvent;
        use uc_api::intg::ws::{R2Event, R2Request};

        /// Adds a device to the controller without a running device actor, so that nothing
        /// connects to the network.
        #[derive(Message)]
        #[rtype(result = "Option<Arc<str>>")]
        struct AddDevice;

        impl Handler<AddDevice> for Controller {
            type Result = Option<Arc<str>>;
            fn handle(&mut self, _: AddDevice, _: &mut Context<Self>) -> Option<Arc<str>> {
                let cfg = device();
                let key: Arc<str> = cfg.key.as_str().into();
                let addr = DeviceAddr::closed();
                self.devices.insert(key.clone(), Device::new(cfg, addr));
                Some(key)
            }
        }

        /// Send a request and return the response that the controller returns. The Remote does
        /// not get it. For a request that the controller answers itself, it returns `None` and
        /// the Remote gets the answer.
        async fn request(
            controller: &Addr<Controller>,
            ws_id: &str,
            request: R2Request,
        ) -> Option<Value> {
            request_data(controller, ws_id, request, None).await
        }

        /// [`request`] with `msg_data`.
        async fn request_data(
            controller: &Addr<Controller>,
            ws_id: &str,
            request: R2Request,
            msg_data: Option<Value>,
        ) -> Option<Value> {
            controller
                .send(R2RequestMsg {
                    ws_id: ws_id.into(),
                    req_id: 1,
                    request,
                    msg_data,
                })
                .await
                .expect("send")
                .expect("ok")
                .map(|m| match m {
                    SendWsMessage::Msg(m) => serde_json::to_value(m).expect("json"),
                    SendWsMessage::Text(t) => serde_json::from_str(&t).expect("json"),
                })
        }

        async fn event(controller: &Addr<Controller>, ws_id: &str, event: R2Event) {
            controller
                .send(R2EventMsg {
                    ws_id: ws_id.into(),
                    event,
                })
                .await
                .expect("send");
        }

        fn change(key: &Arc<str>, state: &str) -> DeviceEvent {
            change_of(key, EntityKind::MediaPlayer, state)
        }

        fn change_of(key: &Arc<str>, kind: EntityKind, state: &str) -> DeviceEvent {
            let mut attrs = Map::new();
            attrs.insert("state".into(), state.into());
            DeviceEvent::Changes {
                key: key.clone(),
                changes: vec![(kind, attrs)],
            }
        }

        /// Subscribe one entity.
        async fn subscribe(controller: &Addr<Controller>, ws_id: &str, entity_id: &str) {
            request_data(
                controller,
                ws_id,
                R2Request::SubscribeEvents,
                Some(json!({ "entity_ids": [entity_id] })),
            )
            .await;
        }

        /// The device ends its connect, as the actor reports it. No state changes. After it, a
        /// `get_entity_states` request does not wait for the device.
        async fn end_connect(controller: &Addr<Controller>, key: &Arc<str>) {
            let connected = DeviceEvent::Status {
                key: key.clone(),
                status: DeviceStatus::Connected,
                wanted: true,
            };
            let settled = DeviceEvent::Settled { key: key.clone() };
            device_events(controller, [connected, settled], &[]).await;
        }

        /// One Remote with a device.
        async fn single(name: &str) -> (Addr<Controller>, Arc<str>, TestRemote) {
            let controller = controller(name);
            let a = connect(&controller, "a").await;
            let key = controller
                .send(AddDevice)
                .await
                .expect("send")
                .expect("key");
            (controller, key, a)
        }

        /// The `entity_change` events of `entity_id`.
        fn changes(messages: &Mutex<Vec<Value>>, entity_id: &str) -> Vec<Value> {
            messages
                .lock()
                .expect("lock")
                .iter()
                .filter(|m| m["msg"] == "entity_change" && m["msg_data"]["entity_id"] == entity_id)
                .cloned()
                .collect()
        }

        fn position(messages: &Mutex<Vec<Value>>, f: impl Fn(&Value) -> bool) -> Option<usize> {
            messages.lock().expect("lock").iter().position(f)
        }

        /// Name of a device in the controller.
        #[derive(Message)]
        #[rtype(result = "Option<String>")]
        struct DeviceName(Arc<str>);

        impl Handler<DeviceName> for Controller {
            type Result = Option<String>;
            fn handle(&mut self, msg: DeviceName, _: &mut Context<Self>) -> Option<String> {
                self.devices.get(&msg.0).map(|d| d.cfg.name.clone())
            }
        }

        #[actix::test]
        async fn config_of_an_old_version_is_dropped() {
            let (controller, key, _a) = single("config-version").await;
            let config = |name: &str, version| {
                let mut cfg = device();
                cfg.name = name.into();
                DeviceEvent::Config {
                    key: key.clone(),
                    cfg,
                    version,
                }
            };
            let name = || controller.send(DeviceName(key.clone()));
            let before = name().await.expect("send");
            device_events(&controller, [config("Old", 1)], &[]).await;
            assert_eq!(before, name().await.expect("send"));
            device_events(&controller, [config("New", 0)], &[]).await;
            assert_eq!(Some("New".into()), name().await.expect("send"));
        }

        #[actix::test]
        async fn available_entities_filter() {
            let (controller, _, _a) = single("filter").await;
            let entities = |v: Option<Value>| {
                v.expect("response")["msg_data"]["available_entities"]
                    .as_array()
                    .expect("list")
                    .iter()
                    .map(|e| e["entity_type"].as_str().expect("type").to_owned())
                    .collect::<Vec<_>>()
            };
            let all = entities(request(&controller, "a", R2Request::GetAvailableEntities).await);
            assert!(all.len() > 1);
            let data = Some(json!({ "filter": { "entity_type": "select" } }));
            let response =
                request_data(&controller, "a", R2Request::GetAvailableEntities, data).await;
            assert_eq!(
                Some(&json!({ "entity_type": "select" })),
                response.as_ref().map(|r| &r["msg_data"]["filter"])
            );
            let selects = entities(response);
            assert!(!selects.is_empty() && selects.iter().all(|t| t == "select"));
            assert_eq!(selects.len(), all.iter().filter(|t| *t == "select").count());
        }

        /// Start a voice session with id `.0` of Remote `.1` for the device with key `.2`,
        /// without the device. It replaces the session of that Remote with that id, as a
        /// started `voice_start` does. Returns its token.
        #[derive(Message)]
        #[rtype(result = "Option<VoiceToken>")]
        struct AddVoiceSession(u32, &'static str, Arc<str>);

        impl Handler<AddVoiceSession> for Controller {
            type Result = Option<VoiceToken>;
            fn handle(&mut self, msg: AddVoiceSession, _: &mut Context<Self>) -> Self::Result {
                let token = VoiceToken::next();
                let session = VoiceSession {
                    ws_id: msg.1.into(),
                    session_id: msg.0,
                    key: msg.2,
                };
                self.voice_sessions.insert(token, session);
                if let Some(before) = self.voice_ids.insert((msg.1.into(), msg.0), token) {
                    self.voice_sessions.remove(&before);
                }
                Some(token)
            }
        }

        /// [`AddVoiceSession`], and return the token.
        async fn add_voice_session(
            controller: &Addr<Controller>,
            session_id: u32,
            ws_id: &'static str,
            key: &str,
        ) -> VoiceToken {
            controller
                .send(AddVoiceSession(session_id, ws_id, key.into()))
                .await
                .expect("send")
                .expect("token")
        }

        /// Send an assistant event of the voice session with `token`, as the device does.
        async fn voice_event(
            controller: &Addr<Controller>,
            token: VoiceToken,
            event: AssistantEvent,
        ) {
            let event = Some(event);
            controller
                .send(VoiceEvent { token, event })
                .await
                .expect("send");
        }

        fn finished(entity_id: &str, session_id: u32) -> AssistantEvent {
            AssistantEvent::Finished {
                entity_id: entity_id.into(),
                session_id,
            }
        }

        /// Remove a device like the setup does.
        #[derive(Message)]
        #[rtype(result = "()")]
        struct RemoveDevice(Arc<str>);

        impl Handler<RemoveDevice> for Controller {
            type Result = ();
            fn handle(&mut self, msg: RemoveDevice, _: &mut Context<Self>) {
                self.remove_device(&msg.0);
            }
        }

        #[actix::test]
        async fn voice_session_of_a_removed_device_gets_one_end_event() {
            let (controller, key, a) = single("voice-removed").await;
            let token = add_voice_session(&controller, 6, "a", &key).await;
            controller.do_send(RemoveDevice(key.clone()));
            // A late event of the stopping actor is not sent.
            let entity_id = EntityKind::VoiceAssistant.entity_id(&key);
            voice_event(&controller, token, finished(&entity_id, 6)).await;
            controller
                .send(VoiceEvent { token, event: None })
                .await
                .expect("send");
            settle(&controller, &[&a]).await;
            assert_eq!(vec![(6, "error".to_owned())], assistant_event_types(&a));
            assert!(!has_voice_session(&controller, "a", 6).await);
        }

        /// Start an actor for a device, like the setup does. An actor with the same key is
        /// replaced. The actor does not connect until it gets a command.
        #[derive(Message)]
        #[rtype(result = "()")]
        struct StartDevice(DeviceConfig);

        impl Handler<StartDevice> for Controller {
            type Result = ();
            fn handle(&mut self, msg: StartDevice, _: &mut Context<Self>) {
                self.add_device(msg.0, DeviceCache::default());
            }
        }

        /// A controller with Remote "a" and a running actor for [`device`].
        async fn with_actor(name: &str) -> (Addr<Controller>, String, DeviceAddr, TestRemote) {
            let _ = std::fs::remove_dir_all(test_dir(name));
            let controller = controller(name);
            let a = connect(&controller, "a").await;
            let cfg = device();
            let key = cfg.key.clone();
            let actor = start_device(&controller, cfg).await;
            (controller, key, actor, a)
        }

        /// Run [`StartDevice`] and return the new actor.
        async fn start_device(controller: &Addr<Controller>, cfg: DeviceConfig) -> DeviceAddr {
            let key = cfg.key.clone();
            controller.send(StartDevice(cfg)).await.expect("send");
            let actor = controller.send(DeviceActor(key)).await.expect("send");
            actor.expect("actor")
        }

        /// A `voice_start` of Remote "a" for the device, through the controller. The actor
        /// starts a connect and the session waits for it. The connect does not end in the test.
        async fn voice_start(
            controller: &Addr<Controller>,
            key: &str,
            actor: &DeviceAddr,
            session_id: u32,
        ) {
            let result = controller
                .send(R2RequestMsg {
                    ws_id: "a".into(),
                    req_id: 3,
                    request: R2Request::EntityCommand,
                    msg_data: Some(json!({
                        "entity_type": "voice_assistant",
                        "entity_id": EntityKind::VoiceAssistant.entity_id(key),
                        "cmd_id": "voice_start",
                        "params": { "session_id": session_id },
                    })),
                })
                .await
                .expect("send");
            assert!(result.expect("accepted").is_none(), "the device answers");
            assert!(hold_connect(actor).await, "connecting");
            assert!(holds_siri(actor).await);
            assert!(has_voice_session(controller, "a", session_id).await);
        }

        /// Audio of Remote "a" for the session, through the controller. Empty data ends it.
        async fn audio(controller: &Addr<Controller>, session_id: u32, data: &'static [u8]) {
            controller
                .send(R2AudioChunkMsg {
                    ws_id: "a".into(),
                    session_id,
                    data: Bytes::from_static(data),
                })
                .await
                .expect("send");
        }

        /// Remove the device, then wait until its actor has stopped and the Remote has all
        /// messages.
        async fn remove_and_settle(
            controller: &Addr<Controller>,
            key: &str,
            actor: &DeviceAddr,
            a: &TestRemote,
        ) {
            controller
                .send(RemoveDevice(key.into()))
                .await
                .expect("send");
            wait_stopped(controller, actor).await;
            settle(controller, &[a]).await;
        }

        /// Session id and type of each assistant event that the Remote got.
        fn assistant_event_types(remote: &TestRemote) -> Vec<(u64, String)> {
            assistant_events(remote)
                .iter()
                .map(|e| {
                    let id = e["session_id"].as_u64().expect("session_id");
                    (id, e["type"].as_str().expect("type").to_owned())
                })
                .collect()
        }

        /// The session got all its audio, so the actor has let go of it and its future still
        /// waits. The device is removed: the Remote gets one end event.
        #[actix::test]
        async fn removed_device_ends_a_voice_session_that_got_all_audio() {
            let name = "voice-remove-done";
            let (controller, key, actor, a) = with_actor(name).await;
            voice_start(&controller, &key, &actor, 5).await;
            audio(&controller, 5, b"pcm!").await;
            audio(&controller, 5, b"").await;
            assert!(!holds_siri(&actor).await, "all audio came");
            assert!(has_voice_session(&controller, "a", 5).await, "not ended");
            assert_eq!(Vec::<(u64, String)>::new(), assistant_event_types(&a));

            remove_and_settle(&controller, &key, &actor, &a).await;
            let events = assistant_events(&a);
            assert_eq!(1, events.len(), "{events:?}");
            assert_eq!("error", events[0]["type"]);
            assert_eq!(5, events[0]["session_id"]);
            assert_eq!(
                EntityKind::VoiceAssistant.entity_id(&key),
                events[0]["entity_id"]
            );
            assert_eq!(
                "The Apple TV was removed or changed.",
                events[0]["data"]["message"]
            );
            assert!(!has_voice_session(&controller, "a", 5).await);
            let _ = std::fs::remove_dir_all(test_dir(name));
        }

        /// A second session replaced the first one, and the future of the first one still
        /// waits. The device is removed: each session gets one end event.
        #[actix::test]
        async fn removed_device_ends_a_replaced_voice_session_and_the_new_one() {
            let name = "voice-remove-replaced";
            let (controller, key, actor, a) = with_actor(name).await;
            voice_start(&controller, &key, &actor, 5).await;
            voice_start(&controller, &key, &actor, 6).await;
            assert!(has_voice_session(&controller, "a", 5).await, "not ended");
            assert_eq!(Vec::<(u64, String)>::new(), assistant_event_types(&a));

            remove_and_settle(&controller, &key, &actor, &a).await;
            let mut ends = assistant_event_types(&a);
            ends.sort_unstable();
            assert_eq!(vec![(5, "error".to_owned()), (6, "error".to_owned())], ends);
            assert!(!has_voice_session(&controller, "a", 5).await);
            assert!(!has_voice_session(&controller, "a", 6).await);
            let _ = std::fs::remove_dir_all(test_dir(name));
        }

        /// The actor still holds the session when it stops: the Remote gets one end event.
        #[actix::test]
        async fn removed_device_ends_its_running_voice_session_once() {
            let name = "voice-remove-running";
            let (controller, key, actor, a) = with_actor(name).await;
            voice_start(&controller, &key, &actor, 5).await;
            audio(&controller, 5, b"pcm!").await;
            assert!(holds_siri(&actor).await);

            remove_and_settle(&controller, &key, &actor, &a).await;
            assert_eq!(vec![(5, "error".to_owned())], assistant_event_types(&a));
            assert!(!has_voice_session(&controller, "a", 5).await);
            // Audio that comes after the end has no session.
            audio(&controller, 5, b"").await;
            settle(&controller, &[&a]).await;
            assert_eq!(1, assistant_event_types(&a).len());
            assert!(!has_voice_session(&controller, "a", 5).await);
            let _ = std::fs::remove_dir_all(test_dir(name));
        }

        #[actix::test]
        async fn removed_device_keeps_the_voice_session_of_another_device() {
            let name = "voice-remove-other";
            let (controller, key, actor, a) = with_actor(name).await;
            let other = DeviceConfig {
                name: "Kitchen".into(),
                key: "B".into(),
                ..device()
            };
            let other_actor = start_device(&controller, other).await;
            voice_start(&controller, &key, &actor, 5).await;
            voice_start(&controller, "B", &other_actor, 6).await;

            remove_and_settle(&controller, &key, &actor, &a).await;
            assert_eq!(vec![(5, "error".to_owned())], assistant_event_types(&a));
            assert!(has_voice_session(&controller, "a", 6).await, "other device");
            assert!(holds_siri(&other_actor).await);

            remove_and_settle(&controller, "B", &other_actor, &a).await;
            assert_eq!(
                vec![(5, "error".to_owned()), (6, "error".to_owned())],
                assistant_event_types(&a)
            );
            assert!(!has_voice_session(&controller, "a", 6).await);
            let _ = std::fs::remove_dir_all(test_dir(name));
        }

        /// A started `voice_start` with the session id of a running session on another device
        /// aborts that session on its device.
        #[actix::test]
        async fn reused_voice_session_id_aborts_the_session_on_another_device() {
            let name = "voice-reuse-other";
            let (controller, key, actor, a) = with_actor(name).await;
            let other = DeviceConfig {
                name: "Kitchen".into(),
                key: "B".into(),
                ..device()
            };
            let other_actor = start_device(&controller, other).await;
            voice_start(&controller, &key, &actor, 5).await;
            voice_start(&controller, "B", &other_actor, 5).await;
            assert!(!holds_siri(&actor).await, "aborted");
            assert!(holds_siri(&other_actor).await);
            settle(&controller, &[&a]).await;
            assert_eq!(Vec::<(u64, String)>::new(), assistant_event_types(&a));
            let _ = std::fs::remove_dir_all(test_dir(name));
        }

        /// The Remote is in standby when the device is removed: no event is sent, and the
        /// session is gone.
        #[actix::test]
        async fn removed_device_ends_the_voice_session_of_a_remote_in_standby() {
            let name = "voice-remove-standby";
            let (controller, key, actor, a) = with_actor(name).await;
            voice_start(&controller, &key, &actor, 5).await;
            // Queued right before the remove: the controller handles both before an event of
            // the device, which gets a `Disconnect` at standby.
            controller.do_send(R2EventMsg {
                ws_id: "a".into(),
                event: R2Event::EnterStandby,
            });
            remove_and_settle(&controller, &key, &actor, &a).await;
            assert_eq!(Vec::<(u64, String)>::new(), assistant_event_types(&a));
            assert!(!has_voice_session(&controller, "a", 5).await);
            let _ = std::fs::remove_dir_all(test_dir(name));
        }

        /// A new actor takes the place of the actor of a device: the session of the old actor
        /// ends once. A later session with the same id on the new actor stays, and ends once
        /// when the device is removed.
        #[actix::test]
        async fn replaced_actor_ends_only_its_own_voice_sessions() {
            let name = "voice-replace-actor";
            let (controller, key, old, a) = with_actor(name).await;
            voice_start(&controller, &key, &old, 5).await;

            let new = start_device(&controller, device()).await;
            settle(&controller, &[&a]).await;
            assert_eq!(vec![(5, "error".to_owned())], assistant_event_types(&a));
            assert!(!has_voice_session(&controller, "a", 5).await);

            voice_start(&controller, &key, &new, 5).await;
            wait_stopped(&controller, &old).await;
            settle(&controller, &[&a]).await;
            assert_eq!(
                1,
                assistant_event_types(&a).len(),
                "no event for the new session"
            );
            assert!(has_voice_session(&controller, "a", 5).await);
            assert!(holds_siri(&new).await);

            remove_and_settle(&controller, &key, &new, &a).await;
            assert_eq!(
                vec![(5, "error".to_owned()), (5, "error".to_owned())],
                assistant_event_types(&a)
            );
            assert!(!has_voice_session(&controller, "a", 5).await);
            let _ = std::fs::remove_dir_all(test_dir(name));
        }

        /// Returns `true` if the controller knows the voice session of Remote `.0` with id `.1`.
        /// Checks that both lists of voice sessions agree. Use it only when no `voice_start`
        /// waits for its answer: until then the session before has an entry too.
        #[derive(Message)]
        #[rtype(result = "bool")]
        struct HasVoiceSession(&'static str, u32);

        impl Handler<HasVoiceSession> for Controller {
            type Result = bool;
            fn handle(&mut self, msg: HasVoiceSession, _: &mut Context<Self>) -> bool {
                let id = (Arc::from(msg.0), msg.1);
                let token = self.voice_ids.get(&id);
                let tokens: Vec<_> = self
                    .voice_sessions
                    .iter()
                    .filter(|(_, s)| s.ws_id == id.0 && s.session_id == id.1)
                    .map(|(t, _)| t)
                    .collect();
                assert_eq!(token.into_iter().collect::<Vec<_>>(), tokens, "{id:?}");
                token.is_some()
            }
        }

        /// Device key of the voice session of Remote `.0` with id `.1`. The audio of the session
        /// goes to this device.
        #[derive(Message)]
        #[rtype(result = "Option<Arc<str>>")]
        struct VoiceSessionDevice(&'static str, u32);

        impl Handler<VoiceSessionDevice> for Controller {
            type Result = Option<Arc<str>>;
            fn handle(&mut self, msg: VoiceSessionDevice, _: &mut Context<Self>) -> Self::Result {
                let token = self.voice_ids.get(&(msg.0.into(), msg.1))?;
                self.voice_sessions.get(token).map(|v| v.key.clone())
            }
        }

        /// A voice command of Remote "a" with session id 9, for a device that does not answer.
        async fn failing_voice_command(controller: &Addr<Controller>, key: &str, cmd_id: &str) {
            let result = controller
                .send(R2RequestMsg {
                    ws_id: "a".into(),
                    req_id: 3,
                    request: R2Request::EntityCommand,
                    msg_data: Some(json!({
                        "entity_type": "voice_assistant",
                        "entity_id": EntityKind::VoiceAssistant.entity_id(key),
                        "cmd_id": cmd_id,
                        "params": { "session_id": 9 },
                    })),
                })
                .await
                .expect("send");
            assert!(result.is_err(), "{cmd_id}");
        }

        /// A failed voice command with the id of an active session leaves that session as it
        /// is: its audio still goes to its device and its events to its Remote.
        #[actix::test]
        async fn failed_voice_command_keeps_the_active_session() {
            let (controller, key, a) = single("voice-keep").await;
            let device = || controller.send(VoiceSessionDevice("a", 9));
            // A session on this device, then one on another device.
            let mut token = None;
            for active in [key.clone(), Arc::from("other")] {
                token = Some(add_voice_session(&controller, 9, "a", &active).await);
                for cmd_id in ["voice_end", "voice_start"] {
                    failing_voice_command(&controller, &key, cmd_id).await;
                    settle(&controller, &[&a]).await;
                    assert_eq!(
                        Some(active.clone()),
                        device().await.expect("send"),
                        "{cmd_id}"
                    );
                }
            }
            let token = token.expect("token");
            voice_event(&controller, token, finished("voice_assistant.other", 9)).await;
            settle(&controller, &[&a]).await;
            assert_eq!(1, assistant_events(&a).len());
            assert_eq!(None, device().await.expect("send"));

            // Without an active session, a failed command leaves no session.
            for cmd_id in ["voice_end", "voice_start"] {
                failing_voice_command(&controller, &key, cmd_id).await;
                settle(&controller, &[&a]).await;
                assert_eq!(None, device().await.expect("send"), "{cmd_id}");
            }
        }

        /// The controller checks a command before it goes to the device: `stop_send`, an unknown
        /// command and an invalid parameter get their own error, not the error of the stopped
        /// device.
        #[actix::test]
        async fn commands_are_checked_before_the_device() {
            let (controller, key, _a) = single("command-check").await;
            let send = |kind: EntityKind, cmd_id: &str, params: Value| {
                controller.send(R2RequestMsg {
                    ws_id: "a".into(),
                    req_id: 3,
                    request: R2Request::EntityCommand,
                    msg_data: Some(json!({
                        "entity_type": kind.entity_type(),
                        "entity_id": kind.entity_id(&key),
                        "cmd_id": cmd_id,
                        "params": params,
                    })),
                })
            };
            let remote = EntityKind::Remote;
            let result = send(remote, "stop_send", json!({})).await.expect("send");
            assert_eq!(
                Some(ServiceError::NotSupported("stop_send".into())),
                result.err()
            );
            let unknown = json!({ "command": "NOT_A_COMMAND" });
            let e = send(remote, "send_cmd", unknown).await.expect("send").err();
            assert!(matches!(e, Some(ServiceError::BadRequest(_))), "{e:?}");
            let voice = EntityKind::VoiceAssistant;
            let e = send(voice, "voice_start", json!({}))
                .await
                .expect("send")
                .err();
            assert!(matches!(e, Some(ServiceError::BadRequest(_))), "{e:?}");
            let key_press = json!({ "command": "CURSOR_UP" });
            let e = send(remote, "send_cmd", key_press)
                .await
                .expect("send")
                .err();
            assert!(
                matches!(e, Some(ServiceError::NotFound(_))),
                "a valid command goes to the stopped device: {e:?}"
            );
        }

        async fn has_voice_session(
            controller: &Addr<Controller>,
            ws_id: &'static str,
            session_id: u32,
        ) -> bool {
            controller
                .send(HasVoiceSession(ws_id, session_id))
                .await
                .expect("send")
        }

        fn assistant_events(remote: &TestRemote) -> Vec<Value> {
            remote
                .lock()
                .expect("lock")
                .iter()
                .filter(|m| m["msg"] == "assistant_event")
                .map(|m| m["msg_data"].clone())
                .collect()
        }

        /// Two Remotes use the same voice session id for two devices: each session has its own
        /// events, end and cleanup.
        #[actix::test]
        async fn equal_voice_session_ids_of_two_remotes_stay_apart() {
            let (controller, key, a) = single("voice-two-remotes").await;
            let b = connect(&controller, "b").await;
            let token_a = add_voice_session(&controller, 9, "a", "x").await;
            let token_b = add_voice_session(&controller, 9, "b", "y").await;
            assert_ne!(token_a, token_b);
            let ready = |entity_id: &str| AssistantEvent::Ready {
                entity_id: entity_id.into(),
                session_id: 9,
            };
            voice_event(&controller, token_b, ready("voice_assistant.y")).await;
            voice_event(&controller, token_a, ready("voice_assistant.x")).await;
            voice_event(&controller, token_b, finished("voice_assistant.y", 9)).await;
            settle(&controller, &[&a, &b]).await;
            assert_eq!(
                vec![json!({ "type": "ready", "entity_id": "voice_assistant.x", "session_id": 9 })],
                assistant_events(&a)
            );
            assert_eq!(
                vec![
                    json!({ "type": "ready", "entity_id": "voice_assistant.y", "session_id": 9 }),
                    json!({ "type": "finished", "entity_id": "voice_assistant.y", "session_id": 9 }),
                ],
                assistant_events(&b)
            );
            assert!(has_voice_session(&controller, "a", 9).await, "not ended");
            assert!(!has_voice_session(&controller, "b", 9).await);

            // A failed `voice_start` of one Remote ends only its own session.
            let start = controller.send(R2RequestMsg {
                ws_id: "b".into(),
                req_id: 3,
                request: R2Request::EntityCommand,
                msg_data: Some(json!({
                    "entity_type": "voice_assistant",
                    "entity_id": EntityKind::VoiceAssistant.entity_id(&key),
                    "cmd_id": "voice_start",
                    "params": { "session_id": 9 },
                })),
            });
            assert!(start.await.expect("send").is_err(), "stopped device");
            settle(&controller, &[&a, &b]).await;
            assert!(has_voice_session(&controller, "a", 9).await);
            assert!(!has_voice_session(&controller, "b", 9).await);

            // A Remote that disconnects takes only its own sessions with it.
            add_voice_session(&controller, 9, "b", "y").await;
            controller
                .send(R2SessionDisconnect { id: "a".into() })
                .await
                .expect("send");
            assert!(!has_voice_session(&controller, "a", 9).await);
            assert!(has_voice_session(&controller, "b", 9).await);
        }

        #[actix::test]
        async fn voice_start_for_a_stopped_device_ends_the_session() {
            let (controller, key, a) = single("voice-stopped").await;
            settle(&controller, &[&a]).await;
            let before = a.lock().expect("lock").len();
            let result = controller
                .send(R2RequestMsg {
                    ws_id: "a".into(),
                    req_id: 3,
                    request: R2Request::EntityCommand,
                    msg_data: Some(json!({
                        "entity_type": "voice_assistant",
                        "entity_id": EntityKind::VoiceAssistant.entity_id(&key),
                        "cmd_id": "voice_start",
                        "params": { "session_id": 9 },
                    })),
                })
                .await
                .expect("send");
            assert_eq!(
                Err(ServiceError::NotFound(
                    "The Apple TV was removed or reconfigured".into()
                )),
                result.map(|_| ())
            );
            settle(&controller, &[&a]).await;
            assert_eq!(before, a.lock().expect("lock").len(), "no message");
            assert!(!has_voice_session(&controller, "a", 9).await);
        }

        /// The answer of a started `voice_start` for the session with `token` and its events.
        /// The device sent `events` before the controller got the answer, and then dropped the
        /// channel.
        async fn voice_started(
            controller: &Addr<Controller>,
            token: VoiceToken,
            before: Option<VoiceToken>,
            events: &[AssistantEvent],
        ) {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            for event in events {
                tx.send(event.clone()).expect("send");
            }
            drop(tx);
            let started = StartedVoiceSession {
                ws_id: "a".into(),
                session_id: 1,
                token,
                before,
            };
            let msg = VoiceStarted {
                started,
                req_id: 7,
                events: rx,
            };
            controller.send(msg).await.expect("send");
        }

        /// Wait until Remote `a` has `n` assistant events.
        async fn assistant_event_count(controller: &Addr<Controller>, a: &TestRemote, n: usize) {
            crate::test_support::until_async(
                "the assistant events",
                async || {
                    settle(controller, &[a]).await;
                    assistant_events(a).len()
                },
                |&count| count >= n,
            )
            .await;
        }

        #[actix::test]
        async fn voice_reply_comes_before_assistant_events() {
            let controller = controller("voice-reply");
            let a = connect(&controller, "a").await;
            let token = add_voice_session(&controller, 1, "a", "x").await;
            // The device sent the event before the controller got the answer.
            voice_started(
                &controller,
                token,
                None,
                &[finished("voice_assistant.x", 1)],
            )
            .await;
            assistant_event_count(&controller, &a, 1).await;
            let reply = position(&a, |m| m["req_id"] == 7 && m["code"] == 200);
            let event = position(&a, |m| m["msg"] == "assistant_event");
            assert!(reply.is_some());
            assert!(reply < event, "reply first");
            assert!(!has_voice_session(&controller, "a", 1).await);
        }

        /// The device drops the channel of a session without an end event: the Remote gets one
        /// error event.
        #[actix::test]
        async fn closed_voice_channel_ends_the_session_once() {
            let controller = controller("voice-closed");
            let a = connect(&controller, "a").await;
            let token = add_voice_session(&controller, 1, "a", "x").await;
            voice_started(&controller, token, None, &[]).await;
            assistant_event_count(&controller, &a, 1).await;
            assert_eq!(vec![(1, "error".to_owned())], assistant_event_types(&a));
            assert!(!has_voice_session(&controller, "a", 1).await);
        }

        /// The Remote starts a session with the id of its running session. The events of the
        /// old session reach the Remote until the new session started, then they are dropped.
        #[actix::test]
        async fn reused_voice_session_id_gets_only_the_events_of_the_new_session() {
            let (controller, key, a) = single("voice-reused-id").await;
            let entity_id = EntityKind::VoiceAssistant.entity_id(&key);
            let old = add_voice_session(&controller, 1, "a", &key).await;
            let new = controller
                .send(StartVoiceSession(entity_id.clone()))
                .await
                .expect("send")
                .expect("device");
            assert_eq!(Some(old), new.before);
            let ready = AssistantEvent::Ready {
                entity_id: entity_id.clone(),
                session_id: 1,
            };
            voice_event(&controller, old, ready).await;
            voice_started(&controller, new.token, new.before, &[]).await;
            voice_event(&controller, old, finished(&entity_id, 1)).await;
            assistant_event_count(&controller, &a, 2).await;
            settle(&controller, &[&a]).await;
            assert_eq!(
                vec![(1, "ready".to_owned()), (1, "error".to_owned())],
                assistant_event_types(&a),
                "the old ready, and the end of the new session at its closed channel"
            );
            assert!(!has_voice_session(&controller, "a", 1).await);
        }

        /// Run [`Controller::voice_session`] for Remote "a" with session id 1, as a
        /// `voice_start` does.
        #[derive(Message)]
        #[rtype(result = "Option<StartedVoiceSession>")]
        struct StartVoiceSession(String);

        impl Handler<StartVoiceSession> for Controller {
            type Result = Option<StartedVoiceSession>;
            fn handle(&mut self, msg: StartVoiceSession, _: &mut Context<Self>) -> Self::Result {
                self.voice_session(&msg.0, "a".into(), 1, VoiceToken::next())
            }
        }

        /// The session ended before the controller got the answer of its `voice_start`: the
        /// Remote that disconnected gets nothing, and the session of the removed device gets
        /// only its error event. The events of the device are not sent.
        #[actix::test]
        async fn voice_start_answer_after_the_end_sends_no_events() {
            let (controller, key, a) = single("voice-late-answer").await;
            let ready = AssistantEvent::Ready {
                entity_id: "voice_assistant.x".into(),
                session_id: 1,
            };
            let token = add_voice_session(&controller, 1, "a", &key).await;
            controller
                .send(RemoveDevice(key.clone()))
                .await
                .expect("send");
            voice_started(&controller, token, None, std::slice::from_ref(&ready)).await;
            settle(&controller, &[&a]).await;
            assert_eq!(vec![(1, "error".to_owned())], assistant_event_types(&a));
            assert!(!has_voice_session(&controller, "a", 1).await);

            let token = add_voice_session(&controller, 1, "a", "x").await;
            controller
                .send(R2SessionDisconnect { id: "a".into() })
                .await
                .expect("send");
            voice_started(&controller, token, None, &[ready]).await;
            settle(&controller, &[&a]).await;
            assert_eq!(1, assistant_events(&a).len(), "disconnected");
            assert!(!has_voice_session(&controller, "a", 1).await);
        }

        /// A Remote that disconnects aborts its voice sessions on their devices.
        #[actix::test]
        async fn disconnected_remote_aborts_its_voice_sessions() {
            let name = "voice-disconnect";
            let (controller, key, actor, _a) = with_actor(name).await;
            voice_start(&controller, &key, &actor, 5).await;
            controller
                .send(R2SessionDisconnect { id: "a".into() })
                .await
                .expect("send");
            assert!(!has_voice_session(&controller, "a", 5).await);
            assert!(!holds_siri(&actor).await, "aborted");
            let _ = std::fs::remove_dir_all(test_dir(name));
        }

        /// The Remote disconnects right after its `voice_start`, maybe before the controller got
        /// the answer: the session ends, and the device ends Siri.
        #[actix::test]
        async fn remote_that_disconnects_after_voice_start_aborts_the_session() {
            let name = "voice-disconnect-early";
            let (controller, key, actor, _a) = with_actor(name).await;
            controller.do_send(R2RequestMsg {
                ws_id: "a".into(),
                req_id: 3,
                request: R2Request::EntityCommand,
                msg_data: Some(json!({
                    "entity_type": "voice_assistant",
                    "entity_id": EntityKind::VoiceAssistant.entity_id(&key),
                    "cmd_id": "voice_start",
                    "params": { "session_id": 5 },
                })),
            });
            controller
                .send(R2SessionDisconnect { id: "a".into() })
                .await
                .expect("send");
            assert!(!has_voice_session(&controller, "a", 5).await);
            assert!(!holds_siri(&actor).await, "aborted");
            let _ = std::fs::remove_dir_all(test_dir(name));
        }

        #[actix::test]
        async fn assistant_event_goes_to_the_remote_of_the_session() {
            let controller = controller("assistant-session");
            let a = connect(&controller, "a").await;
            let b = connect(&controller, "b").await;
            let c = connect(&controller, "c").await;
            event(&controller, "c", R2Event::EnterStandby).await;
            let token_a = add_voice_session(&controller, 2, "a", "x").await;
            let token_c = add_voice_session(&controller, 3, "c", "x").await;
            let entity_id = "voice_assistant.x";
            voice_event(&controller, token_a, finished(entity_id, 2)).await;
            voice_event(&controller, token_c, finished(entity_id, 3)).await;
            // Unknown, or ended by the event before.
            voice_event(&controller, VoiceToken::next(), finished(entity_id, 4)).await;
            voice_event(&controller, token_a, finished(entity_id, 2)).await;
            settle(&controller, &[&a, &b, &c]).await;
            let events = |r: &TestRemote| -> Vec<Value> {
                r.lock()
                    .expect("lock")
                    .iter()
                    .filter(|m| m["msg"] == "assistant_event")
                    .cloned()
                    .collect()
            };
            assert!(events(&c).is_empty(), "in standby");
            assert!(events(&b).is_empty(), "not its session");
            assert!(!has_voice_session(&controller, "c", 3).await);
            let a = events(&a);
            assert_eq!(1, a.len());
            assert_eq!("event", a[0]["kind"]);
            assert_eq!("ENTITY", a[0]["cat"]);
            assert_eq!(
                json!({ "type": "finished", "entity_id": "voice_assistant.x", "session_id": 2 }),
                a[0]["msg_data"]
            );
        }

        #[actix::test]
        async fn entity_states_response_comes_before_a_later_change() {
            let controller = controller("states-order");
            let messages = connect(&controller, "a").await;
            let key = controller
                .send(AddDevice)
                .await
                .expect("send")
                .expect("key");
            assert!(
                request(&controller, "a", R2Request::SubscribeEvents)
                    .await
                    .is_none(),
                "the controller sends the response itself"
            );
            end_connect(&controller, &key).await;

            let events = device_event_sender(&controller).await;
            let response = controller.send(R2RequestMsg {
                ws_id: "a".into(),
                req_id: 7,
                request: R2Request::GetEntityStates,
                msg_data: None,
            });
            // Queued behind the request: actix handles stream items after the mailbox in the
            // same poll.
            events.send(change(&key, "ON")).expect("send");
            assert!(
                response.await.expect("send").expect("ok").is_none(),
                "the controller sends the response itself"
            );
            settle(&controller, &[&messages]).await;

            let resp =
                position(&messages, |m| m["kind"] == "resp" && m["req_id"] == 7).expect("response");
            let entity_id = EntityKind::MediaPlayer.entity_id(&key);
            let change = position(&messages, |m| {
                m["msg"] == "entity_change" && m["msg_data"]["entity_id"] == entity_id.as_str()
            })
            .expect("event");
            assert!(
                resp < change,
                "response {resp} must come before the event {change}"
            );
            let resp = messages.lock().expect("lock")[resp].clone();
            assert_eq!(
                json!({ "kind": "resp", "req_id": 7, "msg": "entity_states", "code": 200, "msg_data": [] }),
                resp
            );
        }

        /// The request comes while the device connects: the answer waits for the states of the
        /// connection, and no event is sent for them.
        #[actix::test]
        async fn entity_states_request_during_a_connect_gets_the_new_states() {
            let (controller, key, a) = single("states-hold").await;
            let player = EntityKind::MediaPlayer.entity_id(&key);
            device_events(&controller, [change(&key, "UNAVAILABLE")], &[]).await;
            subscribe(&controller, "a", &player).await;
            let response = controller.send(R2RequestMsg {
                ws_id: "a".into(),
                req_id: 7,
                request: R2Request::GetEntityStates,
                msg_data: None,
            });
            assert!(response.await.expect("send").expect("ok").is_none());
            settle(&controller, &[&a]).await;
            assert_eq!(None, position(&a, |m| m["req_id"] == 7), "held");

            let connected = DeviceEvent::Status {
                key: key.clone(),
                status: DeviceStatus::Connected,
                wanted: true,
            };
            device_events(&controller, [connected, change(&key, "ON")], &[&a]).await;
            assert_eq!(None, position(&a, |m| m["req_id"] == 7), "held");
            let settled = DeviceEvent::Settled { key: key.clone() };
            device_events(&controller, [settled], &[&a]).await;
            let response = a
                .lock()
                .expect("lock")
                .iter()
                .find(|m| m["kind"] == "resp" && m["req_id"] == 7)
                .cloned()
                .expect("response");
            assert_eq!("entity_states", response["msg"]);
            assert_eq!("ON", response["msg_data"][0]["attributes"]["state"]);
            assert_eq!(Vec::<Value>::new(), changes(&a, &player), "no event");
        }

        /// A request in standby wakes the Remote and is held while the device connects again.
        /// Its answer has the changes from the standby and from the hold, and clears them.
        #[actix::test]
        async fn entity_states_request_in_standby_waits_for_the_connect() {
            let (controller, key, a) = single("states-hold-standby").await;
            let player = EntityKind::MediaPlayer.entity_id(&key);
            subscribe(&controller, "a", &player).await;
            request(&controller, "a", R2Request::GetEntityStates).await;
            end_connect(&controller, &key).await;
            event(&controller, "a", R2Event::EnterStandby).await;
            let disconnected = DeviceEvent::Status {
                key: key.clone(),
                status: DeviceStatus::Disconnected,
                wanted: false,
            };
            device_events(&controller, [disconnected, change(&key, "PLAYING")], &[&a]).await;
            let before = a.lock().expect("lock").len();

            let response = controller.send(R2RequestMsg {
                ws_id: "a".into(),
                req_id: 9,
                request: R2Request::GetEntityStates,
                msg_data: None,
            });
            assert!(response.await.expect("send").expect("ok").is_none());
            device_events(&controller, [change(&key, "PAUSED")], &[&a]).await;
            assert_eq!(before, a.lock().expect("lock").len(), "held, no event");

            let settled = DeviceEvent::Settled { key: key.clone() };
            device_events(&controller, [settled], &[&a]).await;
            let sent = a.lock().expect("lock")[before..].to_vec();
            assert_eq!(1, sent.len(), "{sent:?}");
            assert_eq!(json!(9), sent[0]["req_id"]);
            assert_eq!("entity_states", sent[0]["msg"]);
            assert_eq!("PAUSED", sent[0]["msg_data"][0]["attributes"]["state"]);

            // The answer had the missed state.
            event(&controller, "a", R2Event::ExitStandby).await;
            settle(&controller, &[&a]).await;
            assert_eq!(Vec::<Value>::new(), changes(&a, &player));
        }

        #[actix::test]
        async fn device_state_response_is_sent_by_the_controller() {
            let controller = controller("device-state");
            let messages = connect(&controller, "a").await;
            settle(&controller, &[&messages]).await;
            let before = messages.lock().expect("lock").len();
            assert!(
                request(&controller, "a", R2Request::GetDeviceState)
                    .await
                    .is_none()
            );
            settle(&controller, &[&messages]).await;
            let messages = messages.lock().expect("lock");
            assert_eq!(before + 1, messages.len());
            assert_eq!("device_state", messages[before]["msg"]);
            assert_eq!("CONNECTED", messages[before]["msg_data"]["state"]);
        }

        async fn standby_setup(name: &str) -> (Addr<Controller>, Arc<str>, TestRemote, TestRemote) {
            let controller = controller(name);
            let a = connect(&controller, "a").await;
            let b = connect(&controller, "b").await;
            let key = controller
                .send(AddDevice)
                .await
                .expect("send")
                .expect("key");
            for ws_id in ["a", "b"] {
                request(&controller, ws_id, R2Request::GetEntityStates).await;
                request(&controller, ws_id, R2Request::SubscribeEvents).await;
            }
            end_connect(&controller, &key).await;
            event(&controller, "a", R2Event::EnterStandby).await;
            let events = [change(&key, "ON"), change(&key, "PLAYING")];
            device_events(&controller, events, &[&a, &b]).await;
            (controller, key, a, b)
        }

        #[actix::test]
        async fn changes_in_standby_are_sent_once_at_wake_up() {
            let (controller, key, a, b) = standby_setup("standby-wake").await;
            let entity_id = EntityKind::MediaPlayer.entity_id(&key);
            assert_eq!(
                Vec::<Value>::new(),
                changes(&a, &entity_id),
                "nothing in standby"
            );
            assert_eq!(2, changes(&b, &entity_id).len());

            let before = a.lock().expect("lock").len();
            event(&controller, "a", R2Event::ExitStandby).await;
            settle(&controller, &[&a]).await;
            let missed = changes(&a, &entity_id);
            assert_eq!(1, missed.len());
            assert_eq!("PLAYING", missed[0]["msg_data"]["attributes"]["state"]);
            let first = a.lock().expect("lock")[before]["msg"].clone();
            assert_eq!("device_state", first, "device_state comes first");

            // Sent only once.
            event(&controller, "a", R2Event::ExitStandby).await;
            settle(&controller, &[&a]).await;
            assert_eq!(1, changes(&a, &entity_id).len());
        }

        #[actix::test]
        async fn entity_states_after_standby_sends_no_events() {
            let (controller, key, a, _) = standby_setup("standby-states").await;
            let entity_id = EntityKind::MediaPlayer.entity_id(&key);
            assert!(
                request(&controller, "a", R2Request::GetEntityStates)
                    .await
                    .is_none()
            );
            settle(&controller, &[&a]).await;
            assert_eq!(
                Vec::<Value>::new(),
                changes(&a, &entity_id),
                "the response holds the state"
            );
            let response = a
                .lock()
                .expect("lock")
                .iter()
                .rfind(|m| m["msg"] == "entity_states")
                .cloned()
                .expect("response");
            assert_eq!("PLAYING", response["msg_data"][0]["attributes"]["state"]);

            // Another request does not send it either.
            request(&controller, "a", R2Request::GetDriverVersion).await;
            settle(&controller, &[&a]).await;
            assert_eq!(Vec::<Value>::new(), changes(&a, &entity_id));
        }

        #[actix::test]
        async fn device_state_request_comes_before_missed_states() {
            let (controller, key, a, _) = standby_setup("standby-device-state").await;
            let entity_id = EntityKind::MediaPlayer.entity_id(&key);
            let before = a.lock().expect("lock").len();
            assert!(
                request(&controller, "a", R2Request::GetDeviceState)
                    .await
                    .is_none()
            );
            settle(&controller, &[&a]).await;
            let messages = a.lock().expect("lock");
            assert_eq!(before + 2, messages.len());
            assert_eq!("device_state", messages[before]["msg"]);
            assert_eq!("entity_change", messages[before + 1]["msg"]);
            assert_eq!(
                entity_id.as_str(),
                messages[before + 1]["msg_data"]["entity_id"]
            );
        }

        #[actix::test]
        async fn wake_sends_only_subscribed_ids() {
            let (controller, key, a) = single("standby-ids").await;
            let player = EntityKind::MediaPlayer.entity_id(&key);
            let remote = EntityKind::Remote.entity_id(&key);
            request(&controller, "a", R2Request::GetEntityStates).await;
            subscribe(&controller, "a", &player).await;
            event(&controller, "a", R2Event::EnterStandby).await;
            let events = [
                change(&key, "PLAYING"),
                change_of(&key, EntityKind::Remote, "ON"),
            ];
            device_events(&controller, events, &[]).await;
            event(&controller, "a", R2Event::ExitStandby).await;
            settle(&controller, &[&a]).await;
            assert_eq!(1, changes(&a, &player).len());
            assert_eq!(Vec::<Value>::new(), changes(&a, &remote));

            // The other entity stays stale until it is subscribed.
            subscribe(&controller, "a", &remote).await;
            settle(&controller, &[&a]).await;
            assert_eq!(1, changes(&a, &remote).len());
            assert_eq!(1, changes(&a, &player).len());
        }

        #[actix::test]
        async fn subscribe_response_comes_before_the_changed_states() {
            let (controller, key, a) = single("subscribe-order").await;
            let player = EntityKind::MediaPlayer.entity_id(&key);
            let remote = EntityKind::Remote.entity_id(&key);
            request(&controller, "a", R2Request::GetEntityStates).await;
            subscribe(&controller, "a", &player).await;
            device_events(
                &controller,
                [change_of(&key, EntityKind::Remote, "ON")],
                &[],
            )
            .await;
            let response = controller
                .send(R2RequestMsg {
                    ws_id: "a".into(),
                    req_id: 9,
                    request: R2Request::SubscribeEvents,
                    msg_data: Some(json!({ "entity_ids": [remote] })),
                })
                .await
                .expect("send")
                .expect("ok");
            assert!(
                response.is_none(),
                "the controller sends the response itself"
            );
            settle(&controller, &[&a]).await;
            let resp = position(&a, |m| m["kind"] == "resp" && m["req_id"] == 9).expect("response");
            let change = position(&a, |m| {
                m["msg"] == "entity_change" && m["msg_data"]["entity_id"] == remote.as_str()
            })
            .expect("event");
            assert!(
                resp < change,
                "response {resp} must come before the event {change}"
            );
        }

        /// Changes that no Remote gets are stored: the first attributes of an entity and a
        /// later change.
        #[actix::test]
        async fn changes_without_a_subscription_are_stored() {
            let (controller, key, a) = single("store-unsubscribed").await;
            let player = EntityKind::MediaPlayer.entity_id(&key);
            let mut attrs = Map::new();
            attrs.insert("state".into(), "ON".into());
            attrs.insert("media_title".into(), "Song".into());
            let first = DeviceEvent::Changes {
                key: key.clone(),
                changes: vec![(EntityKind::MediaPlayer, attrs)],
            };
            device_events(&controller, [first, change(&key, "PLAYING")], &[]).await;
            request(&controller, "a", R2Request::GetEntityStates).await;
            settle(&controller, &[&a]).await;
            assert_eq!(Vec::<Value>::new(), changes(&a, &player), "no event");
            let response = a
                .lock()
                .expect("lock")
                .iter()
                .rfind(|m| m["msg"] == "entity_states")
                .cloned()
                .expect("response");
            assert_eq!(
                json!([{
                    "entity_type": "media_player",
                    "entity_id": player,
                    "attributes": { "state": "PLAYING", "media_title": "Song" },
                }]),
                response["msg_data"]
            );
        }

        #[actix::test]
        async fn entity_states_clears_subscribed_stale_ids() {
            let (controller, key, a) = single("standby-ids-states").await;
            let player = EntityKind::MediaPlayer.entity_id(&key);
            request(&controller, "a", R2Request::GetEntityStates).await;
            subscribe(&controller, "a", &player).await;
            end_connect(&controller, &key).await;
            event(&controller, "a", R2Event::EnterStandby).await;
            device_events(&controller, [change(&key, "PLAYING")], &[]).await;
            request(&controller, "a", R2Request::GetEntityStates).await;
            request(&controller, "a", R2Request::GetDriverVersion).await;
            // A wake-up event sends missed states also when the Remote is awake.
            event(&controller, "a", R2Event::ExitStandby).await;
            settle(&controller, &[&a]).await;
            assert_eq!(Vec::<Value>::new(), changes(&a, &player));
        }

        #[actix::test]
        async fn unsubscribe_empty_ids_does_nothing() {
            let (controller, key, a) = single("unsubscribe-empty").await;
            let player = EntityKind::MediaPlayer.entity_id(&key);
            let data = |ids: Value| Some(json!({ "entity_ids": ids }));
            request_data(
                &controller,
                "a",
                R2Request::SubscribeEvents,
                data(json!([])),
            )
            .await;
            end_connect(&controller, &key).await;
            request(&controller, "a", R2Request::GetEntityStates).await;
            let response = request_data(
                &controller,
                "a",
                R2Request::UnsubscribeEvents,
                data(json!([])),
            )
            .await;
            assert_eq!(
                Some(200),
                response.map(|r| r["code"].clone()).and_then(|c| c.as_u64())
            );
            device_events(&controller, [change(&key, "ON")], &[&a]).await;
            assert_eq!(1, changes(&a, &player).len(), "still subscribed to all");

            request(&controller, "a", R2Request::UnsubscribeEvents).await;
            device_events(&controller, [change(&key, "OFF")], &[&a]).await;
            assert_eq!(
                1,
                changes(&a, &player).len(),
                "no msg_data unsubscribes all"
            );
        }

        #[actix::test]
        async fn no_missed_states_before_states_read() {
            let (controller, key, a) = single("standby-unread").await;
            let player = EntityKind::MediaPlayer.entity_id(&key);
            request(&controller, "a", R2Request::SubscribeEvents).await;
            event(&controller, "a", R2Event::EnterStandby).await;
            device_events(&controller, [change(&key, "PLAYING")], &[]).await;
            event(&controller, "a", R2Event::ExitStandby).await;
            settle(&controller, &[&a]).await;
            assert_eq!(Vec::<Value>::new(), changes(&a, &player));
        }

        #[actix::test]
        async fn other_request_sends_changes_from_standby() {
            let (controller, key, a, _) = standby_setup("standby-request").await;
            let entity_id = EntityKind::MediaPlayer.entity_id(&key);
            assert!(
                request(&controller, "a", R2Request::GetDriverVersion)
                    .await
                    .is_some()
            );
            settle(&controller, &[&a]).await;
            assert_eq!(1, changes(&a, &entity_id).len());
        }
    }
}
