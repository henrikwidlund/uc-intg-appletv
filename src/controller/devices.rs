// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Apple TV devices of the controller: entity states, subscriptions and commands.

use crate::config_store::{DeviceConfig, sort_list_order};
use crate::controller::{Controller, R2AudioChunkMsg, R2RequestMsg, SendWsMessage};
use crate::device::{
    AppleTvActor, AudioChunk, Browse, Command, Connect, DeviceCache, DeviceEvent, DeviceStatus,
    Disconnect, Reply, Stop, UpdateConfig,
};
use crate::entities::{self, EntityKind, media_player};
use crate::errors::ServiceError;
use crate::util::{DeserializeMsgData, return_fut_err};
use actix::{Actor, Addr, AsyncContext, Context, Handler, Message, ResponseFuture};
use bytestring::ByteString;
use log::{debug, info, warn};
use serde::Serialize;
use serde_json::{Map, Value};
use std::cmp::Ordering;
use std::sync::Arc;
use uc_api::EntityType;
use uc_api::intg::ws::BrowseMediaMsgData;
use uc_api::intg::{
    AssistantError, AssistantErrorCode, AssistantEvent, AvailableIntgEntity, DeviceState,
    EntityCommand,
};
use uc_api::ws::{EventCategory, WsMessage};

/// Attribute that changes with each position update.
const POSITION_UPDATED_AT: &str = "media_position_updated_at";

/// `entity_change` data. Borrows the attributes, so that they are not copied to serialize them.
#[derive(Serialize)]
pub(super) struct EntityChangeRef<'a> {
    entity_type: EntityType,
    entity_id: &'a str,
    attributes: &'a Map<String, Value>,
}

/// Event, the same as [`WsMessage::event`] gives. Borrows the data, so that it is not copied to
/// serialize it.
#[derive(Serialize)]
struct EventRef<'a, T> {
    kind: &'static str,
    msg: &'a str,
    cat: EventCategory,
    ts: jiff::Timestamp,
    msg_data: T,
}

/// Start size of the text of an event, in bytes.
const EVENT_CAPACITY: usize = 512;

/// Serialize an event once, to send it to each Remote.
fn event_text<T: Serialize>(msg: &str, cat: EventCategory, data: T) -> Option<ByteString> {
    let event = EventRef {
        kind: "event",
        msg,
        cat,
        ts: jiff::Timestamp::now(),
        msg_data: data,
    };
    // Most events fit, so the text is not copied while it grows.
    let mut buf = Vec::with_capacity(EVENT_CAPACITY);
    match serde_json::to_writer(&mut buf, &event) {
        // serde_json writes valid UTF-8, so this does not fail.
        Ok(()) => String::from_utf8(buf).ok().map(Into::into),
        Err(e) => {
            warn!("{msg} serialize error: {e}");
            None
        }
    }
}

/// Serialize an `entity_change` event once, to send it to each Remote.
fn entity_change_text<T: Serialize>(data: T) -> Option<ByteString> {
    event_text("entity_change", EventCategory::Entity, data)
}

/// Text of the error event for a voice session of a device that was removed or got a new actor.
const DEVICE_STOPPED: &str = "The Apple TV was removed or changed.";

/// A `voice_start` failed: undo its voice session entry.
#[derive(Message)]
#[rtype(result = "()")]
struct EndVoiceSession(StartedVoiceSession);

/// The voice session entry that a `voice_start` made.
pub(super) struct StartedVoiceSession {
    /// The Remote connection and its session id.
    id: (Arc<str>, u32),
    /// Device key of the session that had this id before. That session is still active on its
    /// device if the `voice_start` fails.
    before: Option<Arc<str>>,
}

/// An active voice session. The Remote that started it gets the assistant events.
pub(super) struct VoiceSession {
    /// Device key.
    pub key: Arc<str>,
}

/// One configured Apple TV.
pub(super) struct Device {
    pub cfg: DeviceConfig,
    pub addr: Addr<AppleTvActor>,
    pub status: DeviceStatus,
    /// An awake Remote uses the device. Set by [`Controller::update_connections`].
    pub wanted: bool,
    /// Number of [`UpdateConfig`] messages sent to the actor.
    pub cfg_version: u64,
}

impl Device {
    /// Use `cfg` and send it to the actor.
    pub fn update_config(&mut self, cfg: DeviceConfig) {
        self.cfg = cfg;
        self.send_config();
    }

    /// Send `cfg` to the actor.
    fn send_config(&mut self) {
        self.cfg_version += 1;
        self.addr.do_send(UpdateConfig(self.cfg.clone()));
    }
}

/// What made [`Controller::update_connections`] run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Trigger {
    /// A Remote woke up: connect each used device, also when it was used before. This also
    /// tries a device with a pairing error again.
    Wake,
    /// A Remote went to sleep or left: disconnect each device that is not used.
    Sleep,
    /// Subscriptions or the setup changed: send only where the need changed. A connect that a
    /// command started for a device that is not used is not stopped.
    Change,
}

/// The message to send to a device: `Some(true)` for Connect, `Some(false)` for Disconnect.
const fn connection_message(want: bool, was_wanted: bool, trigger: Trigger) -> Option<bool> {
    let changed = want != was_wanted;
    match (want, trigger) {
        (true, Trigger::Wake) | (false, Trigger::Sleep) => Some(want),
        _ if changed => Some(want),
        _ => None,
    }
}

impl Controller {
    /// Start the actor of a device. `cache` holds the saved lists, or empty lists.
    pub(super) fn add_device(
        &mut self,
        cfg: DeviceConfig,
        cache: DeviceCache,
        ctx: &Context<Self>,
    ) {
        let key: Arc<str> = cfg.key.as_str().into();
        let addr = AppleTvActor::new(
            key.clone(),
            cfg.clone(),
            cache,
            self.device_ctx.clone(),
            ctx.address().recipient(),
        )
        .start();
        // Remove first: `insert` keeps the old key, and events are matched by the key instance.
        // The new actor uses the same cache file.
        let replaced = self.stop_device(&key, false).is_some();
        self.devices.insert(
            key,
            Device {
                cfg,
                addr,
                status: DeviceStatus::Disconnected,
                wanted: false,
                cfg_version: 0,
            },
        );
        if replaced {
            // The replaced device might have had an error.
            self.update_device_state();
        }
    }

