// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Apple TV devices of the controller: entity states, subscriptions and commands.

use crate::config_store::{DeviceConfig, sort_list_order};
use crate::controller::{
    Controller, R2AudioChunkMsg, R2RequestMsg, R2Session, SendWsMessage, response_text,
};
use crate::device::{
    AppleTvActor, AudioChunk, Browse, Command, CommandOp, Connect, DeviceAddr, DeviceCache,
    DeviceEvent, DeviceStatus, Disconnect, Stop, UpdateConfig, VoiceAbort, VoiceStart, VoiceToken,
};
use crate::entities::{self, EntityKind, media_player};
use crate::errors::ServiceError;
use crate::logging::RemoteText;
use crate::util::{DeserializeMsgData, return_fut_err};
use actix::{AsyncContext, Context, Handler, Message, ResponseFuture, SpawnHandle, StreamHandler};
use bytestring::ByteString;
use log::{Level, debug, info, log, warn};
use serde::Serialize;
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use uc_api::EntityType;
use uc_api::intg::ws::BrowseMediaMsgData;
use uc_api::intg::{
    AssistantError, AssistantErrorCode, AssistantEvent, AvailableIntgEntity, DeviceState,
    EntityCommand,
};
use uc_api::ws::{EventCategory, WsMessage};

/// Attribute that changes with each position update.
const POSITION_UPDATED_AT: &str = "media_position_updated_at";

/// Attribute with the playback position in seconds.
const MEDIA_POSITION: &str = "media_position";

/// Attribute with the length of the item in seconds.
const MEDIA_DURATION: &str = "media_duration";

/// `entity_change` data. Borrows the attributes, so that they are not copied to serialize them.
/// Only a counted position (see [`count_on_position`]) makes a copy.
#[derive(Serialize)]
pub(super) struct EntityChangeRef<'a> {
    entity_type: EntityType,
    entity_id: &'a str,
    attributes: Cow<'a, Map<String, Value>>,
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
    /// The Remote connection that sent the `voice_start`.
    pub ws_id: Arc<str>,
    /// Session id of that Remote.
    pub session_id: u32,
    pub token: VoiceToken,
    /// The session of the same Remote and session id before. It is still active on its device
    /// if the `voice_start` fails.
    pub before: Option<VoiceToken>,
}

/// The device started a voice session: answer the `voice_start`, then send the assistant events
/// of the session to the Remote.
#[derive(Message)]
#[rtype(result = "()")]
pub(super) struct VoiceStarted {
    pub started: StartedVoiceSession,
    pub req_id: u32,
    pub events: mpsc::UnboundedReceiver<AssistantEvent>,
}

/// An assistant event of the voice session with this token. `None` when the device dropped the
/// channel of the session.
#[derive(Message)]
#[rtype(result = "()")]
pub(super) struct VoiceEvent {
    pub token: VoiceToken,
    pub event: Option<AssistantEvent>,
}

/// An active voice session. The Remote that started it gets the assistant events.
pub(super) struct VoiceSession {
    /// The Remote connection that started it.
    pub ws_id: Arc<str>,
    /// Session id of that Remote.
    pub session_id: u32,
    /// Device key.
    pub key: Arc<str>,
}

/// The longest time that a `get_entity_states` request waits for a connect, see
/// [`Controller::hold_states`].
const STATES_WAIT: Duration = Duration::from_secs(2);

/// A `get_entity_states` request that waits for a connect, see [`Controller::hold_states`].
pub(super) struct HeldStates {
    id: u64,
    ws_id: Arc<str>,
    req_id: u32,
    /// The name of the response message.
    msg: &'static str,
    /// Answers the request after [`STATES_WAIT`].
    timer: SpawnHandle,
}

/// One configured Apple TV.
pub(super) struct Device {
    pub cfg: DeviceConfig,
    pub addr: DeviceAddr,
    pub status: DeviceStatus,
    /// An awake Remote uses the device. Set by [`Controller::update_connections`].
    pub wanted: bool,
    /// The device was asked to connect, and [`DeviceEvent::Settled`] did not come yet. A held
    /// `get_entity_states` request waits for it, see [`Controller::hold_states`].
    settling: bool,
    /// Number of [`UpdateConfig`] messages sent to the actor.
    pub cfg_version: u64,
}

impl Device {
    /// A device that is not connected and not used.
    pub const fn new(cfg: DeviceConfig, addr: DeviceAddr) -> Self {
        Self {
            cfg,
            addr,
            status: DeviceStatus::Disconnected,
            wanted: false,
            settling: false,
            cfg_version: 0,
        }
    }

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
    pub(super) fn add_device(&mut self, cfg: DeviceConfig, cache: DeviceCache) {
        let key: Arc<str> = cfg.key.as_str().into();
        let addr = AppleTvActor::new(
            key.clone(),
            cfg.clone(),
            cache,
            self.device_ctx.clone(),
            self.device_events.clone(),
        )
        .start();
        // Remove first: `insert` keeps the old key, and events are matched by the key instance.
        // The new actor uses the same cache file.
        let replaced = self.stop_device(&key, false).is_some();
        self.devices.insert(key, Device::new(cfg, addr));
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
        for (token, session) in ended {
            forget_voice_id(&mut self.voice_ids, &session, token);
            let event = device_stopped_event(key, session.session_id);
            send_assistant_event(&self.sessions, &session.ws_id, session.session_id, &event);
        }
    }

    /// Take the voice session with this token out of the voice session lists.
    fn remove_voice_session(&mut self, token: VoiceToken) -> Option<VoiceSession> {
        let session = self.voice_sessions.remove(&token)?;
        forget_voice_id(&mut self.voice_ids, &session, token);
        Some(session)
    }

