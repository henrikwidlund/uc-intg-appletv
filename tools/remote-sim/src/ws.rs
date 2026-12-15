// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! WebSocket client that acts as the Remote. It uses the WebSocket client of the Remote's core
//! service (`ucr-ws-client`). [`Raw`] is a plain connection for checks that need single frames.

use crate::Fail;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::time::timeout;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use ucr_ws_client::{
    DisconnectReason, HandlerAction, WebSocketConfig, WebSocketMessageHandler, WsClient,
};

/// A plain WebSocket connection to the driver. The client of the Remote hides pongs and close
/// frames, so the checks of these frames use this connection. A ping of the driver is answered on
/// the next read or send of a method.
pub struct Raw {
    ws: WebSocketStream<TcpStream>,
}

impl Raw {
    pub async fn connect(addr: SocketAddr) -> Result<Self, Fail> {
        let tcp = TcpStream::connect(addr).await?;
        let (ws, _) = tokio_tungstenite::client_async(format!("ws://{addr}/"), tcp).await?;
        Ok(Self { ws })
    }

    /// Send a ping with `data` and wait up to `wait` for the pong with the same data. Returns the
    /// time until the pong. Other messages are skipped.
    pub async fn ping(&mut self, data: &[u8], wait: Duration) -> Result<Duration, Fail> {
        let start = Instant::now();
        self.ws.send(Message::Ping(data.to_vec().into())).await?;
        let deadline = start + wait;
        loop {
            match self.next(deadline).await? {
                Some(Message::Pong(pong)) if pong == data => return Ok(start.elapsed()),
                Some(Message::Close(frame)) => {
                    return Err(Fail::new(format!(
                        "the driver closed the connection before the pong: {frame:?}"
                    )));
                }
                Some(_) => {}
                None => {
                    return Err(Fail::new(format!(
                        "no pong with the data {data:?} in {} ms",
                        wait.as_millis()
                    )));
                }
            }
        }
    }

    /// Send a close frame and wait up to `wait` for the close frame of the driver. Returns the
    /// close frame of the driver: `None` if it has no code. Other messages are skipped.
    pub async fn close(
        &mut self,
        code: u16,
        reason: &str,
        wait: Duration,
    ) -> Result<Option<CloseFrame>, Fail> {
        let frame = CloseFrame {
            code: code.into(),
            reason: reason.into(),
        };
        self.ws.send(Message::Close(Some(frame))).await?;
        let deadline = Instant::now() + wait;
        loop {
            match self.next(deadline).await? {
                Some(Message::Close(frame)) => return Ok(frame),
                Some(_) => {}
                None => {
                    return Err(Fail::new(format!(
                        "no close frame of the driver in {} ms",
                        wait.as_millis()
                    )));
                }
            }
        }
    }

    /// Wait up to `wait` until the driver ends the connection. Fails if it does not, or if a
    /// message comes.
    pub async fn wait_end(&mut self, wait: Duration) -> Result<(), Fail> {
        match timeout(wait, self.ws.next()).await {
            Err(_) => Err(Fail::new(format!(
                "the driver did not end the connection in {} ms",
                wait.as_millis()
            ))),
            Ok(None | Some(Err(_))) => Ok(()),
            Ok(Some(Ok(message))) => {
                Err(Fail::new(format!("a message after the close: {message:?}")))
            }
        }
    }

    /// The next message, or `None` at `deadline`. Fails if the connection ends.
    async fn next(&mut self, deadline: Instant) -> Result<Option<Message>, Fail> {
        let wait = deadline.saturating_duration_since(Instant::now());
        match timeout(wait, self.ws.next()).await {
            Err(_) => Ok(None),
            Ok(Some(message)) => Ok(Some(message?)),
            Ok(None) => Err(Fail::new("the connection ended")),
        }
    }
}

/// Longest time to wait for the answer to a request. The driver must answer in less than 10 s.
const ANSWER_LIMIT: Duration = Duration::from_secs(15);

/// What the WebSocket client reports to [`Client`].
enum Inbound {
    /// Time of the connect.
    Connected(Instant),
    Text(String),
    Closed(DisconnectReason),
}

/// Sends the callbacks of the WebSocket client to [`Client`].
struct Bridge(mpsc::UnboundedSender<Inbound>);

impl WebSocketMessageHandler for Bridge {
    fn on_text(&mut self, text: String) -> Vec<HandlerAction> {
        let _ = self.0.send(Inbound::Text(text));
        Vec::new()
    }