    /// True if the key belongs to the running actor of the device.
    fn is_current(&self, key: &Arc<str>) -> bool {
        self.devices
            .get_key_value(&**key)
            .is_some_and(|(k, _)| Arc::ptr_eq(k, key))
    }

    /// Stop the actor of a device and forget its entities. The actor deletes the cache file when
    /// it stops, so the delete comes after its last save. If the driver stops before the actor
    /// handles `Stop`, the cache file stays. It is overwritten when the same device is configured
    /// again.
    pub(super) fn remove_device(&mut self, key: &str) -> Option<DeviceConfig> {
        let device = self.stop_device(key, true)?;
        self.entities
            .retain(|id, _| EntityKind::parse(id).is_none_or(|(k, _)| k != key));
        // The removed device might have had an error.
        self.update_device_state();
        Some(device.cfg)
    }

    /// Take a device out of `devices`, stop its actor and end its voice sessions. The stopping
    /// actor sends no end event for them.
    fn stop_device(&mut self, key: &str, remove_cache: bool) -> Option<Device> {
        let device = self.devices.remove(key)?;
        device.addr.do_send(Stop { remove_cache });
        self.end_voice_sessions(key);
        Some(device)
    }

    /// End the voice sessions of the device with this key, when its actor is stopped: a Remote
    /// that is not in standby gets one error event for each session, and the entry is removed.
    /// A late event of the stopped actor finds no entry and is not sent. If a `voice_start`
    /// still waits for its answer, the error event can reach the Remote before that answer.
    fn end_voice_sessions(&mut self, key: &str) {
        let ended = self
            .voice_sessions
            .extract_if(|_, session| *session.key == *key);
        for ((ws_id, session_id), _) in ended {
            // As for the other assistant events: not sent to a Remote in standby.
            let Some(session) = self.sessions.get(&ws_id).filter(|s| !s.standby) else {
                debug!("[{ws_id}] end of voice session {session_id} not sent: no awake Remote");
                continue;
            };
            let event = AssistantEvent::Error {
                entity_id: EntityKind::VoiceAssistant.entity_id(key),
                session_id,
                data: AssistantError {
                    code: AssistantErrorCode::ServiceUnavailable,
                    message: DEVICE_STOPPED.into(),
                },
            };
            if let Some(text) = event_text("assistant_event", EventCategory::Entity, &event) {
                Self::send_to_session(&ws_id, session, SendWsMessage::Text(text));
            }
        }
    }

    /// The configuration of all devices, in no order. The save and backup functions sort it.
    pub(super) fn configs(&self) -> Vec<&DeviceConfig> {
        self.devices.values().map(|d| &d.cfg).collect()
    }

    /// The configuration of all devices, in [`DeviceConfig::cmp_list_order`].
    pub(super) fn sorted_configs(&self) -> Vec<&DeviceConfig> {
        let mut devices = self.configs();
        sort_list_order(&mut devices);
        devices
    }

    /// Queue the save of the configuration of all devices. A write error is only logged.
    pub(super) fn queue_devices(&self) -> Result<(), ServiceError> {
        self.store.queue_devices(&mut self.configs())?;
        Ok(())
    }

    /// The entity definitions, only of `entity_type` if it is given, in the order of
    /// [`Self::send_order`].
    pub(super) fn available_entities(
        &self,
        entity_type: Option<EntityType>,
    ) -> Vec<AvailableIntgEntity> {
        let mut list: Vec<AvailableIntgEntity> = self
            .devices
            .values()
            .flat_map(|d| entities::definitions(&d.cfg))
            .filter(|e| entity_type.is_none_or(|t| e.entity_type == t))
            .collect();
        list.sort_unstable_by(|a, b| {
            self.send_order((a.entity_type, &a.entity_id), (b.entity_type, &b.entity_id))
        });
        list
    }