    /// End the voice sessions of a Remote that disconnected. Siri on the Apple TV ends at once,
    /// not at the audio timeout.
    pub(super) fn abort_voice_sessions(&mut self, ws_id: &str) {
        self.voice_ids.retain(|(id, _), _| **id != *ws_id);
        let ended = self
            .voice_sessions
            .extract_if(|_, session| *session.ws_id == *ws_id);
        for (token, session) in ended {
            if let Some(device) = self.devices.get(&session.key) {
                device.addr.do_send(VoiceAbort { token });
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
    /// Same order as [`Self::available_entities`]. A playing position with a length is counted
    /// on, see [`count_on_position`].
    pub(super) fn entity_states(&self, ws_id: &str) -> Vec<EntityChangeRef<'_>> {
        let session = self.sessions.get(ws_id);
        let now = jiff::Timestamp::now();
        let mut states: Vec<EntityChangeRef<'_>> = self
            .entities
            .iter()
            .filter(|(id, _)| {
                session.is_none_or(|s| s.subscribed_entities.is_empty() || s.wants(id))
            })
            .filter_map(|(id, attrs)| cached_change(id, attrs, now))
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

    /// Answer a `get_entity_states` request: at once, or later if it must be held, see
    /// [`Self::hold_states`]. The controller sends the answer itself, so that a later
    /// `entity_change` event cannot be sent first.
    pub(super) fn answer_states(
        &mut self,
        ws_id: Arc<str>,
        req_id: u32,
        msg: &'static str,
        ctx: &mut Context<Self>,
    ) -> Result<(), ServiceError> {
        if self.must_hold_states(&ws_id) {
            self.hold_states(ws_id, req_id, msg, ctx);
            return Ok(());
        }
        self.send_states(&ws_id, req_id, msg)
    }

    /// True if a `get_entity_states` request of the Remote must be held: the Remote waits for a
    /// device, or an older request of it is held, so that the answers keep their order.
    fn must_hold_states(&self, ws_id: &str) -> bool {
        self.waits_for_states(ws_id) || self.held_states.iter().any(|held| &*held.ws_id == ws_id)
    }

    /// True if a device that the Remote uses was asked to connect and its connect did not end
    /// yet.
    fn waits_for_states(&self, ws_id: &str) -> bool {
        self.sessions.get(ws_id).is_some_and(|session| {
            self.devices
                .iter()
                .any(|(key, device)| device.settling && session.uses(key))
        })
    }

    /// Answer `get_entity_states` with [`Self::entity_states`], and mark the states as read.
    fn send_states(&mut self, ws_id: &str, req_id: u32, msg: &str) -> Result<(), ServiceError> {
        self.mark_states_read(ws_id);
        let text = {
            let states = self.entity_states(ws_id);
            response_text(req_id, msg, &states)?
        };
        self.send_r2_response(ws_id, SendWsMessage::Text(text));
        Ok(())
    }

    /// Keep a `get_entity_states` request until each device that the Remote uses sent
    /// [`DeviceEvent::Settled`]: its connect ended, with or without a connection, and the states
    /// of the connection that the actor has at that time are in the cache. The request is also
    /// answered when [`STATES_WAIT`] is over.
    ///
    /// Only a Remote with subscriptions uses a device. A Remote that reads the states before it
    /// subscribes gets its answer at once: the device connects when it subscribes.
    ///
    /// Without this, the answer has all entities as unavailable, and one `entity_change` event
    /// per entity follows right after it. The Remote can lose these events while it is busy, for
    /// example after a driver update: the entities then stay unavailable.
    ///
    /// While its request is held, the Remote gets no `entity_change` event for a change of a
    /// device that it waits for: the answer has the states. A later request of the Remote waits
    /// behind a held one, see [`Self::must_hold_states`].
    ///
    /// The limits:
    /// - A `Settled` of an older connect can end a hold early: the answer then has the states
    ///   from before the connect, and the changes follow as events.
    /// - A connect that the actor starts by itself, for example a new try after a failed one, is
    ///   not waited for.
    /// - A connect that takes longer than [`STATES_WAIT`], for example while the network is not
    ///   ready, is not waited for: the timer answers.
    /// - [`Device::settling`] can be cleared without `Settled`: no awake Remote uses the device
    ///   after a standby, a `disconnect`, an unsubscribe or the end of a Remote connection, or
    ///   the device was removed. This answers no request: the timers do. A Remote that stops
    ///   using a device during a hold, while another awake Remote still uses it, is answered at
    ///   the next `Settled` of a device that is waited for, or at a timer.
    /// - A device with a new actor is waited for only after its own `Connect`.
    /// - The timer of one Remote clears `settling` of each device that this Remote uses. The
    ///   held requests of other Remotes that wait only for these devices are answered too.
    /// - `Settled` comes after a connect with Companion only, before MRP has connected: the MRP
    ///   states follow as events.
    /// - `Settled` comes before the answers of the state reads that a connect starts (power,
    ///   apps, accounts, first now playing and volume): these states follow as events.
    /// - A wake-up (`exit_standby`, `connect`, or a request in standby) or `subscribe_events`
    ///   during a hold can send states as events before the held answer.
    /// - A held answer that cannot be built is only logged, and the Remote gets no answer. A
    ///   request that is not held gets the error.
    fn hold_states(
        &mut self,
        ws_id: Arc<str>,
        req_id: u32,
        msg: &'static str,
        ctx: &mut Context<Self>,
    ) {
        self.last_held = self.last_held.wrapping_add(1);
        let id = self.last_held;
        let timer = ctx.run_later(STATES_WAIT, move |act, ctx| {
            act.states_wait_over(id, ctx);
        });
        debug!("[{ws_id}] get_entity_states waits for the Apple TV");
        self.held_states.push(HeldStates {
            id,
            ws_id,
            req_id,
            msg,
            timer,
        });
    }

    /// Answer the held `get_entity_states` requests of the Remotes that do not wait for a device
    /// any more, oldest first.
    fn release_states(&mut self, ctx: &mut Context<Self>) {
        let mut i = 0;
        while i < self.held_states.len() {
            if self.waits_for_states(&self.held_states[i].ws_id) {
                i += 1;
                continue;
            }
            // `remove` keeps the order of the other requests.
            let held = self.held_states.remove(i);
            ctx.cancel_future(held.timer);
            self.answer_held(&held);
        }
    }

    /// The wait of the held request `id` is over: the devices that its Remote uses are not
    /// waited for any more, and the request is answered.
    fn states_wait_over(&mut self, id: u64, ctx: &mut Context<Self>) {
        let Some(held) = self.held_states.iter().find(|held| held.id == id) else {
            return;
        };
        debug!("[{}] get_entity_states waited long enough", held.ws_id);
        if let Some(session) = self.sessions.get(&*held.ws_id) {
            for (key, device) in &mut self.devices {
                if device.settling && session.uses(key) {
                    device.settling = false;
                }
            }
        }
        self.release_states(ctx);
    }

    /// Answer a held request. An answer that cannot be built is only logged.
    fn answer_held(&mut self, held: &HeldStates) {
        // The Remote is gone.
        if !self.sessions.contains_key(&*held.ws_id) {
            return;
        }
        if let Err(e) = self.send_states(&held.ws_id, held.req_id, held.msg) {
            warn!("[{}] get_entity_states not answered: {e}", held.ws_id);
        }
    }

    /// Forget the held `get_entity_states` requests of a Remote that is gone.
    pub(super) fn drop_held_states(&mut self, ws_id: &str, ctx: &mut Context<Self>) {
        self.held_states.retain(|held| {
            let keep = &*held.ws_id != ws_id;
            if !keep {
                ctx.cancel_future(held.timer);
            }
            keep
        });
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

    /// Send the current state of each entity in `ids`, in the order of [`Self::send_order`]. A
    /// playing position with a length is counted on, see [`count_on_position`].
    fn send_entities(&self, ws_id: &str, ids: &[String]) {
        if ids.is_empty() {
            return;
        }
        let now = jiff::Timestamp::now();
        let mut changes: Vec<EntityChangeRef<'_>> = ids
            .iter()
            .filter_map(|id| self.entities.get_key_value(id))
            .filter_map(|(id, attrs)| cached_change(id, attrs, now))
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
            if !want {
                device.settling = false;
            }
            match message {
                Some(true) => {
                    device.addr.do_send(Connect);
                    // A connected device starts no connect, so no `Settled` follows.
                    if device.status != DeviceStatus::Connected {
                        device.settling = true;
                    }
                }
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
                RemoteText(&command.entity_id)
            )));
        }
        // Invalid parameters, an unknown command and `stop_send` are answered here.
        let op = match entities::command::parse(kind, &command.cmd_id, command.params.as_ref()) {
            Ok(op) => op,
            Err(e) => return_fut_err!(e),
        };
        if let CommandOp::VoiceStart { session_id } = op {
            return self.voice_start(&addr, command.entity_id, ws_id, req_id, session_id, ctx);
        }
        // `send` queues the command at once: the channel of the device has no limit.
        let request = addr.send(Command {
            kind,
            cmd_id: command.cmd_id,
            op,
        });
        let entity_id = command.entity_id;
        Box::pin(async move {
            let result = request
                .await
                .unwrap_or_else(|e| Err(ServiceError::from_device_stopped(e)));
            if let Err(e) = result {
                return command_answer(req_id, &entity_id, false, e);
            }
            // The device answers before the command runs. Errors after this reply are only
            // logged.
            Ok(Some(command_sent(req_id)))
        })
    }

    /// Start a voice session with `session_id` of Remote `ws_id` on the device at `addr`, for
    /// request `req_id`. The controller sends the answer itself with [`VoiceStarted`], so the
    /// answer comes before the assistant events of the session. One exception: the error event
    /// of `end_voice_sessions`, when the device is stopped before the controller gets the
    /// answer.
    fn voice_start(
        &mut self,
        addr: &DeviceAddr,
        entity_id: String,
        ws_id: Arc<str>,
        req_id: u32,
        session_id: u32,
        ctx: &Context<Self>,
    ) -> ResponseFuture<Result<Option<SendWsMessage>, ServiceError>> {
        let Some(started) = self.voice_session(&entity_id, ws_id, session_id) else {
            return_fut_err!(ServiceError::NotFound(format!(
                "Unknown entity: {}",
                RemoteText(&entity_id)
            )));
        };
        let (events, rx) = mpsc::unbounded_channel();
        // Queued now, so the start reaches the device before the audio that follows it.
        let request = addr.send(VoiceStart {
            token: started.token,
            session_id,
            events,
        });
        let controller = ctx.address();
        Box::pin(async move {
            let result = request
                .await
                .unwrap_or_else(|e| Err(ServiceError::from_device_stopped(e)));
            if let Err(e) = result {
                controller.do_send(EndVoiceSession(started));
                return command_answer(req_id, &entity_id, true, e);
            }
            controller.do_send(VoiceStarted {
                started,
                req_id,
                events: rx,
            });
            Ok(None)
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
                .map_err(ServiceError::from_device_stopped)??;
            Ok(Some(WsMessage::response(req_id, resp_msg, result).into()))
        })
    }

    fn device_for(&self, entity_id: &str) -> Result<(DeviceAddr, EntityKind), ServiceError> {
        let (key, kind) = EntityKind::parse(entity_id).ok_or_else(|| {
            ServiceError::NotFound(format!("Unknown entity: {}", RemoteText(entity_id)))
        })?;
        let device = self.devices.get(key).ok_or_else(|| {
            ServiceError::NotFound(format!("Unknown entity: {}", RemoteText(entity_id)))
        })?;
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
        let Some(device) = self.devices.get(key) else {
            return;
        };
        let waited_for = device.settling;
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
            // After this, `attrs` holds only the attributes to send.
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
                    if let Some(cache) = cache {
                        add_cached_state(kind, cache, &mut attrs);
                    }
                    self.send_changes(kind, &entity_id, &attrs, waited_for);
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
    ///
    /// `waited_for`: the device of the entity is waited for, see [`Device::settling`]. A Remote
    /// with a held `get_entity_states` request then gets no event: its answer has the state.
    fn send_changes(
        &self,
        kind: EntityKind,
        entity_id: &str,
        attrs: &Map<String, Value>,
        waited_for: bool,
    ) {
        let held = &self.held_states;
        let mut targets = self
            .sessions
            .iter()
            .filter(|(ws_id, s)| {
                !s.standby
                    && s.wants(entity_id)
                    && !(waited_for && held.iter().any(|held| held.ws_id == **ws_id))
            })
            .peekable();
        if targets.peek().is_none() {
            return;
        }
        let Some(text) = entity_change_text(EntityChangeRef {
            entity_type: kind.entity_type(),
            entity_id,
            attributes: Cow::Borrowed(attrs),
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

/// Keep in `attrs` only the attributes to send: the ones that differ from the cache, and a
/// position that gives the Remote something new, see [`same_position`]. Returns whether
/// attributes are left. The caller stores `attrs` in the cache.
///
/// A position that is sent without a time gets the time of now. Without a position, the time is
/// taken out: the Remote keeps the position and time that it has.
fn diff(cache: &Map<String, Value>, attrs: &mut Map<String, Value>) -> bool {
    let position = attrs.contains_key(MEDIA_POSITION) && !same_position(cache, attrs);
    attrs.retain(|name, value| {
        if name == POSITION_UPDATED_AT {
            if position && value.is_null() {
                *value = media_player::position_timestamp().into();
            }
            return position;
        }
        if name == MEDIA_POSITION {
            return position;
        }
        cache.get(name) != Some(value)
    });
    !attrs.is_empty()
}

/// Largest difference of two starts (time minus position) that counts as the same start. The
/// time of the actor comes from floating point math, see `media_player::position_pair`, so the
/// same start could differ by some microseconds. 1 ms is far above that and far below the whole
/// seconds that the Remote shows.
const SAME_START_TOLERANCE: jiff::SignedDuration = jiff::SignedDuration::from_millis(1);

/// True if the position in `attrs` gives the Remote nothing new against the cache. The cache has
/// the pair of the actor. Each Remote has the cached pair, or a counted pair with the same start,
/// see [`count_on_position`]. The position is not new if the position and the time are those of
/// the cache, or if there is a cached state, the state and the length are the same as in the
/// cache or left out, and:
/// - while `PLAYING` with a length (counted on), with a time: the position starts at the same
///   time as the cached one (time minus position is the same, see [`same_start`]). The Remote
///   counts on to the same values.
/// - while not counted on (a cached state that is not `PLAYING`, or a length of 0 or no length),
///   with or without a time: the position is the cached position. A new time changes nothing.
/// - while `PLAYING` with a length of 0 or no length, with a time: also a position that starts at
///   the same time as the cached one, as the Apple TV can send new values with the same start for
///   live content.
///
/// Any other position without a time gets the time of now.
fn same_position(cache: &Map<String, Value>, attrs: &Map<String, Value>) -> bool {
    let (Some(time), Some(position)) = (attrs.get(POSITION_UPDATED_AT), attrs.get(MEDIA_POSITION))
    else {
        return false;
    };
    let (Some(cached_time), Some(cached_position)) =
        (cache.get(POSITION_UPDATED_AT), cache.get(MEDIA_POSITION))
    else {
        return false;
    };
    if time.is_string() && time == cached_time && position == cached_position {
        return true;
    }
    let same = |name| {
        attrs
            .get(name)
            .is_none_or(|value| cache.get(name) == Some(value))
    };
    if !same("state") || !same(MEDIA_DURATION) {
        return false;
    }
    let (Some(position), Some(cached_position)) = (position.as_u64(), cached_position.as_u64())
    else {
        return false;
    };
    let Some(state) = cache.get("state").and_then(Value::as_str) else {
        return false;
    };
    let playing = state == "PLAYING";
    // The length of `attrs` is the cached one, or left out.
    let counting = playing
        && cache
            .get(MEDIA_DURATION)
            .and_then(Value::as_u64)
            .is_some_and(|length| length > 0);
    let starts_same = |time: &str| {
        cached_time
            .as_str()
            .is_some_and(|cached_time| same_start(time, position, cached_time, cached_position))
    };
    match time {
        Value::String(time) if counting => starts_same(time),
        Value::String(time) => position == cached_position || (playing && starts_same(time)),
        Value::Null => !counting && position == cached_position,
        _ => false,
    }
}

/// True if the pairs (`time`, `position`) and (`cached_time`, `cached_position`) start at the
/// same time: the times differ by the difference of the positions in seconds, at most
/// [`SAME_START_TOLERANCE`] more or less.
fn same_start(time: &str, position: u64, cached_time: &str, cached_position: u64) -> bool {
    let (Ok(time), Ok(cached_time)) = (
        time.parse::<jiff::Timestamp>(),
        cached_time.parse::<jiff::Timestamp>(),
    ) else {
        return false;
    };
    let (Ok(secs), Ok(cached_secs)) = (i64::try_from(position), i64::try_from(cached_position))
    else {
        return false;
    };
    let Some(moved) = secs.checked_sub(cached_secs) else {
        return false;
    };
    time.duration_since(cached_time)
        .checked_sub(jiff::SignedDuration::from_secs(moved))
        .is_some_and(|offset| (-SAME_START_TOLERANCE..=SAME_START_TOLERANCE).contains(&offset))
}

/// The cached attributes of a playing media player with a length, with the position counted on to
/// `now`, in whole seconds, for a send of the cache. After a wake-up the Remote does not count on
/// from an old time: it shows the old position. The position grows by the whole seconds from
/// `media_position_updated_at` to `now`, and the time by the same seconds, so the time stays in
/// the last second. The position stops at the length (`media_duration`), with the time at which
/// it reached the length.
///
/// Only the copy that is sent has the counted pair: the cache keeps the pair of the actor. Both
/// pairs have the same start, see [`same_position`]. A Remote in standby is not marked as missed
/// for a count.
///
/// The cached attributes are returned without a copy when the state is not `PLAYING`, the
/// position is not a whole number of 0 or more, the length is 0 or not there, the time is not a
/// valid text, the time is not at least 1 s before `now`, or the position is at or after the
/// length.
fn count_on_position(
    attrs: &Map<String, Value>,
    now: jiff::Timestamp,
) -> Cow<'_, Map<String, Value>> {
    match counted_pair(attrs, now) {
        Some((position, time)) => {
            let mut counted = attrs.clone();
            // Both attributes are there: `counted_pair` read them.
            if let Some(value) = counted.get_mut(MEDIA_POSITION) {
                *value = position.into();
            }
            if let Some(value) = counted.get_mut(POSITION_UPDATED_AT) {
                *value = media_player::position_text(time).into();
            }
            Cow::Owned(counted)
        }
        None => Cow::Borrowed(attrs),
    }
}

/// The counted position and time of [`count_on_position`], or `None` if nothing is counted.
fn counted_pair(
    attrs: &Map<String, Value>,
    now: jiff::Timestamp,
) -> Option<(u64, jiff::Timestamp)> {
    if attrs.get("state").and_then(Value::as_str) != Some("PLAYING") {
        return None;
    }
    let position = attrs.get(MEDIA_POSITION).and_then(Value::as_u64)?;
    let duration = attrs
        .get(MEDIA_DURATION)
        .and_then(Value::as_u64)
        .filter(|&duration| duration > 0)?;
    let time = attrs
        .get(POSITION_UPDATED_AT)
        .and_then(Value::as_str)
        .and_then(|text| text.parse::<jiff::Timestamp>().ok())?;
    // `as_secs` rounds toward zero: whole seconds rounded down for a time in the past.
    let elapsed = u64::try_from(now.duration_since(time).as_secs()).ok()?;
    let step = if position.saturating_add(elapsed) >= duration {
        // Also 0 when the position is at or after the length.
        duration.saturating_sub(position)
    } else {
        elapsed
    };
    if step == 0 {
        return None;
    }
    let new_time = time
        .checked_add(jiff::SignedDuration::from_secs(i64::try_from(step).ok()?))
        .ok()?;
    Some((position.saturating_add(step), new_time))
}

/// True for a select or sensor: each `entity_change` of it has the `state`, if the cache has
/// one, see [`add_cached_state`].
const fn sends_state(kind: EntityKind) -> bool {
    matches!(kind, EntityKind::Select(_) | EntityKind::Sensor(_))
}

/// Add the `state` from the cache to the changed attributes `attrs` of a select or sensor, if
/// they have none: [`diff`] removes a `state` that did not change. Call it only for attributes
/// that are sent.
///
/// The state of a select or sensor tells only whether the device is connected. It changes
/// seldom, so a Remote that lost that one event gets the state with the next value.
fn add_cached_state(kind: EntityKind, cache: &Map<String, Value>, attrs: &mut Map<String, Value>) {
    if sends_state(kind)
        && !attrs.contains_key("state")
        && let Some(state) = cache.get("state")
    {
        attrs.insert("state".into(), state.clone());
    }
}

/// The first attributes of an entity: a position without a time gets the time of now, so that
/// the Remote has a time for the position.
fn stamp_first_position(attrs: &mut Map<String, Value>) {
    if attrs.contains_key(MEDIA_POSITION)
        && let Some(time) = attrs.get_mut(POSITION_UPDATED_AT)
        && time.is_null()
    {
        *time = media_player::position_timestamp().into();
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

/// `entity_change` data of a cached entity. A playing media player with a length has its position
/// counted on to `now`, see [`count_on_position`].
fn cached_change<'a>(
    entity_id: &'a str,
    attributes: &'a Map<String, Value>,
    now: jiff::Timestamp,
) -> Option<EntityChangeRef<'a>> {
    let (_, kind) = EntityKind::parse(entity_id)?;
    let attributes = if kind == EntityKind::MediaPlayer {
        count_on_position(attributes, now)
    } else {
        Cow::Borrowed(attributes)
    };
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

/// The answer to an entity command that failed at once. A command that the user can send again
/// is answered OK, see [`ServiceError::answers_ok`]. The device actor logs a warning with the
/// command for `NotConnected`. A `voice` command keeps its error, so the Remote ends the voice
/// session.
fn command_answer(
    req_id: u32,
    entity_id: &str,
    voice: bool,
    e: ServiceError,
) -> Result<Option<SendWsMessage>, ServiceError> {
    if voice || !e.answers_ok() {
        return Err(e);
    }
    let level = if e == ServiceError::NotConnected {
        Level::Debug
    } else {
        Level::Warn
    };
    log!(
        level,
        "command for {entity_id} not done, the answer is OK: {e}"
    );
    Ok(Some(command_sent(req_id)))
}

/// The device events of all device actors, in the order they were sent. See
/// [`Controller::device_events`].
impl StreamHandler<DeviceEvent> for Controller {
    fn handle(&mut self, msg: DeviceEvent, ctx: &mut Self::Context) {
        self.handle_device_event(msg, ctx);
    }

    /// Does not come: the controller keeps a sender.
    fn finished(&mut self, _: &mut Self::Context) {}
}

impl Controller {
    fn handle_device_event(&mut self, msg: DeviceEvent, ctx: &mut Context<Self>) {
        if let DeviceEvent::Changes { key, .. }
        | DeviceEvent::Config { key, .. }
        | DeviceEvent::Status { key, .. }
        | DeviceEvent::Settled { key } = &msg
            && !self.is_current(key)
        {
            // From a removed or replaced actor.
            return;
        }
        match msg {
            DeviceEvent::Changes { key, changes } => self.apply_changes(&key, changes),
            DeviceEvent::Settled { key } => {
                if let Some(device) = self.devices.get_mut(&*key)
                    && device.settling
                {
                    device.settling = false;
                    self.release_states(ctx);
                }
            }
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
        }
    }
}

impl Handler<R2AudioChunkMsg> for Controller {
    type Result = ();

    fn handle(&mut self, msg: R2AudioChunkMsg, _: &mut Self::Context) {
        let id = (msg.ws_id, msg.session_id);
        let target = self.voice_ids.get(&id).and_then(|token| {
            let session = self.voice_sessions.get(token)?;
            Some((*token, self.devices.get(&session.key)?))
        });
        let (ws_id, session_id) = id;
        let Some((token, device)) = target else {
            // An end marker can come again after the session has ended.
            if msg.data.is_empty() {
                debug!("[{ws_id}] End of unknown voice session {session_id}");
            } else {
                warn!("[{ws_id}] Audio for unknown voice session {session_id}");
            }
            return;
        };
        device.addr.do_send(AudioChunk {
            token,
            data: msg.data,
        });
    }
}

impl Handler<EndVoiceSession> for Controller {
    type Result = ();

    fn handle(&mut self, msg: EndVoiceSession, _: &mut Self::Context) {
        let StartedVoiceSession {
            ws_id,
            session_id,
            token,
            before,
        } = msg.0;
        self.voice_sessions.remove(&token);
        let id = (ws_id, session_id);
        // A newer `voice_start` of the same id keeps its entry.
        if self.voice_ids.get(&id).is_some_and(|t| *t != token) {
            return;
        }
        // The session before goes on, unless it ended since the `voice_start`.
        match before.filter(|b| self.voice_sessions.contains_key(b)) {
            Some(before) => {
                self.voice_ids.insert(id, before);
            }
            None => {
                self.voice_ids.remove(&id);
            }
        }
    }
}

impl Handler<VoiceStarted> for Controller {
    type Result = ();

    fn handle(&mut self, msg: VoiceStarted, ctx: &mut Self::Context) {
        let VoiceStarted {
            started,
            req_id,
            mut events,
        } = msg;
        self.send_r2_response(&started.ws_id, command_sent(req_id));
        // The session before has the id of the new session: its events must not reach the
        // Remote. On the same device the new session replaced it already, and the abort drops
        // its queued audio. On another device it would run until its audio times out.
        if let Some(before) = started.before
            && let Some(old) = self.voice_sessions.remove(&before)
            && let Some(device) = self.devices.get(&old.key)
        {
            device.addr.do_send(VoiceAbort { token: before });
        }
        // The session ended already, for example with a removed device.
        if !self.voice_sessions.contains_key(&started.token) {
            return;
        }
        let token = started.token;
        let controller = ctx.address();
        // Queued after the answer, so the events reach the Remote after it.
        actix::spawn(async move {
            while let Some(event) = events.recv().await {
                controller.do_send(VoiceEvent {
                    token,
                    event: Some(event),
                });
            }
            controller.do_send(VoiceEvent { token, event: None });
        });
    }
}

impl Handler<VoiceEvent> for Controller {
    type Result = ();

    fn handle(&mut self, msg: VoiceEvent, _: &mut Self::Context) {
        let VoiceEvent { token, event } = msg;
        let Some(event) = event else {
            // The device stopped without an end event: end the session if it is still active.
            if let Some(session) = self.remove_voice_session(token) {
                let event = device_stopped_event(&session.key, session.session_id);
                send_assistant_event(&self.sessions, &session.ws_id, session.session_id, &event);
            }
            return;
        };
        let last = matches!(
            event,
            AssistantEvent::Finished { .. } | AssistantEvent::Error { .. }
        );
        let Some(session) = self.voice_sessions.get(&token) else {
            debug!("assistant_event not sent: the voice session has ended");
            return;
        };
        send_assistant_event(&self.sessions, &session.ws_id, session.session_id, &event);
        if last {
            self.remove_voice_session(token);
        }
    }
}

impl Controller {
    /// For a `voice_start` with checked parameters: remember the device of the voice session,
    /// for the audio chunks, and the Remote that started it. Returns the entry, to undo it if the
    /// command fails, or `None` for an unknown device.
    pub(super) fn voice_session(
        &mut self,
        entity_id: &str,
        ws_id: Arc<str>,
        session_id: u32,
    ) -> Option<StartedVoiceSession> {
        let (key, _) = EntityKind::parse(entity_id)?;
        let key = self.devices.get_key_value(key)?.0.clone();
        let token = VoiceToken::next();
        let session = VoiceSession {
            ws_id: ws_id.clone(),
            session_id,
            key,
        };
        self.voice_sessions.insert(token, session);
        let before = self.voice_ids.insert((ws_id.clone(), session_id), token);
        Some(StartedVoiceSession {
            ws_id,
            session_id,
            token,
            before,
        })
    }
}

/// Remove the entry of `session` in `voice_ids` if it holds `token`.
fn forget_voice_id(
    voice_ids: &mut HashMap<(Arc<str>, u32), VoiceToken>,
    session: &VoiceSession,
    token: VoiceToken,
) {
    let id = (session.ws_id.clone(), session.session_id);
    if voice_ids.get(&id) == Some(&token) {
        voice_ids.remove(&id);
    }
}

/// The error event for a voice session of a device that was removed or got a new actor.
fn device_stopped_event(key: &str, session_id: u32) -> AssistantEvent {
    AssistantEvent::Error {
        entity_id: EntityKind::VoiceAssistant.entity_id(key),
        session_id,
        data: AssistantError {
            code: AssistantErrorCode::ServiceUnavailable,
            message: DEVICE_STOPPED.into(),
        },
    }
}

/// Send an assistant event of voice session `session_id` to Remote `ws_id`. As for the other
/// events: not sent to a Remote in standby.
fn send_assistant_event(
    sessions: &HashMap<Arc<str>, R2Session>,
    ws_id: &str,
    session_id: u32,
    event: &AssistantEvent,
) {
    let Some(session) = sessions.get(ws_id).filter(|s| !s.standby) else {
        debug!("[{ws_id}] assistant_event of voice session {session_id} not sent: no awake Remote");
        return;
    };
    if let Some(text) = event_text("assistant_event", EventCategory::Entity, event) {
        Controller::send_to_session(ws_id, session, SendWsMessage::Text(text));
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

    /// [`diff`], then store the attributes in the cache as `apply_changes` does. Returns the
    /// result of `diff` and the attributes to send.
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
    fn position_without_time_is_sent_when_equal_to_the_cache() {
        let mut cache = map(json!({ "media_position": 0, "media_duration": 200 }));
        // Without a cached state, a position without a time is sent, also when it is equal to the
        // cache.
        let (any, changed) = merge(
            &mut cache,
            json!({ "media_position": 0, POSITION_UPDATED_AT: null }),
        );
        assert!(any);
        assert!(cache[POSITION_UPDATED_AT].is_string());
        assert_eq!(vec!["media_position", POSITION_UPDATED_AT], keys(&changed));
        assert!(changed[POSITION_UPDATED_AT].is_string());
        let (any, changed) = merge(
            &mut cache,
            json!({ "media_position": 2, POSITION_UPDATED_AT: null }),
        );
        assert!(any);
        assert_eq!(vec!["media_position", POSITION_UPDATED_AT], keys(&changed));
        assert!(changed[POSITION_UPDATED_AT].is_string());
    }

    #[test]
    fn position_is_sent_with_new_state() {
        let mut cache = map(json!({ "state": "PAUSED", "media_position": 130 }));
        let (_, changed) = merge(
            &mut cache,
            json!({ "state": "PLAYING", "media_position": 130, POSITION_UPDATED_AT: null }),
        );
        assert_eq!(
            vec!["media_position", POSITION_UPDATED_AT, "state"],
            keys(&changed)
        );
        assert!(changed[POSITION_UPDATED_AT].is_string());
    }

    #[test]
    fn position_is_sent_with_new_duration_and_no_timestamp_without_position() {
        let mut cache = map(json!({ "media_duration": 100, "media_position": 130 }));
        let (_, changed) = merge(
            &mut cache,
            json!({ "media_duration": 200, "media_position": 130, POSITION_UPDATED_AT: null }),
        );
        assert_eq!(
            vec!["media_duration", "media_position", POSITION_UPDATED_AT],
            keys(&changed)
        );
        // No timestamp without a position.
        let (any, changed) = merge(
            &mut cache,
            json!({ "media_title": "Song", POSITION_UPDATED_AT: null }),
        );
        assert!(any);
        assert_eq!(vec!["media_title"], keys(&changed));
    }

    #[test]
    fn same_position_and_time_is_not_sent() {
        let time = "2026-12-11T10:00:00.250000+00:00";
        let mut cache = map(json!({ "state": "PLAYING", "media_position": 10 }));
        let pair = json!({ "media_position": 10, POSITION_UPDATED_AT: time });
        let (_, changed) = merge(&mut cache, pair.clone());
        // The time of the actor is kept.
        assert_eq!(map(pair.clone()), changed);
        let (any, changed) = merge(&mut cache, pair);
        assert!(!any, "{changed:?}");
        let (_, changed) = merge(
            &mut cache,
            json!({ "state": "PAUSED", "media_position": 10, POSITION_UPDATED_AT: time }),
        );
        assert_eq!(map(json!({ "state": "PAUSED" })), changed);
        let (_, changed) = merge(
            &mut cache,
            json!({ "media_position": 11, POSITION_UPDATED_AT: time }),
        );
        assert_eq!(vec!["media_position", POSITION_UPDATED_AT], keys(&changed));
        // Paused: the same position with a new time is not new.
        let other = "2026-12-11T10:00:01.250000+00:00";
        let (any, changed) = merge(
            &mut cache,
            json!({ "media_position": 11, POSITION_UPDATED_AT: other }),
        );
        assert!(!any, "{changed:?}");
    }

    /// The time `secs` seconds after `2026-12-11T10:00:00.250000Z`, as text.
    fn time_after(secs: f64) -> String {
        let base: jiff::Timestamp = "2026-12-11T10:00:00.250000Z".parse().expect("time");
        let offset = jiff::SignedDuration::try_from_secs_f64(secs).expect("offset");
        media_player::position_text(base.checked_add(offset).expect("time"))
    }

    /// A position without a time that is not counted on (a state that is not `PLAYING`, or
    /// `PLAYING` with a length of 0 or no length) goes out once. The same position again with the
    /// same state gets no new time. With a length, `PLAYING` gets a new time each time.
    #[test]
    fn a_position_that_is_not_counted_on_gets_no_new_time() {
        let zero = |state: &str| {
            json!({
                "state": state,
                MEDIA_POSITION: 0,
                MEDIA_DURATION: 0,
                POSITION_UPDATED_AT: null,
            })
        };
        for state in ["OFF", "STANDBY", "PAUSED", "BUFFERING", "UNAVAILABLE"] {
            let mut cache = map(json!({ "state": state }));
            let (_, first) = merge(&mut cache, zero(state));
            assert_eq!(
                vec![MEDIA_DURATION, MEDIA_POSITION, POSITION_UPDATED_AT],
                keys(&first)
            );
            let cached = cache.clone();
            for _ in 0..3 {
                assert!(!merge(&mut cache, zero(state)).0, "{state}");
                // A position change only: no state and no length.
                let only_position = json!({ MEDIA_POSITION: 0, POSITION_UPDATED_AT: null });
                assert!(!merge(&mut cache, only_position).0, "{state}");
            }
            assert_eq!(cached, cache);
        }
        // A new state or a new position goes out with a new time.
        let mut cache = map(json!({ "state": "STANDBY" }));
        merge(&mut cache, zero("STANDBY"));
        let (_, paused) = merge(&mut cache, zero("PAUSED"));
        assert_eq!(
            vec![MEDIA_POSITION, POSITION_UPDATED_AT, "state"],
            keys(&paused)
        );
        let (_, moved) = merge(
            &mut cache,
            json!({ MEDIA_POSITION: 5, POSITION_UPDATED_AT: null }),
        );
        assert_eq!(vec![MEDIA_POSITION, POSITION_UPDATED_AT], keys(&moved));
        assert!(moved[POSITION_UPDATED_AT].is_string());
        // `PLAYING` with a length of 0, as for live content: not counted on.
        merge(&mut cache, zero("PLAYING"));
        assert!(!merge(&mut cache, zero("PLAYING")).0);
        let mut no_length = zero("PLAYING");
        no_length
            .as_object_mut()
            .expect("object")
            .remove(MEDIA_DURATION);
        let mut cache_no_length = cache.clone();
        cache_no_length.remove(MEDIA_DURATION);
        assert!(!merge(&mut cache_no_length, no_length).0);
        // `PLAYING` with a length: the Remote counts on, so the position gets the time of now.
        let with_length = || {
            let mut attrs = zero("PLAYING");
            attrs[MEDIA_DURATION] = json!(300);
            attrs
        };
        merge(&mut cache, with_length());
        let (_, again) = merge(&mut cache, with_length());
        assert_eq!(vec![MEDIA_POSITION, POSITION_UPDATED_AT], keys(&again));
    }

    /// A pair with a time that is not counted on is not sent with a new time for the same
    /// position.
    #[test]
    fn a_pair_that_is_not_counted_on_is_not_sent_with_a_new_time() {
        let pair = |state: &str, position: u64, secs: f64| {
            json!({
                "state": state,
                MEDIA_POSITION: position,
                MEDIA_DURATION: 300,
                POSITION_UPDATED_AT: time_after(secs),
            })
        };
        for state in ["OFF", "STANDBY", "PAUSED", "BUFFERING", "UNAVAILABLE"] {
            let mut cache = map(json!({ "state": state }));
            merge(&mut cache, pair(state, 90, 0.0));
            let cached = cache.clone();
            assert!(!merge(&mut cache, pair(state, 90, 5.0)).0, "{state}");
            assert_eq!(cached, cache);
            // A new position goes out, also with the same start.
            let (_, changed) = merge(&mut cache, pair(state, 96, 6.0));
            assert_eq!(vec![MEDIA_POSITION, POSITION_UPDATED_AT], keys(&changed));
            // A change to `PLAYING` sends the new pair with the state.
            let (_, changed) = merge(&mut cache, pair("PLAYING", 96, 7.0));
            assert_eq!(
                vec![MEDIA_POSITION, POSITION_UPDATED_AT, "state"],
                keys(&changed)
            );
        }
        // `PLAYING` with a length of 0 or no length: the same position with a new time is not
        // sent, nor live content whose position moves on with the same start.
        for length in [Some(0), None] {
            let live = |position: u64, secs: f64| {
                let mut attrs = pair("PLAYING", position, secs);
                let fields = attrs.as_object_mut().expect("object");
                match length {
                    Some(length) => fields.insert(MEDIA_DURATION.into(), json!(length)),
                    None => fields.remove(MEDIA_DURATION),
                };
                attrs
            };
            let mut cache = map(json!({ "state": "PLAYING" }));
            merge(&mut cache, live(0, 0.0));
            let cached = cache.clone();
            assert!(!merge(&mut cache, live(0, 5.0)).0, "{length:?}");
            assert!(!merge(&mut cache, live(5, 5.0)).0, "{length:?}");
            assert_eq!(cached, cache);
            // Another start goes out.
            let (_, changed) = merge(&mut cache, live(9, 5.0));
            assert_eq!(vec![MEDIA_POSITION, POSITION_UPDATED_AT], keys(&changed));
        }
    }

    /// While playing, each pair that the actor builds from one MRP value has the time of its whole
    /// second: the start (time minus position) stays the same, up to float noise. Such a pair is
    /// not sent. A pair with another start is sent, also one that differs by more than 1 ms.
    #[test]
    fn a_playing_pair_with_the_same_start_is_not_sent() {
        let playing = |state: &str, position: u64, secs: f64| {
            json!({
                "state": state,
                MEDIA_POSITION: position,
                MEDIA_DURATION: 300,
                POSITION_UPDATED_AT: time_after(secs),
            })
        };
        let mut cache = map(json!({ "state": "PLAYING" }));
        merge(&mut cache, playing("PLAYING", 85, 0.0));
        let cached = cache.clone();
        for second in 1..=7_u32 {
            let next = playing("PLAYING", 85 + u64::from(second), f64::from(second));
            assert!(!merge(&mut cache, next).0, "{second}");
        }
        // Float noise of the actor time: up to 1 ms.
        for secs in [3.000_001, 2.999_999, 3.001, 2.999] {
            assert!(!merge(&mut cache, playing("PLAYING", 88, secs)).0, "{secs}");
        }
        // The cache keeps the first pair.
        assert_eq!(cached, cache);
        // A seek, a jump, a new item or a start that moved by more than 1 ms.
        for (position, secs) in [(95, 3.0), (90, 5.3), (3, 10.0), (88, 3.0015), (88, 2.9985)] {
            let mut cache = cached.clone();
            let (_, changed) = merge(&mut cache, playing("PLAYING", position, secs));
            assert_eq!(
                vec![MEDIA_POSITION, POSITION_UPDATED_AT],
                keys(&changed),
                "{position} {secs}"
            );
            assert_eq!(json!(position), changed[MEDIA_POSITION]);
        }
        // A new length or a new state goes out with the pair.
        let mut longer = playing("PLAYING", 90, 5.0);
        longer[MEDIA_DURATION] = json!(400);
        let (_, changed) = merge(&mut cached.clone(), longer);
        assert_eq!(
            vec![MEDIA_DURATION, MEDIA_POSITION, POSITION_UPDATED_AT],
            keys(&changed)
        );
        let (_, changed) = merge(&mut cached.clone(), playing("PAUSED", 90, 5.0));
        assert_eq!(
            vec![MEDIA_POSITION, POSITION_UPDATED_AT, "state"],
            keys(&changed)
        );
        // Not `PLAYING`: the Remote does not count on, so a new position with the same start is
        // new.
        let mut paused = cached;
        paused.insert("state".into(), json!("PAUSED"));
        let (_, changed) = merge(&mut paused, playing("PAUSED", 90, 5.0));
        assert_eq!(vec![MEDIA_POSITION, POSITION_UPDATED_AT], keys(&changed));
    }

    /// The pair that the actor sends while playing has the same start for each second of the
    /// same MRP value, so it is not sent again.
    #[test]
    fn actor_pairs_of_one_mrp_value_are_sent_once() {
        use crate::device::state::{Dirty, Snapshot};
        use crate::entities::{EntityKind, attributes};
        use ratv::mrp::PlaybackState;

        // MRP values with many digits.
        let s = Snapshot {
            connected: true,
            power: crate::device::state::Power::On,
            state: Some(PlaybackState::Playing),
            elapsed: Some(10.123_456_789),
            elapsed_timestamp: Some(818_000_000.987_654_3),
            rate: Some(1.0),
            duration: Some(3600.0),
            ..Snapshot::default()
        };
        let mut cache = map(json!({ "state": "PLAYING" }));
        let mut sends = 0;
        for tenth in 0..600_u32 {
            let now = 818_000_000.987_654_3 + f64::from(tenth) / 10.0;
            let mut attrs = Map::new();
            let dirty = if tenth == 0 {
                Dirty::PLAYBACK
            } else {
                Dirty::POSITION
            };
            attributes(&s, EntityKind::MediaPlayer, dirty, now, &mut attrs);
            if diff(&cache, &mut attrs) {
                sends += 1;
            }
            cache.extend(attrs);
        }
        assert_eq!(1, sends);
    }

    #[test]
    fn cached_playing_position_is_counted_on() {
        let now: jiff::Timestamp = "2026-12-11T10:00:05.900000Z".parse().expect("time");
        let attrs = map(json!({
            "state": "PLAYING",
            "media_position": 10,
            "media_duration": 100,
            POSITION_UPDATED_AT: "2026-12-11T10:00:00.250000+00:00",
        }));
        let counted = count_on_position(&attrs, now);
        assert_eq!(json!(15), counted["media_position"]);
        assert_eq!(
            json!("2026-12-11T10:00:05.250000+00:00"),
            counted[POSITION_UPDATED_AT]
        );
        assert!(matches!(counted, Cow::Owned(_)));

        // At most to the length, with the time at which it reached the length.
        let mut short = attrs.clone();
        short.insert("media_duration".into(), json!(12));
        let counted = count_on_position(&short, now);
        assert_eq!(json!(12), counted["media_position"]);
        assert_eq!(
            json!("2026-12-11T10:00:02.250000+00:00"),
            counted[POSITION_UPDATED_AT]
        );

        // Not counted: less than 1 s, not playing, at the length, a time after now, no time.
        let soon: jiff::Timestamp = "2026-12-11T10:00:01.200000Z".parse().expect("time");
        assert!(matches!(count_on_position(&attrs, soon), Cow::Borrowed(_)));
        let mut paused = attrs.clone();
        paused.insert("state".into(), json!("PAUSED"));
        assert!(matches!(count_on_position(&paused, now), Cow::Borrowed(_)));
        let mut at_end = attrs.clone();
        at_end.insert("media_duration".into(), json!(10));
        assert!(matches!(count_on_position(&at_end, now), Cow::Borrowed(_)));
        let early: jiff::Timestamp = "2026-12-11T09:59:00Z".parse().expect("time");
        assert!(matches!(count_on_position(&attrs, early), Cow::Borrowed(_)));
        let mut no_time = attrs.clone();
        no_time.insert(POSITION_UPDATED_AT.into(), Value::Null);
        assert!(matches!(count_on_position(&no_time, now), Cow::Borrowed(_)));
        // Live content has a length of 0 or none: the Remote does not count on.
        let mut live = attrs.clone();
        live.insert("media_duration".into(), json!(0));
        assert!(matches!(count_on_position(&live, now), Cow::Borrowed(_)));
        live.remove("media_duration");
        assert!(matches!(count_on_position(&live, now), Cow::Borrowed(_)));
    }

    /// The counted pair of a cache send has the start of the cached pair, so the next actor pair
    /// with that start is not sent.
    #[test]
    fn an_actor_pair_after_a_counted_send_is_not_sent() {
        let now: jiff::Timestamp = "2026-12-11T10:00:21.900000Z".parse().expect("time");
        let mut cache = map(json!({
            "state": "PLAYING",
            "media_position": 2,
            "media_duration": 300,
            POSITION_UPDATED_AT: time_after(0.0),
        }));
        let counted = count_on_position(&cache, now).into_owned();
        assert_eq!(json!(23), counted["media_position"]);
        assert_eq!(json!(time_after(21.0)), counted[POSITION_UPDATED_AT]);
        let pair = |position: u64, secs: f64| {
            json!({
                "media_position": position,
                POSITION_UPDATED_AT: time_after(secs),
            })
        };
        let cached = cache.clone();
        assert!(!merge(&mut cache, pair(23, 21.0)).0);
        assert!(!merge(&mut cache, pair(24, 22.0)).0);
        assert_eq!(cached, cache);
        let (_, changed) = merge(&mut cache, pair(40, 22.0));
        assert_eq!(vec!["media_position", POSITION_UPDATED_AT], keys(&changed));
    }

    #[test]
    fn cached_media_player_is_counted_on() {
        let now: jiff::Timestamp = "2026-12-11T10:00:05.900000Z".parse().expect("time");
        let attrs = map(json!({
            "state": "PLAYING",
            "media_position": 10,
            "media_duration": 100,
            POSITION_UPDATED_AT: "2026-12-11T10:00:00.250000+00:00",
        }));
        let player = cached_change("media_player.x", &attrs, now).expect("change");
        assert_eq!(json!(15), player.attributes["media_position"]);
        let remote = cached_change("remote.x", &attrs, now).expect("change");
        assert!(matches!(remote.attributes, Cow::Borrowed(_)));
    }

    #[test]
    fn first_position_gets_timestamp() {
        let mut attrs = map(json!({ "media_position": 5, POSITION_UPDATED_AT: null }));
        stamp_first_position(&mut attrs);
        assert!(attrs[POSITION_UPDATED_AT].is_string());

        let mut attrs = map(json!({ "state": "ON" }));
        stamp_first_position(&mut attrs);
        assert!(!attrs.contains_key(POSITION_UPDATED_AT));

        // The time of the actor is kept.
        let time = json!("2026-12-11T10:00:00.250000+00:00");
        let mut attrs = map(json!({ "media_position": 5, POSITION_UPDATED_AT: time }));
        stamp_first_position(&mut attrs);
        assert_eq!(time, attrs[POSITION_UPDATED_AT]);
    }

    #[test]
    fn command_answer_is_ok_for_a_command_to_send_again() {
        for e in [ServiceError::NotConnected, ServiceError::Timeout] {
            let SendWsMessage::Text(text) = command_answer(7, "media_player.x", false, e)
                .expect("ok")
                .expect("answer")
            else {
                panic!("text");
            };
            let SendWsMessage::Text(sent) = command_sent(7) else {
                panic!("text");
            };
            assert_eq!(sent, text);
        }
        // A voice command keeps the error.
        assert_eq!(
            Some(ServiceError::NotConnected),
            command_answer(7, "voice_assistant.x", true, ServiceError::NotConnected).err()
        );
        // The user must pair again, or the command is wrong.
        for e in [
            ServiceError::ServiceUnavailable("x".into()),
            ServiceError::NotFound("x".into()),
            ServiceError::BadRequest("x".into()),
            ServiceError::NotSupported("x".into()),
        ] {
            assert!(command_answer(7, "media_player.x", false, e).is_err());
        }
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
            .filter_map(|(id, attrs)| cached_change(id, attrs, jiff::Timestamp::now()))
            .collect();
        let text = response_text(3, "entity_states", &states).expect("text");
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
                attributes: Cow::Borrowed(&attrs),
            })
            .expect("text");
            cache.extend(attrs);
            text
        };
        // A cached state and length, so that the start of the pairs is compared.
        let mut cache = map(json!({ "state": "PLAYING", "media_duration": 200 }));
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

    /// The check of a pair with the same start, the most common position change while playing.
    #[test]
    fn alloc_same_start_check() {
        let cache = map(json!({
            "state": "PLAYING",
            MEDIA_POSITION: 85,
            MEDIA_DURATION: 300,
            POSITION_UPDATED_AT: time_after(0.0),
        }));
        let attrs = map(json!({ MEDIA_POSITION: 86, POSITION_UPDATED_AT: time_after(1.0) }));
        let (same, allocs) = crate::util::alloc_count::measure(|| same_position(&cache, &attrs));
        assert!(same);
        assert_eq!(0, allocs.blocks, "{allocs:?}");
    }

    /// A time that is not a valid text gives no start: the pair is sent.
    #[test]
    fn a_pair_with_a_bad_time_is_sent() {
        let pair = |position: u64, time: &str| {
            json!({
                "state": "PLAYING",
                MEDIA_POSITION: position,
                MEDIA_DURATION: 300,
                POSITION_UPDATED_AT: time,
            })
        };
        let good = time_after(1.0);
        let mut cache = map(pair(85, "bad"));
        assert!(merge(&mut cache, pair(86, &good)).0);
        assert!(merge(&mut cache, pair(87, "bad")).0);
    }

    #[test]
    fn entity_change_text_has_only_the_changes() {
        let cache = map(json!({ "state": "ON", "media_title": "Old" }));
        let mut attrs = map(json!({ "state": "ON", "media_title": "Song" }));
        assert!(diff(&cache, &mut attrs));
        let text = entity_change_text(EntityChangeRef {
            entity_type: EntityType::MediaPlayer,
            entity_id: "media_player.x",
            attributes: Cow::Borrowed(&attrs),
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

    #[test]
    fn a_select_or_sensor_sends_its_state_with_each_change() {
        let cache = map(json!({ "state": "ON", "current_option": "a", "options": ["a", "b"] }));
        // The attributes that are sent, as `apply_changes` builds them.
        let sent = |kind, attrs: Value| {
            let mut attrs = map(attrs);
            let any = diff(&cache, &mut attrs);
            if any {
                add_cached_state(kind, &cache, &mut attrs);
            }
            (any, attrs)
        };
        for id in ["select.A.app", "sensor.A.app"] {
            let (_, kind) = EntityKind::parse(id).expect("id");
            // A state that did not change, with another change: the state of the cache is sent.
            let (any, changed) = sent(
                kind,
                json!({ "state": "ON", "current_option": "b", "options": ["a", "b"] }),
            );
            assert!(any, "{id}");
            assert_eq!(
                map(json!({ "state": "ON", "current_option": "b" })),
                changed,
                "{id}"
            );
            let (any, same) = sent(
                kind,
                json!({ "state": "ON", "current_option": "a", "options": ["a", "b"] }),
            );
            assert!(!any, "{id}");
            assert!(same.is_empty(), "{id}: {same:?}");
            // A changed state is sent as it is.
            let (any, state) = sent(
                kind,
                json!({ "state": "UNAVAILABLE", "current_option": "a" }),
            );
            assert!(any, "{id}");
            assert_eq!(map(json!({ "state": "UNAVAILABLE" })), state, "{id}");
            // A change without a state gets the state of the cache.
            let (any, changed) = sent(kind, json!({ "current_option": "b" }));
            assert!(any, "{id}");
            assert_eq!(
                map(json!({ "state": "ON", "current_option": "b" })),
                changed,
                "{id}"
            );
            // Nothing changed: nothing is sent.
            let (any, same) = sent(kind, json!({ "current_option": "a" }));
            assert!(!any, "{id}");
            assert!(same.is_empty(), "{id}: {same:?}");
            // A cache without a state: none is added.
            let no_state = map(json!({ "current_option": "a" }));
            let mut attrs = map(json!({ "current_option": "b" }));
            assert!(diff(&no_state, &mut attrs), "{id}");
            add_cached_state(kind, &no_state, &mut attrs);
            assert_eq!(map(json!({ "current_option": "b" })), attrs, "{id}");
        }
        // The other entities send only what changed.
        for id in ["media_player.A", "remote.A", "voice_assistant.A"] {
            let (_, kind) = EntityKind::parse(id).expect("id");
            let (any, changed) = sent(kind, json!({ "state": "ON", "current_option": "b" }));
            assert!(any, "{id}");
            assert_eq!(vec!["current_option"], keys(&changed), "{id}");
            let (any, changed) = sent(kind, json!({ "current_option": "b" }));
            assert!(any, "{id}");
            assert_eq!(vec!["current_option"], keys(&changed), "{id}");
        }
    }

    mod hold {
        use super::map;
        use crate::config_store::DeviceConfig;
        use crate::config_store::tests::device;
        use crate::controller::devices::{Device, POSITION_UPDATED_AT, STATES_WAIT, Trigger};
        use crate::controller::test_util::{TestRemote, new_controller, test_dir};
        use crate::controller::{
            Controller, R2EventMsg, R2RequestMsg, R2Session, R2SessionDisconnect,
        };
        use crate::device::{DeviceAddr, DeviceCache, DeviceEvent, DeviceStatus};
        use crate::entities::EntityKind;
        use actix::{Actor, Context, Handler};
        use serde_json::{Value, json};
        use std::sync::Arc;
        use std::time::Duration;
        use uc_api::intg::ws::{R2Event, R2Request};

        const PLAYER: &str = "media_player.A";
        const SELECT: &str = "select.A.app";
        const SELECT_B: &str = "select.B.app";

        /// A device without a running actor, so that nothing connects to the network.
        fn add_idle_device(controller: &mut Controller, key: &str) {
            let cfg = DeviceConfig {
                key: key.into(),
                ..device()
            };
            let addr = DeviceAddr::closed();
            controller
                .devices
                .insert(key.into(), Device::new(cfg, addr));
        }

        /// A Remote that subscribed `ids`, with the cached state `UNAVAILABLE` for each of them.
        fn subscribed_remote(controller: &mut Controller, ws_id: &str, ids: &[&str]) -> TestRemote {
            let remote = TestRemote::start();
            let session = R2Session::new(remote.recipient());
            controller.sessions.insert(ws_id.into(), session);
            for id in ids {
                controller
                    .entities
                    .insert((*id).into(), map(json!({ "state": "UNAVAILABLE" })));
            }
            controller.subscribe(ws_id, Some(ids.iter().map(|id| (*id).into()).collect()));
            remote
        }

        /// The key instance of the device `key`: events are matched by it.
        fn device_key(controller: &Controller, key: &str) -> Arc<str> {
            let (key, _) = controller.devices.get_key_value(key).expect("device");
            Arc::clone(key)
        }

        fn status(controller: &Controller, status: DeviceStatus) -> DeviceEvent {
            DeviceEvent::Status {
                key: device_key(controller, "A"),
                status,
            }
        }

        /// The end of a connect of device "A".
        fn settled(controller: &Controller) -> DeviceEvent {
            settled_of(controller, "A")
        }

        /// The end of a connect of the device `key`.
        fn settled_of(controller: &Controller, key: &str) -> DeviceEvent {
            DeviceEvent::Settled {
                key: device_key(controller, key),
            }
        }

        /// The attributes `attrs` for each of `ids`, as the actor sends them.
        fn states(controller: &Controller, ids: &[&str], attrs: &Value) -> DeviceEvent {
            let (key, _) = EntityKind::parse(ids[0]).expect("id");
            DeviceEvent::Changes {
                key: device_key(controller, key),
                changes: ids
                    .iter()
                    .map(|id| (EntityKind::parse(id).expect("id").1, map(attrs.clone())))
                    .collect(),
            }
        }

        /// The messages that the Remote got so far.
        async fn got(remote: &TestRemote) -> Vec<Value> {
            remote.flush().await;
            remote.lock().expect("lock").clone()
        }

        fn settling(controller: &Controller, key: &str) -> bool {
            controller.devices[key].settling
        }

        /// While playing with a length, the Remote counts the position on, so it also needs a
        /// position without a time that is equal to the cached one.
        #[actix::test]
        async fn a_counted_position_without_a_time_is_sent_again() {
            let mut controller = new_controller("position-counted");
            let mut ctx = Context::new();
            add_idle_device(&mut controller, "A");
            let remote = subscribed_remote(&mut controller, "a", &[PLAYER]);
            let attrs = json!({
                "state": "PLAYING",
                "media_position": 0,
                "media_duration": 300,
                POSITION_UPDATED_AT: null,
            });
            for _ in 0..2 {
                let event = states(&controller, &[PLAYER], &attrs);
                controller.handle_device_event(event, &mut ctx);
            }
            let got = got(&remote).await;
            assert_eq!(2, got.len(), "{got:?}");
            for event in &got {
                assert_eq!("entity_change", event["msg"]);
                let attrs = &event["msg_data"]["attributes"];
                assert_eq!(json!(0), attrs["media_position"]);
                assert!(attrs[POSITION_UPDATED_AT].is_string(), "{attrs:?}");
            }
        }

        /// A power change comes between the status and the connection states: the request waits
        /// for `Settled`, and the answer has all states.
        #[actix::test]
        async fn an_entity_states_request_waits_for_the_end_of_the_connect() {
            let mut controller = new_controller("hold-connect");
            let mut ctx = Context::new();
            add_idle_device(&mut controller, "A");
            let ids = [PLAYER, SELECT];
            let remote = subscribed_remote(&mut controller, "a", &ids);
            assert!(controller.waits_for_states("a"));
            assert!(controller.must_hold_states("a"));
            controller.hold_states("a".into(), 7, "entity_states", &mut ctx);

            let event = status(&controller, DeviceStatus::Connecting);
            controller.handle_device_event(event, &mut ctx);
            let event = status(&controller, DeviceStatus::Connected);
            controller.handle_device_event(event, &mut ctx);
            let event = states(&controller, &ids[..1], &json!({ "state": "ON" }));
            controller.handle_device_event(event, &mut ctx);
            assert!(
                controller.waits_for_states("a"),
                "not the end of the connect"
            );
            assert_eq!(1, controller.held_states.len());
            let event = states(&controller, &ids[1..], &json!({ "state": "ON" }));
            controller.handle_device_event(event, &mut ctx);
            assert_eq!(1, controller.held_states.len());
            assert!(!controller.sessions["a"].states_read, "not answered");
            assert_eq!(Vec::<Value>::new(), got(&remote).await, "no event");
            let event = settled(&controller);
            controller.handle_device_event(event, &mut ctx);
            assert!(!controller.waits_for_states("a"));
            assert!(controller.held_states.is_empty());
            assert!(controller.sessions["a"].states_read);

            // The answer has the new states, and no event came for them.
            let event = states(&controller, &ids[..1], &json!({ "state": "PLAYING" }));
            controller.handle_device_event(event, &mut ctx);
            let got = got(&remote).await;
            assert_eq!(2, got.len(), "{got:?}");
            assert_eq!(json!(7), got[0]["req_id"]);
            assert_eq!("entity_states", got[0]["msg"]);
            let answer = got[0]["msg_data"].as_array().expect("list");
            assert_eq!(2, answer.len());
            assert!(answer.iter().all(|e| e["attributes"]["state"] == "ON"));
            assert_eq!("entity_change", got[1]["msg"]);
            assert_eq!("PLAYING", got[1]["msg_data"]["attributes"]["state"]);
            // The next request is answered at once.
            assert!(!controller.must_hold_states("a"));
        }

        #[actix::test]
        async fn a_held_entity_states_request_is_answered_when_the_connect_fails() {
            let mut controller = new_controller("hold-connect-fails");
            let mut ctx = Context::new();
            add_idle_device(&mut controller, "A");
            let remote = subscribed_remote(&mut controller, "a", &[SELECT]);
            controller.hold_states("a".into(), 7, "entity_states", &mut ctx);
            let event = status(&controller, DeviceStatus::Connecting);
            controller.handle_device_event(event, &mut ctx);
            let event = status(&controller, DeviceStatus::Disconnected);
            controller.handle_device_event(event, &mut ctx);
            assert_eq!(
                1,
                controller.held_states.len(),
                "not the end of the connect"
            );
            assert_eq!(Vec::<Value>::new(), got(&remote).await);
            let event = settled(&controller);
            controller.handle_device_event(event, &mut ctx);
            assert!(controller.held_states.is_empty());
            let got = got(&remote).await;
            assert_eq!(1, got.len(), "{got:?}");
            let state = &got[0]["msg_data"][0]["attributes"]["state"];
            assert_eq!("UNAVAILABLE", state);
        }

        /// A device with a pairing error sends `Disconnected` before it connects.
        #[actix::test]
        async fn a_connect_after_a_pairing_error_is_waited_for() {
            let mut controller = new_controller("hold-auth-error");
            let mut ctx = Context::new();
            add_idle_device(&mut controller, "A");
            controller.devices.get_mut("A").expect("A").status = DeviceStatus::AuthError;
            let ids = [SELECT];
            let remote = subscribed_remote(&mut controller, "a", &ids);
            controller.hold_states("a".into(), 7, "entity_states", &mut ctx);
            for step in [
                DeviceStatus::Disconnected,
                DeviceStatus::Connecting,
                DeviceStatus::Connected,
            ] {
                let event = status(&controller, step);
                controller.handle_device_event(event, &mut ctx);
                assert_eq!(1, controller.held_states.len(), "{step:?}");
            }
            let event = states(&controller, &ids, &json!({ "state": "ON" }));
            controller.handle_device_event(event, &mut ctx);
            assert_eq!(1, controller.held_states.len());
            assert_eq!(Vec::<Value>::new(), got(&remote).await);
            let event = settled(&controller);
            controller.handle_device_event(event, &mut ctx);
            let got = got(&remote).await;
            assert_eq!(1, got.len(), "{got:?}");
            assert_eq!("ON", got[0]["msg_data"][0]["attributes"]["state"]);
        }

        /// The request path holds the request, and the timer answers it after `STATES_WAIT`.
        #[actix::test]
        async fn the_timer_answers_a_held_entity_states_request() {
            tokio::time::pause();
            let mut controller = new_controller("hold-timer");
            add_idle_device(&mut controller, "A");
            let remote = subscribed_remote(&mut controller, "a", &[SELECT]);
            let controller = controller.start();
            let request = R2RequestMsg {
                ws_id: "a".into(),
                req_id: 7,
                request: R2Request::GetEntityStates,
                msg_data: None,
            };
            let answer = controller.send(request).await.expect("send").expect("ok");
            assert!(answer.is_none(), "the controller sends the answer");
            assert_eq!(Vec::<Value>::new(), got(&remote).await, "held");
            // Part of the time check: just before the end of `STATES_WAIT`.
            tokio::time::sleep(STATES_WAIT.saturating_sub(Duration::from_millis(10))).await;
            assert_eq!(Vec::<Value>::new(), got(&remote).await, "still held");
            // Part of the time check: just after the end of `STATES_WAIT`.
            tokio::time::sleep(Duration::from_millis(20)).await;
            let got = got(&remote).await;
            assert_eq!(1, got.len(), "{got:?}");
            assert_eq!(json!(7), got[0]["req_id"]);
            assert_eq!("entity_states", got[0]["msg"]);
        }

        /// Two Remotes wait for the same device: the timer of the first one answers both.
        #[actix::test]
        async fn the_timer_of_one_remote_answers_the_others_of_its_devices() {
            let mut controller = new_controller("hold-timer-two");
            let mut ctx = Context::new();
            add_idle_device(&mut controller, "A");
            let remote = subscribed_remote(&mut controller, "a", &[SELECT]);
            let other = subscribed_remote(&mut controller, "b", &[SELECT]);
            controller.hold_states("a".into(), 7, "entity_states", &mut ctx);
            controller.hold_states("b".into(), 8, "entity_states", &mut ctx);
            let first = controller.held_states[0].id;
            controller.states_wait_over(first, &mut ctx);
            assert!(controller.held_states.is_empty());
            assert!(!settling(&controller, "A"));
            for (remote, req_id) in [(&remote, 7), (&other, 8)] {
                let got = got(remote).await;
                assert_eq!(1, got.len(), "{got:?}");
                assert_eq!(json!(req_id), got[0]["req_id"]);
            }
        }

        /// A change that the held Remote did not get as an event is in the answer of the timer.
        #[actix::test]
        async fn the_answer_after_the_wait_has_the_changes_of_the_wait() {
            let mut controller = new_controller("hold-muted");
            let mut ctx = Context::new();
            add_idle_device(&mut controller, "A");
            let ids = [SELECT];
            let remote = subscribed_remote(&mut controller, "a", &ids);
            controller.hold_states("a".into(), 7, "entity_states", &mut ctx);
            let event = states(&controller, &ids, &json!({ "state": "ON" }));
            controller.handle_device_event(event, &mut ctx);
            assert_eq!(Vec::<Value>::new(), got(&remote).await, "no event");
            let id = controller.held_states[0].id;
            controller.states_wait_over(id, &mut ctx);
            let got = got(&remote).await;
            assert_eq!(1, got.len(), "{got:?}");
            assert_eq!(json!(7), got[0]["req_id"]);
            assert_eq!("ON", got[0]["msg_data"][0]["attributes"]["state"]);
        }

        #[actix::test]
        async fn a_held_entity_states_request_is_answered_after_the_wait() {
            let mut controller = new_controller("hold-wait-over");
            let mut ctx = Context::new();
            add_idle_device(&mut controller, "A");
            add_idle_device(&mut controller, "B");
            let remote = subscribed_remote(&mut controller, "a", &[SELECT]);
            // A device that this Remote does not use.
            controller.devices.get_mut("B").expect("B").settling = true;
            controller.hold_states("a".into(), 7, "entity_states", &mut ctx);
            controller.hold_states("a".into(), 8, "entity_states", &mut ctx);
            let first = controller.held_states[0].id;
            controller.states_wait_over(first, &mut ctx);
            // Both requests of the Remote are answered, oldest first.
            assert!(controller.held_states.is_empty());
            assert!(!controller.waits_for_states("a"));
            assert!(settling(&controller, "B"));
            let got = got(&remote).await;
            assert_eq!(2, got.len(), "{got:?}");
            assert_eq!(
                vec![json!(7), json!(8)],
                [&got[0], &got[1]].map(|m| m["req_id"].clone())
            );
            // An old timer does nothing.
            controller.states_wait_over(first, &mut ctx);
        }

        /// The device is not used any more, so no `Settled` answers the request. The timer
        /// does, and the answer is sent to the Remote in standby.
        #[actix::test]
        async fn standby_leaves_a_held_request_to_the_timer() {
            let mut controller = new_controller("hold-standby");
            let mut ctx = Context::new();
            add_idle_device(&mut controller, "A");
            let remote = subscribed_remote(&mut controller, "a", &[SELECT]);
            controller.hold_states("a".into(), 7, "entity_states", &mut ctx);
            let standby = R2EventMsg {
                ws_id: "a".into(),
                event: R2Event::EnterStandby,
            };
            controller.handle(standby, &mut ctx);
            assert!(!settling(&controller, "A"));
            assert_eq!(1, controller.held_states.len());
            let event = settled(&controller);
            controller.handle_device_event(event, &mut ctx);
            assert_eq!(1, controller.held_states.len(), "only the timer answers");
            assert_eq!(Vec::<Value>::new(), got(&remote).await);
            let id = controller.held_states[0].id;
            controller.states_wait_over(id, &mut ctx);
            assert!(controller.held_states.is_empty());
            assert!(controller.sessions["a"].standby);
            let got = got(&remote).await;
            assert_eq!(1, got.len(), "{got:?}");
            assert_eq!(json!(7), got[0]["req_id"]);
        }

        #[actix::test]
        async fn the_held_requests_of_a_remote_that_is_gone_are_dropped() {
            let mut controller = new_controller("hold-remote-gone");
            let mut ctx = Context::new();
            add_idle_device(&mut controller, "A");
            let remote = subscribed_remote(&mut controller, "a", &[SELECT]);
            let other = subscribed_remote(&mut controller, "b", &[SELECT]);
            controller.hold_states("a".into(), 7, "entity_states", &mut ctx);
            controller.hold_states("b".into(), 8, "entity_states", &mut ctx);
            controller.handle(R2SessionDisconnect { id: "a".into() }, &mut ctx);
            let held: Vec<u32> = controller.held_states.iter().map(|h| h.req_id).collect();
            assert_eq!(vec![8], held);
            assert!(settling(&controller, "A"), "the other Remote uses it");
            controller.handle(R2SessionDisconnect { id: "b".into() }, &mut ctx);
            assert!(controller.held_states.is_empty());
            // A device that no Remote uses is not waited for.
            assert!(!settling(&controller, "A"));
            assert_eq!(Vec::<Value>::new(), got(&remote).await, "no answer");
            assert_eq!(Vec::<Value>::new(), got(&other).await, "no answer");
        }

        #[actix::test]
        async fn a_connected_device_is_not_waited_for() {
            let mut controller = new_controller("hold-connected");
            add_idle_device(&mut controller, "A");
            controller.devices.get_mut("A").expect("A").status = DeviceStatus::Connected;
            let _remote = subscribed_remote(&mut controller, "a", &[SELECT]);
            assert!(!controller.waits_for_states("a"));
            // A device that this Remote does not use.
            add_idle_device(&mut controller, "B");
            controller.devices.get_mut("B").expect("B").settling = true;
            assert!(!controller.waits_for_states("a"));
            // A Remote without subscriptions uses no device.
            let other = TestRemote::start();
            let session = R2Session::new(other.recipient());
            controller.sessions.insert("b".into(), session);
            assert!(!controller.waits_for_states("b"));
            assert!(!controller.waits_for_states("none"));
        }

        #[actix::test]
        async fn a_connect_is_waited_for_until_it_ends() {
            let mut controller = new_controller("hold-settling");
            let mut ctx = Context::new();
            add_idle_device(&mut controller, "A");
            let _remote = subscribed_remote(&mut controller, "a", &[SELECT]);
            assert!(settling(&controller, "A"));
            for step in [DeviceStatus::Connecting, DeviceStatus::Connected] {
                let event = status(&controller, step);
                controller.handle_device_event(event, &mut ctx);
                assert!(settling(&controller, "A"), "{step:?}");
            }
            let event = states(&controller, &[SELECT], &json!({ "state": "ON" }));
            controller.handle_device_event(event, &mut ctx);
            assert!(settling(&controller, "A"));
            // From an actor that was replaced.
            controller.handle_device_event(DeviceEvent::Settled { key: "A".into() }, &mut ctx);
            assert!(settling(&controller, "A"));
            let event = settled(&controller);
            controller.handle_device_event(event, &mut ctx);
            assert!(!settling(&controller, "A"));
            // A connected device starts no connect.
            controller.update_connections(Trigger::Wake);
            assert!(!settling(&controller, "A"));
            let event = status(&controller, DeviceStatus::Disconnected);
            controller.handle_device_event(event, &mut ctx);
            controller.update_connections(Trigger::Wake);
            assert!(settling(&controller, "A"));
        }

        #[actix::test]
        async fn the_end_of_a_connect_answers_all_held_remotes() {
            let mut controller = new_controller("hold-all-remotes");
            let mut ctx = Context::new();
            add_idle_device(&mut controller, "A");
            add_idle_device(&mut controller, "B");
            controller.devices.get_mut("B").expect("B").status = DeviceStatus::Connected;
            let ids = [SELECT, SELECT_B];
            let remote = subscribed_remote(&mut controller, "a", &ids);
            let other = subscribed_remote(&mut controller, "b", &ids[..1]);
            // A Remote without a held request.
            let free = subscribed_remote(&mut controller, "c", &ids[..1]);
            controller.hold_states("a".into(), 7, "entity_states", &mut ctx);
            controller.hold_states("b".into(), 8, "entity_states", &mut ctx);

            // A change of the connected device is sent to the held Remote.
            let attrs = json!({ "state": "ON", "current_option": "on" });
            let event = states(&controller, &ids[1..], &attrs);
            controller.handle_device_event(event, &mut ctx);
            let event = status(&controller, DeviceStatus::Connected);
            controller.handle_device_event(event, &mut ctx);
            let event = states(&controller, &ids[..1], &attrs);
            controller.handle_device_event(event, &mut ctx);
            assert_eq!(2, controller.held_states.len());
            let event = settled(&controller);
            controller.handle_device_event(event, &mut ctx);
            assert!(controller.held_states.is_empty());

            let got_a = got(&remote).await;
            assert_eq!(2, got_a.len(), "{got_a:?}");
            assert_eq!(json!(ids[1]), got_a[0]["msg_data"]["entity_id"]);
            let answer = got_a[1]["msg_data"].as_array().expect("list");
            assert_eq!(2, answer.len());
            assert!(
                answer
                    .iter()
                    .all(|e| e["attributes"]["current_option"] == "on")
            );
            let got_b = got(&other).await;
            assert_eq!(1, got_b.len(), "{got_b:?}");
            assert_eq!(json!(8), got_b[0]["req_id"]);
            // It gets the change of the device that the other Remotes wait for.
            let got_c = got(&free).await;
            assert_eq!(1, got_c.len(), "{got_c:?}");
            assert_eq!("entity_change", got_c[0]["msg"]);
            assert_eq!(json!(ids[0]), got_c[0]["msg_data"]["entity_id"]);
        }

        #[actix::test]
        async fn a_remote_with_a_held_request_keeps_the_order_of_its_answers() {
            let mut controller = new_controller("hold-order");
            let mut ctx = Context::new();
            add_idle_device(&mut controller, "A");
            let remote = subscribed_remote(&mut controller, "a", &[SELECT]);
            assert!(controller.must_hold_states("a"));
            controller.hold_states("a".into(), 7, "entity_states", &mut ctx);
            // The device is not waited for any more, and nothing answered the request.
            controller.devices.get_mut("A").expect("A").settling = false;
            assert!(controller.must_hold_states("a"));
            assert!(!controller.must_hold_states("none"));
            controller.hold_states("a".into(), 8, "entity_states", &mut ctx);
            let first = controller.held_states[0].id;
            controller.states_wait_over(first, &mut ctx);
            let got = got(&remote).await;
            assert_eq!(2, got.len(), "{got:?}");
            assert_eq!(
                vec![json!(7), json!(8)],
                [&got[0], &got[1]].map(|m| m["req_id"].clone())
            );
            assert!(!controller.must_hold_states("a"));
        }

        /// The device is removed while a request waits for it: the timer answers.
        #[actix::test]
        async fn a_removed_device_leaves_a_held_request_to_the_timer() {
            let mut controller = new_controller("hold-removed");
            let mut ctx = Context::new();
            add_idle_device(&mut controller, "A");
            let remote = subscribed_remote(&mut controller, "a", &[SELECT]);
            controller.hold_states("a".into(), 7, "entity_states", &mut ctx);
            let old = settled(&controller);
            assert!(controller.remove_device("A").is_some());
            assert_eq!(1, controller.held_states.len());
            // A late event of the removed actor.
            controller.handle_device_event(old, &mut ctx);
            assert_eq!(1, controller.held_states.len());
            assert_eq!(Vec::<Value>::new(), got(&remote).await);
            let id = controller.held_states[0].id;
            controller.states_wait_over(id, &mut ctx);
            assert!(controller.held_states.is_empty());
            let got = got(&remote).await;
            assert_eq!(1, got.len(), "{got:?}");
            assert_eq!(json!(7), got[0]["req_id"]);
            // The entities of the device are gone.
            assert_eq!(json!([]), got[0]["msg_data"]);
        }

        /// The device gets a new actor while a request waits for it: the timer answers. The
        /// new actor is not asked to connect in the test.
        #[actix::test]
        async fn a_replaced_device_leaves_a_held_request_to_the_timer() {
            let name = "hold-replaced";
            let mut controller = new_controller(name);
            let mut ctx = Context::new();
            add_idle_device(&mut controller, "A");
            let remote = subscribed_remote(&mut controller, "a", &[SELECT]);
            controller.hold_states("a".into(), 7, "entity_states", &mut ctx);
            let old = settled(&controller);
            let cfg = DeviceConfig {
                key: "A".into(),
                ..device()
            };
            controller.add_device(cfg, DeviceCache::default());
            assert!(!settling(&controller, "A"), "no connect was asked for");
            assert!(!controller.waits_for_states("a"));
            assert_eq!(1, controller.held_states.len());
            // A late event of the replaced actor.
            controller.handle_device_event(old, &mut ctx);
            assert_eq!(1, controller.held_states.len());
            assert_eq!(Vec::<Value>::new(), got(&remote).await);
            let id = controller.held_states[0].id;
            controller.states_wait_over(id, &mut ctx);
            assert!(controller.held_states.is_empty());
            let got = got(&remote).await;
            assert_eq!(1, got.len(), "{got:?}");
            assert_eq!(json!(7), got[0]["req_id"]);
            assert_eq!(json!(SELECT), got[0]["msg_data"][0]["entity_id"]);
            let _ = std::fs::remove_dir_all(test_dir(name));
        }

        #[actix::test]
        async fn an_unsubscribe_during_a_hold_changes_the_answer() {
            let mut controller = new_controller("hold-unsubscribe");
            let mut ctx = Context::new();
            add_idle_device(&mut controller, "A");
            let ids = [PLAYER, SELECT];
            let remote = subscribed_remote(&mut controller, "a", &ids);
            controller.hold_states("a".into(), 7, "entity_states", &mut ctx);
            // One entity: the Remote still uses the device.
            controller.unsubscribe("a", Some(&[SELECT.to_owned()]));
            assert!(settling(&controller, "A"));
            let event = settled(&controller);
            controller.handle_device_event(event, &mut ctx);
            let first = got(&remote).await;
            assert_eq!(1, first.len(), "{first:?}");
            let answer = first[0]["msg_data"].as_array().expect("list");
            assert_eq!(1, answer.len(), "{answer:?}");
            assert_eq!(json!(PLAYER), answer[0]["entity_id"]);
            // The entity that is left out is sent when it is subscribed.
            let stale: Vec<&str> = controller.sessions["a"]
                .stale
                .iter()
                .map(String::as_str)
                .collect();
            assert_eq!(vec![SELECT], stale);

            // All entities: the Remote uses no device, and the timer answers with all states.
            controller.devices.get_mut("A").expect("A").settling = true;
            controller.hold_states("a".into(), 8, "entity_states", &mut ctx);
            controller.unsubscribe("a", None);
            assert!(!settling(&controller, "A"));
            assert_eq!(1, controller.held_states.len());
            let id = controller.held_states[0].id;
            controller.states_wait_over(id, &mut ctx);
            let all = got(&remote).await;
            assert_eq!(2, all.len(), "{all:?}");
            assert_eq!(json!(8), all[1]["req_id"]);
            assert_eq!(2, all[1]["msg_data"].as_array().map_or(0, Vec::len));
            assert!(controller.sessions["a"].stale.is_empty());
        }

        #[actix::test]
        async fn a_subscription_during_a_hold_waits_for_its_device_too() {
            let mut controller = new_controller("hold-subscribe");
            let mut ctx = Context::new();
            add_idle_device(&mut controller, "A");
            add_idle_device(&mut controller, "B");
            let remote = subscribed_remote(&mut controller, "a", &[SELECT]);
            controller.hold_states("a".into(), 7, "entity_states", &mut ctx);
            controller.subscribe("a", Some(vec![SELECT_B.into()]));
            assert!(settling(&controller, "B"));
            let event = settled(&controller);
            controller.handle_device_event(event, &mut ctx);
            assert_eq!(
                1,
                controller.held_states.len(),
                "waits for the other device"
            );
            assert_eq!(Vec::<Value>::new(), got(&remote).await);
            let event = states(&controller, &[SELECT_B], &json!({ "state": "ON" }));
            controller.handle_device_event(event, &mut ctx);
            let event = settled_of(&controller, "B");
            controller.handle_device_event(event, &mut ctx);
            assert!(controller.held_states.is_empty());
            let got = got(&remote).await;
            assert_eq!(1, got.len(), "{got:?}");
            let answer = got[0]["msg_data"].as_array().expect("list");
            assert_eq!(2, answer.len(), "{answer:?}");
            assert_eq!("UNAVAILABLE", answer[0]["attributes"]["state"]);
            assert_eq!("ON", answer[1]["attributes"]["state"]);
        }

        /// The attributes of each `entity_change` event of `id` that the Remote got.
        async fn events(remote: &TestRemote, id: &str) -> Vec<Value> {
            got(remote)
                .await
                .iter()
                .filter(|m| m["msg"] == "entity_change" && m["msg_data"]["entity_id"] == id)
                .map(|m| m["msg_data"]["attributes"].clone())
                .collect()
        }

        #[actix::test]
        async fn an_event_of_a_select_or_sensor_has_the_cached_state() {
            let mut controller = new_controller("cached-state");
            let mut ctx = Context::new();
            add_idle_device(&mut controller, "A");
            controller.devices.get_mut("A").expect("A").status = DeviceStatus::Connected;
            let new = "select.A.shuffle";
            let ids = [
                SELECT,
                "sensor.A.app",
                PLAYER,
                "remote.A",
                "voice_assistant.A",
            ];
            let remote = subscribed_remote(&mut controller, "a", &ids);
            controller.subscribe("a", Some(vec![new.into()]));
            for (id, expected) in [
                (ids[0], json!({ "state": "UNAVAILABLE", "x": 1 })),
                (ids[1], json!({ "state": "UNAVAILABLE", "x": 1 })),
                (ids[2], json!({ "x": 1 })),
                (ids[3], json!({ "x": 1 })),
                (ids[4], json!({ "x": 1 })),
                // The first attributes of an entity.
                (new, json!({ "x": 1 })),
            ] {
                let event = states(&controller, &[id], &json!({ "x": 1 }));
                controller.handle_device_event(event, &mut ctx);
                assert_eq!(vec![expected], events(&remote, id).await, "{id}");
                // Nothing changed.
                let event = states(&controller, &[id], &json!({ "x": 1 }));
                controller.handle_device_event(event, &mut ctx);
                assert_eq!(1, events(&remote, id).await.len(), "{id}");
            }
            assert_eq!(map(json!({ "x": 1 })), controller.entities[new]);
            // The added state is the state of the cache.
            assert_eq!(
                map(json!({ "state": "UNAVAILABLE", "x": 1 })),
                controller.entities[SELECT]
            );
        }
    }

    mod cache {
        use crate::config_store::ConfigStore;
        use crate::config_store::tests::device;
        use crate::controller::Controller;
        use crate::controller::test_util::{
            DeviceActor, connect, controller, settle, test_dir, wait_stopped,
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
            fn handle(&mut self, _: ReplaceAfterAuthError, _: &mut Context<Self>) -> Self::Result {
                let cfg = device();
                let device = self.devices.get_mut(cfg.key.as_str()).expect("device");
                device.status = DeviceStatus::AuthError;
                self.update_device_state();
                let before = self.device_state;
                self.add_device(cfg, DeviceCache::default());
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
            fn handle(&mut self, msg: SaveThenStop, _: &mut Context<Self>) {
                let cfg = device();
                let device = self.devices.get(cfg.key.as_str()).expect("device");
                device.addr.do_send(SaveCacheNow);
                if msg.remove {
                    self.remove_device(&cfg.key);
                } else {
                    self.add_device(cfg, DeviceCache::default());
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
                .send(DeviceActor(cfg.key.clone()))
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
            fn handle(&mut self, _: Orders, _: &mut Context<Self>) -> Self::Result {
                for (name, key) in [("living room", "B"), ("Kitchen", "A"), ("Living Room", "C")] {
                    let cfg = DeviceConfig {
                        name: name.into(),
                        key: key.into(),
                        ..device()
                    };
                    self.add_device(cfg, DeviceCache::default());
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
