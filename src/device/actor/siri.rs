// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Siri voice sessions.

use super::connect::{JoinWait, connect_ended};
use super::ctx::Handler;
use super::run::not_connected;
use super::{AppleTvActor, Ctx, IntoSpan, PAIRING_INVALID};
use crate::config_store::SiriMode;
use crate::device::{AudioChunk, DeviceEvent, DeviceStatus};
use crate::entities::{EntityKind, media_player};
use crate::errors::ServiceError;
use bytes::Bytes;
use log::{debug, info, warn};
use ratv::{AppleTv, Protocol};
use serde_json::{Map, Value};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::mpsc;
use uc_api::intg::{AssistantError, AssistantErrorCode, AssistantEvent};

/// Siri ends if no audio arrives in this time.
const SIRI_AUDIO_TIMEOUT: Duration = Duration::from_secs(10);
/// Audio chunks kept while Siri starts.
const SIRI_QUEUE: usize = 256;
/// Longest wait for the session before to end.
const SIRI_WAIT: Duration = Duration::from_secs(15);
/// Text of the error event for a Siri session that did not start Siri, because a disconnect or a
/// reconnect for a new configuration came while it waited for the connect or for the session
/// before.
const SIRI_CLOSED: &str = "The connection to the Apple TV closed before Siri started.";