    /// States of the subscribed entities, or of all entities without subscriptions.
    /// Same order as [`Self::available_entities`].
    pub(super) fn entity_states(&self, ws_id: &str) -> Vec<EntityChangeRef<'_>> {
        let session = self.sessions.get(ws_id);
        let mut states: Vec<EntityChangeRef<'_>> = self
            .entities
            .iter()
            .filter(|(id, _)| {
                session.is_none_or(|s| s.subscribed_entities.is_empty() || s.wants(id))
            })
            .filter_map(|(id, attrs)| entity_change(id, attrs))
            .collect();
        states.sort_unstable_by(|a, b| {
            self.send_order((a.entity_type, a.entity_id), (b.entity_type, b.entity_id))
        });
        states
    }

    /// The Remote reads the entity states now. Entities in the answer are not stale any more.
    /// Entities left out of the answer are marked stale, so they are sent when subscribed.
    pub(super) fn mark_states_read(&mut self, ws_id: &str) {
        let Some(session) = self.sessions.get_mut(ws_id) else {
            return;
        };
        session.states_read = true;
        if session.subscribe_all || session.subscribed_entities.is_empty() {
            session.stale.clear();
            return;
        }
        session
            .stale
            .retain(|id| !session.subscribed_entities.contains(id));
        for id in self.entities.keys() {
            if !session.subscribed_entities.contains(id) && !session.stale.contains(id) {
                session.stale.insert(id.clone());
            }
        }
    }

    /// The order for sending entities: media players first, then remotes, then the rest.
    /// Within each group: devices in [`DeviceConfig::cmp_list_order`], then entity id. An entity
    /// without a configured device comes first in its group, ordered by key. An id that does not
    /// parse has no device.
    fn send_order(&self, (ty_a, a): (EntityType, &str), (ty_b, b): (EntityType, &str)) -> Ordering {
        send_rank(ty_a).cmp(&send_rank(ty_b)).then_with(|| {
            let key_a = EntityKind::parse(a).map_or("", |(k, _)| k);
            let key_b = EntityKind::parse(b).map_or("", |(k, _)| k);
            if key_a == key_b {
                return a.cmp(b);
            }
            match (self.devices.get(key_a), self.devices.get(key_b)) {
                (Some(da), Some(db)) => da.cfg.cmp_list_order(&db.cfg),
                (da, db) => da
                    .is_some()
                    .cmp(&db.is_some())
                    .then_with(|| key_a.cmp(key_b)),
            }
        })
    }

    /// Subscribe entities. `None` or no ids means all entities.
    ///
    /// Sends only the entities that changed after the Remote read the states. The Remote reads
    /// the states itself, and one event per entity can fill the mailbox of the Remote core.
    pub(super) fn subscribe(&mut self, ws_id: &str, entity_ids: Option<Vec<String>>) {
        let Some(session) = self.sessions.get_mut(ws_id) else {
            return;
        };
        let entity_ids = entity_ids.unwrap_or_default();
        let all = entity_ids.is_empty();
        let stale: Vec<String> = if all {
            session.subscribe_all = true;
            session.stale.drain().collect()
        } else {
            let mut stale = Vec::new();
            for id in entity_ids {
                if let Some(changed) = session.stale.take(&id) {
                    stale.push(changed);
                }
                session.subscribed_entities.insert(id);
            }
            stale
        };
        self.send_entities(ws_id, &stale);
        self.update_connections(Trigger::Change);
    }

    /// Send the subscribed entities that changed while the Remote was in standby. Each entity is
    /// sent once, with its current state. Sending all entities at each wake-up can fill the
    /// mailbox of the Remote core.
    ///
    /// Subscribed entities are stale only after a standby, so call it after
    /// [`Controller::wake`] returned true or after a wake-up event.
    pub(super) fn send_missed_states(&mut self, ws_id: &str) {
        let Some(session) = self.sessions.get_mut(ws_id) else {
            return;
        };
        if session.standby || session.stale.is_empty() {
            return;
        }
        // Other stale entities stay for a later subscription.
        let (all, subscribed) = (session.subscribe_all, &session.subscribed_entities);
        let missed: Vec<String> = session
            .stale
            .extract_if(|id| all || subscribed.contains(id))
            .collect();
        self.send_entities(ws_id, &missed);
    }

    /// Send the current state of each entity in `ids`, in the order of [`Self::send_order`].
    fn send_entities(&self, ws_id: &str, ids: &[String]) {
        if ids.is_empty() {
            return;
        }
        let mut changes: Vec<EntityChangeRef<'_>> = ids
            .iter()
            .filter_map(|id| self.entities.get_key_value(id))
            .filter_map(|(id, attrs)| entity_change(id, attrs))
            .collect();
        changes.sort_unstable_by(|a, b| {
            self.send_order((a.entity_type, a.entity_id), (b.entity_type, b.entity_id))
        });
        for change in &changes {
            self.send_entity_change(ws_id, change);
        }
    }

    /// Unsubscribe entities. `None` means all entities, no ids means none.
    pub(super) fn unsubscribe(&mut self, ws_id: &str, entity_ids: Option<&[String]>) {
        let Some(session) = self.sessions.get_mut(ws_id) else {
            return;
        };
        match entity_ids {
            None => {
                session.subscribe_all = false;
                session.subscribed_entities.clear();
            }
            Some([]) => return,
            Some(entity_ids) => {
                if session.subscribe_all {
                    // "All" becomes the list of all configured entities, so single ids can be
                    // removed. Also entities without a state yet.
                    session.subscribe_all = false;
                    for key in self.devices.keys() {
                        session
                            .subscribed_entities
                            .extend(EntityKind::all().map(|kind| kind.entity_id(key)));
                    }
                }
                for id in entity_ids {
                    session.subscribed_entities.remove(id);
                }
            }
        }
        self.update_connections(Trigger::Change);
    }

    /// Store in [`Device::wanted`] which devices an awake Remote subscribed to, and send Connect
    /// or Disconnect as `trigger` says, see [`connection_message`].
    /// Call it after each change that can change which devices an awake Remote uses.
    pub(super) fn update_connections(&mut self, trigger: Trigger) {
        for (key, device) in &mut self.devices {
            let want = self.sessions.values().any(|s| s.awake() && s.uses(key));
            let message = connection_message(want, device.wanted, trigger);
            device.wanted = want;
            match message {
                Some(true) => device.addr.do_send(Connect),
                Some(false) => {
                    if matches!(
                        device.status,
                        DeviceStatus::Connecting | DeviceStatus::Connected
                    ) {
                        debug!(
                            "[{}] not used by an awake Remote, disconnecting",
                            device.cfg.name
                        );
                    }
                    device.addr.do_send(Disconnect);
                }
                None => {}
            }
        }
    }

    pub(super) fn entity_command(
        &mut self,
        msg: R2RequestMsg,
        ctx: &Context<Self>,
    ) -> ResponseFuture<Result<Option<SendWsMessage>, ServiceError>> {
        let req_id = msg.req_id;
        let ws_id = Arc::clone(&msg.ws_id);
        let command: EntityCommand = match msg.deserialize() {
            Ok(c) => c,
            Err(e) => return_fut_err!(e.into()),
        };
        let addr = match self.device_for(&command.entity_id) {
            Ok(v) => v,
            Err(e) => return_fut_err!(e),
        };
        // The Remote subscribes the entities it uses. The command still runs: the device
        // connects for it.
        if let Some((key, _)) = EntityKind::parse(&command.entity_id)
            && !self.sessions.values().any(|s| s.uses(key))
        {
            warn!(
                "command for {}, but no Remote subscribed an entity of this device",
                command.entity_id
            );
        }
        let (addr, kind) = addr;
        if kind.entity_type() != command.entity_type {
            return_fut_err!(ServiceError::BadRequest(format!(
                "Invalid entity type for {}",
                command.entity_id
            )));
        }
        let voice_session = self.voice_session(&command, &ws_id);
        let controller = ctx.address();
        // The device answers a voice command through the controller, so the answer comes
        // before the assistant events of the session. One exception: the error event of
        // `end_voice_sessions`, when the device is stopped before the controller gets the answer.
        let reply = (kind == EntityKind::VoiceAssistant).then_some(Reply { ws_id, req_id });
        let answered = reply.is_some();
        // Queued now, so a `voice_start` reaches the device before the audio that follows it.
        // `addr` is a new clone, and a new address never waits: `send` queues the command at
        // once, also when the mailbox is full.
        let request = addr.send(Command {
            kind,
            cmd_id: command.cmd_id,
            params: command.params,
            reply,
        });
        Box::pin(async move {
            let result = request
                .await
                .unwrap_or_else(|e| Err(ServiceError::from_device_mailbox(e)));
            if let Err(e) = result {
                if let Some(session) = voice_session {
                    controller.do_send(EndVoiceSession(session));
                }
                return Err(e);
            }
            if answered {
                return Ok(None);
            }
            // The device answers before the command runs. Errors after this reply are only
            // logged.
            Ok(Some(command_sent(req_id)))
        })
    }

    pub(super) fn browse_media(
        &self,
        msg: R2RequestMsg,
        resp_msg: &'static str,
    ) -> ResponseFuture<Result<Option<SendWsMessage>, ServiceError>> {
        let req_id = msg.req_id;
        let data: BrowseMediaMsgData = match msg.deserialize() {
            Ok(d) => d,
            Err(e) => return_fut_err!(e.into()),
        };
        let (addr, kind) = match self.device_for(&data.entity_id) {
            Ok(v) => v,
            Err(e) => return_fut_err!(e),
        };
        if kind != EntityKind::MediaPlayer {
            return_fut_err!(ServiceError::BadRequest(
                "Only media players can be browsed".into()
            ));
        }
        Box::pin(async move {
            let result = addr
                .send(Browse {
                    media_id: data.media_id,
                    paging: data.paging.unwrap_or_default(),
                })
                .await
                .map_err(ServiceError::from_device_mailbox)??;
            Ok(Some(WsMessage::response(req_id, resp_msg, result).into()))
        })
    }

    fn device_for(
        &self,
        entity_id: &str,
    ) -> Result<(Addr<AppleTvActor>, EntityKind), ServiceError> {
        let (key, kind) = EntityKind::parse(entity_id)
            .ok_or_else(|| ServiceError::NotFound(format!("Unknown entity: {entity_id}")))?;
        let device = self
            .devices
            .get(key)
            .ok_or_else(|| ServiceError::NotFound(format!("Unknown entity: {entity_id}")))?;
        Ok((device.addr.clone(), kind))
    }

    fn send_entity_change(&self, ws_id: &str, change: &EntityChangeRef<'_>) {
        if let Some(text) = entity_change_text(change) {
            self.send_r2_msg(ws_id, SendWsMessage::Text(text));
        }
    }

    /// Store changed attributes and send them to the subscribed Remotes.
    fn apply_changes(&mut self, key: &str, updates: Vec<(EntityKind, Map<String, Value>)>) {
        // Late event of a removed device.
        if !self.devices.contains_key(key) {
            return;
        }
        let mut entity_id = String::new();
        for (kind, mut attrs) in updates {
            entity_id.clear();
            kind.write_entity_id(key, &mut entity_id);
            let (mut send, mut tracked) = (false, false);
            for s in self.sessions.values() {
                let wants = s.wants(&entity_id);
                // A Remote in standby gets the entity when it wakes up, if it read the states.
                send |= !s.standby && wants;
                tracked |= s.keeps(wants);
            }
            // After this, `attrs` holds only the changed attributes.
            let cache = self.entities.get(&entity_id);
            let any = if let Some(cache) = cache {
                diff(cache, &mut attrs)
            } else {
                stamp_first_position(&mut attrs);
                !attrs.is_empty()
            };
            if any {
                if tracked {
                    for session in self.sessions.values_mut() {
                        if session.tracks(&entity_id) && !session.stale.contains(&entity_id) {
                            session.stale.insert(entity_id.clone());
                        }
                    }
                }
                if send {
                    self.send_changes(kind, &entity_id, &attrs);
                }
            }
            if let Some(cache) = self.entities.get_mut(&entity_id) {
                cache.extend(attrs);
            } else {
                self.entities.insert(entity_id.clone(), attrs);
            }
        }
    }

    /// Send `entity_change` with the changed attributes `attrs` to the awake Remotes that
    /// subscribed the entity. The message is serialized once.
    fn send_changes(&self, kind: EntityKind, entity_id: &str, attrs: &Map<String, Value>) {
        let mut targets = self
            .sessions
            .iter()
            .filter(|(_, s)| !s.standby && s.wants(entity_id))
            .peekable();
        if targets.peek().is_none() {
            return;
        }
        let Some(text) = entity_change_text(EntityChangeRef {
            entity_type: kind.entity_type(),
            entity_id,
            attributes: attrs,
        }) else {
            return;
        };
        for (ws_id, session) in targets {
            Self::send_to_session(ws_id, session, SendWsMessage::Text(text.clone()));
        }
    }

    /// Driver state: error while one device has invalid credentials.
    fn update_device_state(&mut self) {
        let state = if self
            .devices
            .values()
            .any(|d| d.status == DeviceStatus::AuthError)
        {
            DeviceState::Error
        } else {
            DeviceState::Connected
        };
        if state != self.device_state {
            self.device_state = state;
            for ws_id in self.sessions.keys() {
                self.send_device_state(ws_id);
            }
        }
    }
}