    fn on_connected(&mut self) -> Vec<HandlerAction> {
        let _ = self.0.send(Inbound::Connected(Instant::now()));
        Vec::new()
    }

    fn on_closed(&mut self, reason: &DisconnectReason) -> Vec<HandlerAction> {
        let _ = self.0.send(Inbound::Closed(reason.clone()));
        Vec::new()
    }
}

/// Receive time and attributes of an `entity_change` event.
pub type Change = (Instant, Map<String, Value>);

pub struct Client {
    /// The only handle of the client: dropping it closes the connection and stops the client.
    ws: WsClient,
    inbound: mpsc::UnboundedReceiver<Inbound>,
    /// Why the connection closed. `None` until a close is read, and again when
    /// [`Self::wait_connected`] gets a new connection.
    closed: Option<DisconnectReason>,
    next_id: u32,
    /// Latest attributes of each entity, from `entity_change` events and entity states.
    attrs: HashMap<String, Map<String, Value>>,
    /// Setup events that were not read yet.
    setup: VecDeque<Value>,
    /// `assistant_event` data that was not read yet.
    assistant: VecDeque<Value>,
    /// Entities that had the state `UNAVAILABLE` in an `entity_change` event.
    unavailable: Vec<String>,
    /// The entity of [`Self::watch`] and the receive time and attributes of its `entity_change`
    /// events that were not read yet.
    watched: Option<(String, VecDeque<Change>)>,
    /// The `entity_change` events with `media_position_updated_at`, in the order they came.
    position_sends: Vec<PositionSend>,
}

/// An `entity_change` event with `media_position_updated_at`. The values are those of the entity
/// after the event.
pub struct PositionSend {
    pub entity: String,
    /// When the event came.
    pub at: Instant,
    pub position: Option<f64>,
    /// Empty if the time is not a text.
    pub updated_at: String,
    pub state: String,
    pub duration: Option<f64>,
}

/// Settings of the main client: it does not reconnect, so a closed connection fails the check.
pub fn no_reconnect() -> WebSocketConfig {
    WebSocketConfig::builder()
        .max_reconnect_attempts(0u32)
        .build()
        .expect("valid WebSocket settings")
}

impl Client {
    pub async fn connect(addr: SocketAddr) -> Result<Self, Fail> {
        Self::connect_with(addr, no_reconnect()).await
    }

    /// Connect with the WebSocket client settings in `config`.
    pub async fn connect_with(addr: SocketAddr, config: WebSocketConfig) -> Result<Self, Fail> {
        let (tx, inbound) = mpsc::unbounded_channel();
        let ws =
            WsClient::builder("remote-sim", format!("ws://{addr}/"), config)?.spawn(Bridge(tx));
        // Dropping the last handle on an error stops the client.
        ws.connect().await?;
        let mut client = Self {
            ws,
            inbound,
            closed: None,
            next_id: 0,
            attrs: HashMap::new(),
            setup: VecDeque::new(),
            assistant: VecDeque::new(),
            unavailable: Vec::new(),
            watched: None,
            position_sends: Vec::new(),
        };
        // The driver sends the authentication answer at once.
        client
            .pump(Instant::now() + Duration::from_millis(300))
            .await?;
        Ok(client)
    }

    /// Read messages until `deadline`. Returns the first text message. Fails if the connection is
    /// closed.
    async fn pump(&mut self, deadline: Instant) -> Result<Option<Value>, Fail> {
        loop {
            if let Some(reason) = &self.closed {
                return Err(Fail::new(format!("connection closed: {reason:?}")));
            }
            let wait = deadline.saturating_duration_since(Instant::now());
            let Ok(inbound) = timeout(wait, self.inbound.recv()).await else {
                return Ok(None);
            };
            match inbound {
                // The client stopped.
                None => self.closed = Some(DisconnectReason::ClosedLocally),
                Some(Inbound::Closed(reason)) => self.closed = Some(reason),
                Some(Inbound::Connected(_)) => {}
                Some(Inbound::Text(text)) => {
                    let value: Value = serde_json::from_str(&text)
                        .map_err(|e| Fail::new(format!("invalid JSON from the driver: {e}")))?;
                    self.record(&value);
                    return Ok(Some(value));
                }
            }
        }
    }

    /// Wait until the connection closes. Returns the reason, or `None` after `secs`. Other
    /// messages are read.
    pub async fn wait_closed(&mut self, secs: u64) -> Option<DisconnectReason> {
        let deadline = Instant::now() + Duration::from_secs(secs);
        while self.closed.is_none() && Instant::now() < deadline {
            let _ = self.pump(deadline).await;
        }
        self.closed.clone()
    }