pub(super) struct SiriSession {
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
    ///
    /// [`Disconnect`]: crate::device::Disconnect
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
pub(super) enum SiriDrop {
    /// A newer session takes its place. A session that waits does not start Siri.
    Replaced,
    /// The end marker of the audio came, the session ended, the connection closed or the actor
    /// stops. A session that has not started Siri can still start it and send the audio in
    /// its queue, see [`SiriFlags::closed`] for when it does not.
    Done,
}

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

impl AppleTvActor {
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
    pub(super) fn drop_siri(&mut self, why: SiriDrop) -> Option<SiriSession> {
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
    pub(super) fn voice_start(
        &mut self,
        params: Option<&Map<String, Value>>,
        remote: Option<&Arc<str>>,
        ctx: &mut Ctx<Self>,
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
            let _ = controller.send(DeviceEvent::Assistant {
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
        ctx.spawn(connect_ended(connecting, join_wait), move |(), act, ctx| {
            let session = fut(act.tv.clone()).into_span(act);
            ctx.spawn(session, move |result, act, _| {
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
                let _ = act.controller.send(DeviceEvent::Assistant { ws_id, event });
            });
        });
        Ok(())
    }
}

/// The `session_id` parameter of a voice command.
fn voice_session_id(params: Option<&Map<String, Value>>) -> Result<u32, ServiceError> {
    media_player::param(params, "session_id")?
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| media_player::invalid_param("session_id"))
}

/// The protocol that `mode` needs for Siri is connected.
pub(super) fn siri_available(tv: &AppleTv, mode: SiriMode) -> bool {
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

/// Error text for a Siri session whose connect failed on the pairing. `None` keeps the text of
/// [`siri_event`].
fn auth_error_text(
    status: DeviceStatus,
    chunks: &Result<Option<u32>, ratv::Error>,
) -> Option<&'static str> {
    (status == DeviceStatus::AuthError && matches!(chunks, Err(ratv::Error::NotConnected(_))))
        .then_some(PAIRING_INVALID)
}

impl Handler<AudioChunk> for AppleTvActor {
    type Result = ();

    fn handle(&mut self, msg: AudioChunk, _: &mut Ctx<Self>) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::actor::tests::{
        AssistantEvents, Run, Step, command, idle_actor, idle_actor_with, local, new_address,
        status_and_want, step,
    };
    use crate::device::{Connect, DeviceAddr, Disconnect};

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

    /// Audio of another Remote with the same session id is not taken, and its end marker does
    /// not end the session.
    #[tokio::test]
    async fn siri_audio_of_another_remote_is_not_taken() {
        local(async {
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
        })
        .await;
    }

    /// An actor with a running connect, and a voice start of Remote "a" that waits for it. The
    /// result of the connect itself is not used: the test ends the connect.
    async fn waiting_voice_start(name: &str) -> (DeviceAddr, AssistantEvents) {
        let (events, tx) = AssistantEvents::new();
        let actor = idle_actor_with(name, None, tx);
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
    async fn one_event(events: &mut AssistantEvents) -> (String, String) {
        let mut all = crate::test_support::until_async(
            "the end event of the session",
            async || events.all(),
            |all| !all.is_empty(),
        )
        .await;
        assert_eq!(1, all.len(), "{all:?}");
        all.remove(0)
    }

    /// A voice start waits for the connect, and the connect fails: the session goes on to the
    /// start of Siri, which needs a connection.
    #[tokio::test]
    async fn waiting_voice_start_goes_on_when_the_connect_ends() {
        local(async {
            let (actor, mut events) = waiting_voice_start("siri-connect-end").await;
            let _ = step(&actor, Step::ConnectFailed).await;
            let event = one_event(&mut events).await;
            assert_eq!(("a".into(), "Apple TV is not connected".into()), event);
        })
        .await;
    }

    #[tokio::test]
    async fn waiting_voice_start_tells_to_pair_when_the_pairing_fails() {
        local(async {
            let (actor, mut events) = waiting_voice_start("siri-pairing").await;
            let _ = step(&actor, Step::PairingFailed).await;
            assert_eq!(
                ("a".into(), PAIRING_INVALID.into()),
                one_event(&mut events).await
            );
        })
        .await;
    }

    /// A new configuration closes the connection: Siri is not started on the next one, and the
    /// Remote of the session gets an error.
    #[tokio::test]
    async fn waiting_voice_start_ends_at_a_config_reconnect() {
        local(async {
            let (actor, mut events) = waiting_voice_start("siri-config").await;
            actor.send(new_address()).await.unwrap();
            // The connect with the new configuration ends.
            let _ = step(&actor, Step::ConnectFailed).await;
            assert_eq!(
                ("a".into(), SIRI_CLOSED.into()),
                one_event(&mut events).await
            );
        })
        .await;
    }

    /// The same when all audio came before the new configuration: the actor has let go of the
    /// session, and its future still waits.
    #[tokio::test]
    async fn waiting_voice_start_with_all_audio_ends_at_a_config_reconnect() {
        local(async {
            let (actor, mut events) = waiting_voice_start("siri-config-audio").await;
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
            assert_eq!(
                ("a".into(), SIRI_CLOSED.into()),
                one_event(&mut events).await
            );
        })
        .await;
    }

    #[tokio::test]
    async fn waiting_voice_start_ends_at_a_disconnect() {
        local(async {
            let (actor, mut events) = waiting_voice_start("siri-disconnect").await;
            actor.send(Disconnect).await.unwrap();
            assert_eq!(
                ("a".into(), SIRI_CLOSED.into()),
                one_event(&mut events).await
            );
            assert_eq!(
                (DeviceStatus::Disconnected, false),
                status_and_want(&actor).await
            );
        })
        .await;
    }

    /// A `Disconnect` and a `Connect` in one mailbox run: the new connect is not the one that
    /// the session waited for.
    #[tokio::test]
    async fn waiting_voice_start_ends_at_a_disconnect_and_connect() {
        local(async {
            let (actor, mut events) = waiting_voice_start("siri-disconnect-connect").await;
            actor.do_send(Disconnect);
            actor.do_send(Connect);
            let _ = step(&actor, Step::ConnectFailed).await;
            assert_eq!(
                ("a".into(), SIRI_CLOSED.into()),
                one_event(&mut events).await
            );
        })
        .await;
    }

    /// What `no_start` gives for a session dropped with `Done`, a closed one, a replaced one and
    /// one that ended without audio.
    #[tokio::test]
    async fn dropped_siri_session_tells_if_it_may_start() {
        local(async {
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
        })
        .await;
    }

    /// A `voice_start` that fails its checks leaves the running session as it is.
    #[tokio::test]
    async fn failed_voice_start_keeps_the_running_session() {
        local(async {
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
        })
        .await;
    }

    /// A voice command with an invalid parameter, an unknown name or no Remote starts no connect.
    #[tokio::test]
    async fn invalid_voice_command_does_not_connect() {
        local(async {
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
        })
        .await;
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
}