/// Attributes that give the position timestamp a new value when they change.
const POSITION_ATTRIBUTES: [&str; 3] = ["media_position", "media_duration", "state"];

/// Keep in `attrs` only the attributes that differ from the cache. Returns whether anything
/// changed. The caller stores `attrs` in the cache.
fn diff(cache: &Map<String, Value>, attrs: &mut Map<String, Value>) -> bool {
    let differs = |name: &str, value: &Value| cache.get(name) != Some(value);
    // The Remote counts on from the timestamp while playing, so a resume needs a new one.
    let new_position = POSITION_ATTRIBUTES
        .iter()
        .any(|name| attrs.get(*name).is_some_and(|value| differs(name, value)));
    let mut any = false;
    attrs.retain(|name, value| {
        if name == POSITION_UPDATED_AT {
            // The timestamp is only sent with a new position, duration or state.
            if new_position {
                *value = media_player::position_timestamp().into();
            }
            return new_position;
        }
        let changed = differs(name, value);
        any |= changed;
        changed
    });
    any
}

/// The first attributes of an entity: a position gets its time, so that the Remote counts on
/// from the start.
fn stamp_first_position(attrs: &mut Map<String, Value>) {
    if attrs.contains_key(POSITION_UPDATED_AT) && attrs.contains_key("media_position") {
        attrs.insert(
            POSITION_UPDATED_AT.into(),
            media_player::position_timestamp().into(),
        );
    }
}