    /// Wait for a new connection after a close. Only a client that reconnects gets one. Returns
    /// the time of the connect. Fails after `secs`.
    pub async fn wait_connected(&mut self, secs: u64) -> Result<Instant, Fail> {
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            let wait = deadline.saturating_duration_since(Instant::now());
            match timeout(wait, self.inbound.recv()).await {
                Ok(Some(Inbound::Connected(at))) => {
                    self.closed = None;
                    return Ok(at);
                }
                Ok(Some(Inbound::Closed(reason))) => self.closed = Some(reason),
                Ok(Some(Inbound::Text(text))) => {
                    let value: Value = serde_json::from_str(&text)
                        .map_err(|e| Fail::new(format!("invalid JSON from the driver: {e}")))?;
                    self.record(&value);
                }
                Ok(None) => return Err(Fail::new("the WebSocket client stopped")),
                Err(_) => {
                    return Err(Fail::new(format!(
                        "no new connection in {secs} s, last close: {:?}",
                        self.closed
                    )));
                }
            }
        }
    }

    /// True while the WebSocket client is connected.
    pub async fn is_connected(&self) -> bool {
        self.ws.is_connected().await
    }

    /// Close the connection with status 1000. Waits until the driver has closed the connection, at
    /// most the close timeout of the settings (5 s by default).
    pub async fn close(&self) {
        self.ws.disconnect().await;
    }

    fn record(&mut self, message: &Value) {
        if message["kind"] != "event" {
            return;
        }
        let data = &message["msg_data"];
        match message["msg"].as_str() {
            Some("entity_change") => {
                if let (Some(id), Some(attrs)) =
                    (data["entity_id"].as_str(), data["attributes"].as_object())
                {
                    if let Some((watched, kept)) = &mut self.watched
                        && watched == id
                    {
                        kept.push_back((Instant::now(), attrs.clone()));
                    }
                    if attrs.get("state").and_then(Value::as_str) == Some("UNAVAILABLE")
                        && !self.unavailable.iter().any(|u| u == id)
                    {
                        self.unavailable.push(id.to_owned());
                    }
                    let merged = self.attrs.entry(id.to_owned()).or_default();
                    merged.extend(attrs.clone());
                    if let Some(updated_at) = attrs.get("media_position_updated_at") {
                        let number = |name| merged.get(name).and_then(Value::as_f64);
                        self.position_sends.push(PositionSend {
                            entity: id.to_owned(),
                            at: Instant::now(),
                            position: number("media_position"),
                            updated_at: updated_at.as_str().unwrap_or_default().to_owned(),
                            state: merged
                                .get("state")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned(),
                            duration: number("media_duration"),
                        });
                    }
                }
            }
            Some("driver_setup_change") => self.setup.push_back(data.clone()),
            Some("assistant_event") => self.assistant.push_back(data.clone()),
            _ => {}
        }
    }

    pub async fn send(&mut self, value: Value) -> Result<(), Fail> {
        self.ws.send_text(value.to_string()).await?;
        Ok(())
    }

    pub async fn send_binary(&mut self, data: Vec<u8>) -> Result<(), Fail> {
        self.ws.send_binary(data).await?;
        Ok(())
    }

    /// Forget the `assistant_event` events that were not read yet and the entities seen as
    /// `UNAVAILABLE`.
    pub fn clear_events(&mut self) {
        self.assistant.clear();
        self.unavailable.clear();
    }

    /// True if an `entity_change` event since [`Self::clear_events`] made `entity` unavailable.
    pub fn was_unavailable(&self, entity: &str) -> bool {
        self.unavailable.iter().any(|u| u == entity)
    }

    /// The next `assistant_event` data that was already read, without a wait.
    pub fn pop_assistant(&mut self) -> Option<Value> {
        self.assistant.pop_front()
    }

    /// The next `assistant_event` data, or `None` after `secs`.
    pub async fn next_assistant(&mut self, secs: u64) -> Result<Option<Value>, Fail> {
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            if let Some(event) = self.assistant.pop_front() {
                return Ok(Some(event));
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            self.pump(deadline).await?;
        }
    }

    /// Keep the attributes of each `entity_change` event of `entity` from now on, also the events
    /// that come while a request waits for its response. Ends the watch of another entity.
    pub fn watch(&mut self, entity: &str) {
        self.watched = Some((entity.to_owned(), VecDeque::new()));
    }

    /// End the watch of [`Self::watch`] and drop the kept events.
    pub fn unwatch(&mut self) {
        self.watched = None;
    }

    /// The kept events of [`Self::watch`] with their receive times, oldest first, without a wait.
    /// Empty without a watch.
    pub fn take_changes(&mut self) -> Vec<Change> {
        self.watched
            .as_mut()
            .map(|(_, kept)| kept.drain(..).collect())
            .unwrap_or_default()
    }

    /// Wait for an `entity_change` event of the watched entity whose attributes `accept` takes.
    /// Kept events that `accept` does not take are dropped. Returns the attributes, or `None`
    /// after `secs` or without a watch.
    pub async fn wait_change(
        &mut self,
        secs: u64,
        accept: impl Fn(&Map<String, Value>) -> bool,
    ) -> Result<Option<Map<String, Value>>, Fail> {
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            let Some((_, kept)) = &mut self.watched else {
                return Ok(None);
            };
            while let Some((_, attrs)) = kept.pop_front() {
                if accept(&attrs) {
                    return Ok(Some(attrs));
                }
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            self.pump(deadline).await?;
        }
    }

    /// Send a request and wait for the response.
    pub async fn request(&mut self, msg: &str, data: Value) -> Result<Value, Fail> {
        self.next_id += 1;
        let id = self.next_id;
        self.send(json!({ "kind": "req", "id": id, "msg": msg, "msg_data": data }))
            .await?;
        let deadline = Instant::now() + ANSWER_LIMIT;
        loop {
            match self.pump(deadline).await? {
                None => return Err(Fail::new(format!("no answer to {msg} in 15 s"))),
                Some(v) if v["kind"] == "resp" && v["req_id"] == id => return Ok(v),
                Some(_) => {}
            }
        }
    }

    /// A request that must answer with code 200. Returns `msg_data`.
    pub async fn request_ok(&mut self, msg: &str, data: Value) -> Result<Value, Fail> {
        let response = self.request(msg, data).await?;
        if response["code"] == 200 {
            Ok(response["msg_data"].clone())
        } else {
            Err(Fail::new(format!(
                "{msg}: code {}, {}",
                response["code"], response["msg_data"]
            )))
        }
    }

    pub async fn send_event(&mut self, msg: &str) -> Result<(), Fail> {
        self.send(json!({ "kind": "event", "msg": msg, "cat": "DEVICE" }))
            .await
    }

    /// Send an entity command. Returns the response and the time that the driver took.
    pub async fn command(
        &mut self,
        entity_type: &str,
        entity_id: &str,
        cmd_id: &str,
        params: Value,
    ) -> Result<(Value, Duration), Fail> {
        let start = Instant::now();
        let response = self
            .request(
                "entity_command",
                json!({
                    "entity_type": entity_type,
                    "entity_id": entity_id,
                    "cmd_id": cmd_id,
                    "params": params,
                }),
            )
            .await?;
        Ok((response, start.elapsed()))
    }

    /// A command that must work and be answered in less than 10 s.
    pub async fn command_ok(
        &mut self,
        entity_type: &str,
        entity_id: &str,
        cmd_id: &str,
        params: Value,
    ) -> Result<(), Fail> {
        let (response, took) = self.command(entity_type, entity_id, cmd_id, params).await?;
        if response["code"] != 200 {
            return Err(Fail::new(format!(
                "{cmd_id} on {entity_id}: code {}, {}",
                response["code"], response["msg_data"]
            )));
        }
        if took > Duration::from_secs(10) {
            return Err(Fail::new(format!("{cmd_id} took {} ms", took.as_millis())));
        }
        Ok(())
    }

    /// Read the states of all entities into the cache.
    pub async fn refresh_states(&mut self) -> Result<(), Fail> {
        let states = self.request_ok("get_entity_states", Value::Null).await?;
        for state in states.as_array().into_iter().flatten() {
            if let (Some(id), Some(attrs)) =
                (state["entity_id"].as_str(), state["attributes"].as_object())
            {
                self.attrs
                    .entry(id.to_owned())
                    .or_default()
                    .extend(attrs.clone());
            }
        }
        Ok(())
    }

    /// The events with `media_position_updated_at` of `entity` so far, see [`PositionSend`].
    pub fn position_sends(&self, entity: &str) -> impl Iterator<Item = &PositionSend> {
        self.position_sends
            .iter()
            .filter(move |s| s.entity == entity)
    }

    /// Forget the cached states, for example after a mode change.
    pub fn forget_states(&mut self) {
        self.attrs.clear();
    }

    pub fn attr(&self, entity: &str, attr: &str) -> Option<&Value> {
        self.attrs.get(entity)?.get(attr)
    }

    /// The attribute as text. Empty without a value or with `null`.
    pub fn text(&self, entity: &str, attr: &str) -> String {
        match self.attr(entity, attr) {
            Some(Value::String(s)) => s.clone(),
            None | Some(Value::Null) => String::new(),
            Some(v) => v.to_string(),
        }
    }

    /// Wait until the attribute of an entity has a value that `accept` takes.
    pub async fn wait_attr(
        &mut self,
        entity: &str,
        attr: &str,
        secs: u64,
        accept: impl Fn(&Value) -> bool,
    ) -> Result<Value, Fail> {
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            if let Some(v) = self.attr(entity, attr).filter(|v| accept(v)) {
                return Ok(v.clone());
            }
            if Instant::now() >= deadline {
                return Err(Fail::new(format!(
                    "{entity} {attr}: no expected value in {secs} s, last: {}",
                    self.attr(entity, attr)
                        .map_or("none".into(), Value::to_string)
                )));
            }
            self.pump(deadline.min(Instant::now() + Duration::from_millis(200)))
                .await?;
        }
    }

    pub async fn wait_text(
        &mut self,
        entity: &str,
        attr: &str,
        secs: u64,
        expected: &str,
    ) -> Result<(), Fail> {
        self.wait_attr(entity, attr, secs, |v| v.as_str() == Some(expected))
            .await
            .map(|_| ())
    }

    /// Read events for `secs`.
    pub async fn listen(&mut self, secs: u64) -> Result<(), Fail> {
        self.listen_ms(secs * 1000).await
    }

    pub async fn listen_ms(&mut self, ms: u64) -> Result<(), Fail> {
        let deadline = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < deadline {
            self.pump(deadline).await?;
        }
        Ok(())
    }

    /// Forget the setup events that are not read yet. Returns how many there were.
    pub fn clear_setup(&mut self) -> usize {
        let count = self.setup.len();
        self.setup.clear();
        count
    }

    /// The next `driver_setup_change` event.
    pub async fn next_setup(&mut self, secs: u64) -> Result<Value, Fail> {
        let deadline = Instant::now() + Duration::from_secs(secs);
        loop {
            if let Some(event) = self.setup.pop_front() {
                return Ok(event);
            }
            if Instant::now() >= deadline {
                return Err(Fail::new(format!("no setup event in {secs} s")));
            }
            self.pump(deadline).await?;
        }
    }

    /// The next setup page. Fails if the setup ends.
    pub async fn next_page(&mut self, secs: u64) -> Result<Value, Fail> {
        loop {
            let event = self.next_setup(secs).await?;
            if let Some(input) = event["require_user_action"]["input"].as_object() {
                return Ok(Value::Object(input.clone()));
            }
            if is_stop(&event) {
                return Err(Fail::new(format!("setup ended: {event}")));
            }
        }
    }

    /// The end of the setup. Fails if the state is not `OK`.
    pub async fn setup_done(&mut self, secs: u64) -> Result<(), Fail> {
        loop {
            let event = self.next_setup(secs).await?;
            if is_stop(&event) {
                return if event["state"] == "OK" {
                    Ok(())
                } else {
                    Err(Fail::new(format!("setup failed: {event}")))
                };
            }
        }
    }

    /// Answer the current setup page.
    pub async fn answer(&mut self, values: Value) -> Result<(), Fail> {
        self.request_ok("set_driver_user_data", json!({ "input_values": values }))
            .await
            .map(|_| ())
    }
}

/// True for the setup event that ends the setup.
pub fn is_stop(event: &Value) -> bool {
    event["event_type"]
        .as_str()
        .is_some_and(|t| t.eq_ignore_ascii_case("stop"))
}

/// The ids of the fields of a setup page.
pub fn field_ids(page: &Value) -> Vec<String> {
    page["settings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s["id"].as_str().map(str::to_owned))
        .collect()
}

/// The value of a field of a setup page.
pub fn field_value(page: &Value, id: &str) -> Option<String> {
    let setting = page["settings"]
        .as_array()?
        .iter()
        .find(|s| s["id"] == id)?;
    let field = setting["field"].as_object()?.values().next()?;
    match &field["value"] {
        Value::String(s) => Some(s.clone()),
        Value::Null => None,
        other => Some(other.to_string()),
    }
}