/// The entity belongs to the device with this key.
pub(super) fn is_of_device(entity_id: &str, key: &str) -> bool {
    EntityKind::parse(entity_id).is_some_and(|(k, _)| k == key)
}

/// Send order of an entity type: media player, remote, then the rest.
const fn send_rank(ty: EntityType) -> u8 {
    match ty {
        EntityType::MediaPlayer => 0,
        EntityType::Remote => 1,
        _ => 2,
    }
}

fn entity_change<'a>(
    entity_id: &'a str,
    attributes: &'a Map<String, Value>,
) -> Option<EntityChangeRef<'a>> {
    let (_, kind) = EntityKind::parse(entity_id)?;
    Some(EntityChangeRef {
        entity_type: kind.entity_type(),
        entity_id,
        attributes,
    })
}

/// Answer to an entity command that started. The text is the same as [`WsMessage::response`]
/// gives for a `result` with the code `OK`.
fn command_sent(req_id: u32) -> SendWsMessage {
    let text = format!(
        r#"{{"kind":"resp","req_id":{req_id},"msg":"result","code":200,"msg_data":{{"code":"OK","message":"Command sent"}}}}"#
    );
    SendWsMessage::Text(text.into())
}

impl Handler<DeviceEvent> for Controller {
    type Result = ();

    fn handle(&mut self, msg: DeviceEvent, _: &mut Self::Context) {
        if let DeviceEvent::Changes { key, .. }
        | DeviceEvent::Config { key, .. }
        | DeviceEvent::Status { key, .. } = &msg
            && !self.is_current(key)
        {
            // From a removed or replaced actor.
            return;
        }
        match msg {
            DeviceEvent::Changes { key, changes } => self.apply_changes(&key, changes),
            DeviceEvent::Config { key, cfg, version } => {
                // An actor that did not handle the last `UpdateConfig` yet has old values.
                let Some(device) = self
                    .devices
                    .get_mut(&*key)
                    .filter(|d| d.cfg_version == version)
                else {
                    return;
                };
                // Only take the values the device finds on the network.
                let own = &mut device.cfg;
                let address = own.address != cfg.address;
                if own.name == cfg.name && own.known_ids == cfg.known_ids && !address {
                    return;
                }
                info!("[{}] saving changed configuration", cfg.name);
                own.name = cfg.name;
                own.known_ids = cfg.known_ids;
                if address {
                    own.address = cfg.address;
                }
                // The device actors share this thread: do not wait for the disk.
                if let Err(e) = self.queue_devices() {
                    warn!("Saving the configuration failed: {e}");
                }
            }
            DeviceEvent::Status { key, status } => {
                if let Some(device) = self.devices.get_mut(&*key) {
                    device.status = status;
                    self.update_device_state();
                }
            }
            DeviceEvent::Accepted(Reply { ws_id, req_id }) => {
                self.send_r2_response(&ws_id, command_sent(req_id));
            }
            DeviceEvent::Assistant { ws_id, event } => {
                let session_id = assistant_session_id(&event);
                let last = matches!(
                    event,
                    AssistantEvent::Finished { .. } | AssistantEvent::Error { .. }
                );
                let id = (ws_id, session_id);
                let known = if last {
                    self.voice_sessions.remove(&id).is_some()
                } else {
                    self.voice_sessions.contains_key(&id)
                };
                let session = known.then(|| self.sessions.get_key_value(&id.0)).flatten();
                let Some((ws_id, session)) = session.filter(|(_, s)| !s.standby) else {
                    debug!(
                        "[{}] assistant_event of voice session {session_id} not sent: no voice session or no awake Remote",
                        id.0
                    );
                    return;
                };
                if let Some(text) = event_text("assistant_event", EventCategory::Entity, &event) {
                    Self::send_to_session(ws_id, session, SendWsMessage::Text(text));
                }
            }
        }
    }
}

impl Handler<R2AudioChunkMsg> for Controller {
    type Result = ();

    fn handle(&mut self, msg: R2AudioChunkMsg, _: &mut Self::Context) {
        let id = (msg.ws_id, msg.session_id);
        let device = self
            .voice_sessions
            .get(&id)
            .and_then(|v| self.devices.get(&v.key));
        let (ws_id, session_id) = id;
        let Some(device) = device else {
            // An end marker can come again after the session has ended.
            if msg.data.is_empty() {
                debug!("[{ws_id}] End of unknown voice session {session_id}");
            } else {
                warn!("[{ws_id}] Audio for unknown voice session {session_id}");
            }
            return;
        };
        device.addr.do_send(AudioChunk {
            ws_id,
            session_id,
            data: msg.data,
        });
    }
}

impl Handler<EndVoiceSession> for Controller {
    type Result = ();

    fn handle(&mut self, msg: EndVoiceSession, _: &mut Self::Context) {
        let StartedVoiceSession { id, before } = msg.0;
        match before {
            None => {
                self.voice_sessions.remove(&id);
            }
            // The session before goes on, unless it ended since the `voice_start`.
            Some(key) => {
                if let Some(session) = self.voice_sessions.get_mut(&id) {
                    session.key = key;
                }
            }
        }
    }
}

impl Controller {
    /// For a `voice_start`: remember the device of the voice session, for the audio chunks, and
    /// the Remote that started it. Other voice commands make no session. Returns the entry, to
    /// undo it if the command fails.
    pub(super) fn voice_session(
        &mut self,
        command: &EntityCommand,
        ws_id: &Arc<str>,
    ) -> Option<StartedVoiceSession> {
        if command.entity_type != EntityType::VoiceAssistant || command.cmd_id != "voice_start" {
            return None;
        }
        let session_id = command
            .params
            .as_ref()
            .and_then(|p| p.get("session_id"))
            .and_then(Value::as_u64)
            .and_then(|v| u32::try_from(v).ok());
        if let (Some(session_id), Some((key, _))) =
            (session_id, EntityKind::parse(&command.entity_id))
            && let Some((key, _)) = self.devices.get_key_value(key)
        {
            let id = (ws_id.clone(), session_id);
            let before = self
                .voice_sessions
                .insert(id.clone(), VoiceSession { key: key.clone() })
                .map(|v| v.key);
            return Some(StartedVoiceSession { id, before });
        }
        None
    }
}

/// Session id of an assistant event.
const fn assistant_session_id(event: &AssistantEvent) -> u32 {
    match event {
        AssistantEvent::Ready { session_id, .. }
        | AssistantEvent::SttResponse { session_id, .. }
        | AssistantEvent::TextResponse { session_id, .. }
        | AssistantEvent::SpeechResponse { session_id, .. }
        | AssistantEvent::Finished { session_id, .. }
        | AssistantEvent::Error { session_id, .. } => *session_id,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn map(v: Value) -> Map<String, Value> {
        v.as_object().cloned().expect("object")
    }

    #[test]
    fn connection_message_rules() {
        use Trigger::{Change, Sleep, Wake};
        // (want, was_wanted, trigger, message)
        let cases = [
            (true, false, Change, Some(true)),
            (false, true, Change, Some(false)),
            // No change: a connect started by a command is not stopped.
            (false, false, Change, None),
            (true, true, Change, None),
            // Wake connects again, for example after a pairing error.
            (true, true, Wake, Some(true)),
            (true, false, Wake, Some(true)),
            (false, false, Wake, None),
            (false, true, Wake, Some(false)),
            // Sleep disconnects also a device that a command connected.
            (false, false, Sleep, Some(false)),
            (false, true, Sleep, Some(false)),
            (true, true, Sleep, None),
            (true, false, Sleep, Some(true)),
        ];
        for (want, was, trigger, expected) in cases {
            assert_eq!(
                connection_message(want, was, trigger),
                expected,
                "{want} {was} {trigger:?}"
            );
        }
    }

    /// [`diff`], then store the changes in the cache as `apply_changes` does. Returns whether
    /// anything changed, and the changed attributes.
    fn merge(cache: &mut Map<String, Value>, attrs: Value) -> (bool, Map<String, Value>) {
        let mut attrs = map(attrs);
        let any = diff(cache, &mut attrs);
        cache.extend(attrs.clone());
        (any, attrs)
    }

    #[test]
    fn diff_keeps_only_changes() {
        let mut cache = map(json!({ "state": "ON", "media_position": 1 }));
        let (any, changed) = merge(&mut cache, json!({ "state": "ON", "media_title": "Song" }));
        assert!(any);
        assert_eq!(map(json!({ "media_title": "Song" })), changed);
        assert_eq!(
            map(json!({ "state": "ON", "media_position": 1, "media_title": "Song" })),
            cache
        );
    }

    /// The attribute names, sorted.
    fn keys(m: &Map<String, Value>) -> Vec<&str> {
        let mut keys: Vec<&str> = m.keys().map(String::as_str).collect();
        keys.sort_unstable();
        keys
    }

    #[test]
    fn position_timestamp_only_with_new_position() {
        let mut cache = map(json!({ "media_position": 1 }));
        let (any, changed) = merge(
            &mut cache,
            json!({ "media_position": 1, POSITION_UPDATED_AT: null }),
        );
        assert!(!any, "only a timestamp is no change");
        assert!(changed.is_empty(), "{changed:?}");
        assert_eq!(vec!["media_position"], keys(&cache));
        let (any, changed) = merge(
            &mut cache,
            json!({ "media_position": 2, POSITION_UPDATED_AT: null }),
        );
        assert!(any);
        assert_eq!(vec!["media_position", POSITION_UPDATED_AT], keys(&changed));
        assert!(changed[POSITION_UPDATED_AT].is_string());
        assert_eq!(changed, cache);
    }

    #[test]
    fn position_timestamp_with_new_state() {
        let mut cache = map(json!({ "state": "PAUSED", "media_position": 130 }));
        let (_, changed) = merge(
            &mut cache,
            json!({ "state": "PLAYING", "media_position": 130, POSITION_UPDATED_AT: null }),
        );
        assert_eq!(vec![POSITION_UPDATED_AT, "state"], keys(&changed));
        assert!(changed[POSITION_UPDATED_AT].is_string());
    }

    #[test]
    fn position_timestamp_with_new_duration() {
        let mut cache = map(json!({ "media_duration": 100, "media_position": 130 }));
        let (_, changed) = merge(
            &mut cache,
            json!({ "media_duration": 200, "media_position": 130, POSITION_UPDATED_AT: null }),
        );
        assert_eq!(vec!["media_duration", POSITION_UPDATED_AT], keys(&changed));
        // Another attribute does not give a new timestamp.
        let (any, changed) = merge(
            &mut cache,
            json!({ "media_title": "Song", POSITION_UPDATED_AT: null }),
        );
        assert!(any);
        assert_eq!(vec!["media_title"], keys(&changed));
    }

    #[test]
    fn first_position_gets_timestamp() {
        let mut attrs = map(json!({ "media_position": 5, POSITION_UPDATED_AT: null }));
        stamp_first_position(&mut attrs);
        assert!(attrs[POSITION_UPDATED_AT].is_string());

        let mut attrs = map(json!({ "state": "ON" }));
        stamp_first_position(&mut attrs);
        assert!(!attrs.contains_key(POSITION_UPDATED_AT));
    }

    #[test]
    fn command_sent_matches_ws_message() {
        use uc_api::ws::WsResultMsgData;

        for req_id in [0, 7, u32::MAX] {
            let SendWsMessage::Text(text) = command_sent(req_id) else {
                panic!("text");
            };
            let own: Value = serde_json::from_str(&text).expect("json");
            let data = WsResultMsgData::new("OK", "Command sent");
            let expected =
                serde_json::to_value(WsMessage::response(req_id, "result", data)).expect("json");
            assert_eq!(expected, own);
        }
    }

    /// The answer to a command: one block for the text and one for its shared owner.
    #[test]
    fn alloc_command_sent() {
        let mut req_id = 0;
        let (_, allocs) = crate::util::alloc_count::measure(|| {
            req_id += 1;
            command_sent(req_id)
        });
        // The bytes limit is about 5 % above the measured value.
        assert!(allocs.blocks <= 2 && allocs.bytes <= 238, "{allocs:?}");
    }

    #[test]
    fn response_text_matches_ws_message() {
        let a = map(json!({ "state": "ON", "volume": null }));
        let b = map(json!({ "state": "PLAYING" }));
        let states: Vec<EntityChangeRef<'_>> = [("media_player.x", &a), ("remote.x", &b)]
            .into_iter()
            .filter_map(|(id, attrs)| entity_change(id, attrs))
            .collect();
        let text = crate::controller::response_text(3, "entity_states", &states).expect("text");
        let own: Value = serde_json::from_str(&text).expect("json");
        let expected =
            serde_json::to_value(WsMessage::response(3, "entity_states", &states)).expect("json");
        assert_eq!(expected, own);
        assert_eq!(2, own["msg_data"].as_array().map_or(0, Vec::len));
    }

    #[test]
    fn event_text_matches_ws_message() {
        let event = AssistantEvent::Finished {
            entity_id: "voice_assistant.x".into(),
            session_id: 4,
        };
        let text = event_text("assistant_event", EventCategory::Entity, &event).expect("text");
        let mut own: Value = serde_json::from_str(&text).expect("json");
        let data = serde_json::to_value(&event).expect("json");
        let mut expected = serde_json::to_value(WsMessage::event(
            "assistant_event",
            EventCategory::Entity,
            data,
        ))
        .expect("json");
        assert!(own["ts"].is_string());
        own.as_object_mut().expect("object").remove("ts");
        expected.as_object_mut().expect("object").remove("ts");
        assert_eq!(expected, own);
    }

    /// A new position: build the attributes, merge them into the cache and build the event text.
    #[test]
    fn alloc_position_event() {
        use crate::device::state::{Dirty, Snapshot};
        use crate::entities::{EntityKind, attributes};
        use ratv::mrp::PlaybackState;

        let mut s = Snapshot {
            power: crate::device::state::Power::On,
            state: Some(PlaybackState::Playing),
            elapsed: Some(10.0),
            elapsed_timestamp: Some(100.0),
            rate: Some(1.0),
            duration: Some(200.0),
            ..Snapshot::default()
        };
        let event = |s: &Snapshot, cache: &mut Map<String, Value>| {
            let mut attrs = Map::new();
            attributes(
                s,
                EntityKind::MediaPlayer,
                Dirty::POSITION,
                100.0,
                &mut attrs,
            );
            assert!(diff(cache, &mut attrs));
            let text = entity_change_text(EntityChangeRef {
                entity_type: EntityType::MediaPlayer,
                entity_id: "media_player.x",
                attributes: &attrs,
            })
            .expect("text");
            cache.extend(attrs);
            text
        };
        let mut cache = Map::new();
        event(&s, &mut cache);
        let (text, allocs) = crate::util::alloc_count::measure(|| {
            s.elapsed = Some(if s.elapsed == Some(20.0) { 30.0 } else { 20.0 });
            event(&s, &mut cache)
        });
        assert!(
            text.contains("\"media_position\":20") || text.contains("\"media_position\":30"),
            "{text}"
        );
        assert!(text.contains("media_position_updated_at"), "{text}");
        assert!(
            !text.contains("media_duration"),
            "only changed attributes: {text}"
        );
        // Attribute names and the map, the timestamp and the text. The bytes limit is about 5 %
        // above the measured value, because other targets and Rust versions can allocate a
        // little more.
        assert!(allocs.blocks <= 6 && allocs.bytes <= 1301, "{allocs:?}");
    }

    #[test]
    fn entity_change_text_has_only_the_changes() {
        let cache = map(json!({ "state": "ON", "media_title": "Old" }));
        let mut attrs = map(json!({ "state": "ON", "media_title": "Song" }));
        assert!(diff(&cache, &mut attrs));
        let text = entity_change_text(EntityChangeRef {
            entity_type: EntityType::MediaPlayer,
            entity_id: "media_player.x",
            attributes: &attrs,
        })
        .expect("text");
        let v: Value = serde_json::from_str(&text).expect("json");
        assert_eq!("event", v["kind"]);
        assert_eq!("entity_change", v["msg"]);
        assert_eq!("ENTITY", v["cat"]);
        assert!(v["ts"].is_string());
        assert_eq!(
            json!({ "entity_type": "media_player", "entity_id": "media_player.x", "attributes": { "media_title": "Song" } }),
            v["msg_data"]
        );
    }

    mod cache {
        use crate::config_store::ConfigStore;
        use crate::config_store::tests::device;
        use crate::controller::Controller;
        use crate::controller::test_util::{
            DeviceAddr, connect, controller, settle, test_dir, wait_stopped,
        };
        use crate::device::{DeviceCache, DeviceStatus, SaveCacheNow};
        use actix::{Context, Handler, Message, MessageResult};
        use serde_json::Value;
        use uc_api::intg::DeviceState;

        /// Give the device a pairing error, then start a new actor for it. Returns the driver
        /// state before and after the new actor.
        #[derive(Message)]
        #[rtype(result = "(DeviceState, DeviceState)")]
        struct ReplaceAfterAuthError;

        impl Handler<ReplaceAfterAuthError> for Controller {
            type Result = MessageResult<ReplaceAfterAuthError>;
            fn handle(
                &mut self,
                _: ReplaceAfterAuthError,
                ctx: &mut Context<Self>,
            ) -> Self::Result {
                let cfg = device();
                let device = self.devices.get_mut(cfg.key.as_str()).expect("device");
                device.status = DeviceStatus::AuthError;
                self.update_device_state();
                let before = self.device_state;
                self.add_device(cfg, DeviceCache::default(), ctx);
                MessageResult((before, self.device_state))
            }
        }

        /// A new actor for a device with a pairing error ends the error state of the driver,
        /// and the Remote gets the new state.
        #[actix::test]
        async fn replaced_device_ends_the_error_state() {
            let name = "replace-auth-error";
            let dir = test_dir(name);
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("dir");
            let cfg = device();
            ConfigStore::new(&dir)
                .save_devices(&mut [&cfg])
                .expect("save")
                .wait()
                .await
                .expect("write");
            let controller = controller(name);
            let remote = connect(&controller, "a").await;
            let states = controller.send(ReplaceAfterAuthError).await.expect("send");
            assert_eq!((DeviceState::Error, DeviceState::Connected), states);
            settle(&controller, &[&remote]).await;
            let sent: Vec<Value> = remote
                .lock()
                .expect("lock")
                .iter()
                .filter(|m| m["msg"] == "device_state")
                .map(|m| m["msg_data"]["state"].clone())
                .collect();
            assert_eq!(vec!["CONNECTED", "ERROR", "CONNECTED"], sent);
            let _ = std::fs::remove_dir_all(&dir);
        }

        /// Queue a cache save in the actor, then remove the device or start a new actor for it.
        /// The save waits in the mailbox of the actor until the controller is done.
        #[derive(Message)]
        #[rtype(result = "()")]
        struct SaveThenStop {
            remove: bool,
        }

        impl Handler<SaveThenStop> for Controller {
            type Result = ();
            fn handle(&mut self, msg: SaveThenStop, ctx: &mut Context<Self>) {
                let cfg = device();
                let device = self.devices.get(cfg.key.as_str()).expect("device");
                device.addr.do_send(SaveCacheNow);
                if msg.remove {
                    self.remove_device(&cfg.key);
                } else {
                    self.add_device(cfg, DeviceCache::default(), ctx);
                }
            }
        }

        /// Run [`SaveThenStop`] and return `true` if the cache file exists at the end.
        async fn cache_exists_after(name: &str, remove: bool) -> bool {
            let dir = test_dir(name);
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("dir");
            let cfg = device();
            ConfigStore::new(&dir)
                .save_devices(&mut [&cfg])
                .expect("save")
                .wait()
                .await
                .expect("write");
            let controller = controller(name);
            let actor = controller
                .send(DeviceAddr(cfg.key.clone()))
                .await
                .expect("send")
                .expect("actor");
            controller
                .send(SaveThenStop { remove })
                .await
                .expect("send");
            wait_stopped(&controller, &actor).await;
            let exists = dir.join(format!("cache_{}.json", cfg.key)).exists();
            let _ = std::fs::remove_dir_all(&dir);
            exists
        }

        #[actix::test]
        async fn removed_device_has_no_cache_after_a_late_save() {
            assert!(!cache_exists_after("cache-remove", true).await);
        }

        #[actix::test]
        async fn replaced_device_keeps_the_cache() {
            assert!(cache_exists_after("cache-replace", false).await);
        }
    }

    mod order {
        use crate::config_store::DeviceConfig;
        use crate::config_store::tests::device;
        use crate::controller::Controller;
        use crate::controller::test_util::{controller, test_dir};
        use crate::device::DeviceCache;
        use actix::{Context, Handler, Message, MessageResult};
        use uc_api::EntityType;

        /// Add devices whose names differ only in case, then return the entity ids in
        /// `send_order` and the keys of `sorted_configs`.
        #[derive(Message)]
        #[rtype(result = "(Vec<String>, Vec<String>)")]
        struct Orders;

        impl Handler<Orders> for Controller {
            type Result = MessageResult<Orders>;
            fn handle(&mut self, _: Orders, ctx: &mut Context<Self>) -> Self::Result {
                for (name, key) in [("living room", "B"), ("Kitchen", "A"), ("Living Room", "C")] {
                    let cfg = DeviceConfig {
                        name: name.into(),
                        key: key.into(),
                        ..device()
                    };
                    self.add_device(cfg, DeviceCache::default(), ctx);
                }
                let mut entities = [
                    (EntityType::VoiceAssistant, "voice_assistant.A"),
                    (EntityType::Select, "select.A.shuffle"),
                    (EntityType::Select, "select.A.app"),
                    (EntityType::MediaPlayer, "media_player.B"),
                    (EntityType::Remote, "remote.B"),
                    (EntityType::MediaPlayer, "media_player.UNKNOWN2"),
                    (EntityType::Sensor, "bogus"),
                    (EntityType::MediaPlayer, "media_player.C"),
                    (EntityType::MediaPlayer, "media_player.UNKNOWN1"),
                    (EntityType::MediaPlayer, "media_player.A"),
                ];
                entities.sort_unstable_by(|&a, &b| self.send_order(a, b));
                let ids = entities.iter().map(|(_, id)| (*id).to_owned()).collect();
                let keys = self
                    .sorted_configs()
                    .iter()
                    .map(|c| c.key.clone())
                    .collect();
                MessageResult((ids, keys))
            }
        }

        #[actix::test]
        async fn devices_and_entities_use_the_list_order() {
            let name = "list-order";
            let _ = std::fs::remove_dir_all(test_dir(name));
            let (ids, keys) = controller(name).send(Orders).await.expect("send");
            assert_eq!(
                vec![
                    // Entities without a configured device come first, by key.
                    "media_player.UNKNOWN1",
                    "media_player.UNKNOWN2",
                    "media_player.A",
                    "media_player.C",
                    "media_player.B",
                    "remote.B",
                    // An id that does not parse has no device.
                    "bogus",
                    // The same device: by entity id.
                    "select.A.app",
                    "select.A.shuffle",
                    "voice_assistant.A",
                ],
                ids
            );
            assert_eq!(vec!["A", "C", "B"], keys);
            let _ = std::fs::remove_dir_all(test_dir(name));
        }
    }
}
