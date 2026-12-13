// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Siri voice sessions.

use super::connect::{JoinWait, connect_ended};
use super::ctx::Handler;
use super::run::not_connected;
use super::{AppleTvActor, Ctx, IntoSpan, PAIRING_INVALID};
use crate::config_store::SiriMode;
use crate::device::{AudioChunk, DeviceStatus, VoiceAbort, VoiceStart, VoiceToken};
use crate::entities::EntityKind;
use crate::errors::ServiceError;
use bytes::Bytes;
use log::{debug, info, warn};
use ratv::{AppleTv, Protocol};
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
    /// Session id of the Remote, for the log.
    session_id: u32,
    audio: mpsc::Sender<Bytes>,
    /// Shared with the future that runs the session.
    flags: Arc<SiriFlags>,
    /// Audio came from the Remote.
    got_audio: bool,
}

/// State of a Siri session that the actor sets and the session future reads.
pub(super) struct SiriFlags {
    token: VoiceToken,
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
    no_audio: AtomicBool,
    /// Set by a [`VoiceAbort`]. Siri is then not started, or it ends before the next audio
    /// chunk.
    aborted: AtomicBool,
}

impl SiriFlags {
    const fn new(token: VoiceToken) -> Self {
        Self {
            token,
            replaced: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            no_audio: AtomicBool::new(false),
            aborted: AtomicBool::new(false),
        }
    }

    fn aborted(&self) -> bool {
        self.aborted.load(Ordering::Relaxed)
    }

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
        } else if self.aborted() {
            Some(NoStart::Aborted)
        } else if self.no_audio.load(Ordering::Relaxed) {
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
    Aborted,
    NoAudio,
}

impl NoStart {
    /// The number of audio chunks sent, as the session future returns it. No chunks gives the
    /// "no audio" error, `None` means that Siri was not started.
    const fn chunks(self) -> Option<u32> {
        match self {
            Self::Closed | Self::Replaced | Self::Aborted => None,
            Self::NoAudio => Some(0),
        }
    }
}

/// Why the actor lets go of its Siri session, see [`AppleTvActor::drop_siri`].
#[derive(Clone, Copy)]
pub(super) enum SiriDrop {
    /// A newer session takes its place. A session that waits does not start Siri.
    Replaced,
    /// A [`VoiceAbort`] came. A session that waits does not start Siri.
    Aborted,
    /// The end marker of the audio came, the session ended, the connection closed or the actor
    /// stops. A session that has not started Siri can still start it and send the audio in
    /// its queue, see [`SiriFlags::closed`] for when it does not.
    Done,
}

impl SiriSession {
    /// Notes a chunk from the Remote. An end marker before any audio stops the start of Siri.
    fn note_chunk(&mut self, end: bool) {
        if !end {
            self.got_audio = true;
        } else if !self.got_audio {
            self.flags.no_audio.store(true, Ordering::Relaxed);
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
        // No audio is not an error for a session that the Remote does not wait for.
        let quiet = flags.replaced.load(Ordering::Relaxed) || flags.aborted();
        let text = auth_error_text(self.status, &chunks);
        let mut event = siri_event(&self.cfg.name, entity_id, session_id, chunks, quiet);
        if let Some(text) = text
            && let AssistantEvent::Error { data, .. } = &mut event
        {
            data.message = text.into();
        }
        event
    }

    /// Let go of the Siri session. Every path that ends or replaces the session calls this. A
    /// replaced or aborted session is told so. Its audio queue closes when the returned session
    /// is dropped.
    pub(super) fn drop_siri(&mut self, why: SiriDrop) -> Option<SiriSession> {
        let siri = self.siri.take()?;
        match why {
            SiriDrop::Replaced => siri.flags.replaced.store(true, Ordering::Relaxed),
            SiriDrop::Aborted => siri.flags.aborted.store(true, Ordering::Relaxed),
            SiriDrop::Done => {}
        }
        Some(siri)
    }

    /// Replaces the Siri session. Returns its audio queue and flags.
    fn new_siri_session(
        &mut self,
        token: VoiceToken,
        session_id: u32,
    ) -> (mpsc::Receiver<Bytes>, Arc<SiriFlags>) {
        if let Some(old) = self.drop_siri(SiriDrop::Replaced) {
            info!(
                "[{}] Siri session {} replaced by {session_id}",
                self.cfg.name, old.session_id
            );
        }
        let (audio, rx) = mpsc::channel::<Bytes>(SIRI_QUEUE);
        let flags = Arc::new(SiriFlags::new(token));
        self.siri_running.push(flags.clone());
        self.siri = Some(SiriSession {
            session_id,
            audio,
            flags: flags.clone(),
            got_audio: false,
        });
        (rx, flags)
    }

    /// Starts a Siri session. The session sends its events on `msg.events`.
    fn voice_start(&mut self, msg: VoiceStart, ctx: &mut Ctx<Self>) -> Result<(), ServiceError> {
        let VoiceStart {
            token,
            session_id,
            events,
        } = msg;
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
        let (mut rx, flags) = self.new_siri_session(token, session_id);

        debug!(
            "[{}] Siri session {session_id}: mode {}",
            self.cfg.name,
            mode.label()
        );
        let entity_id = EntityKind::VoiceAssistant.entity_id(&self.key);
        let ready_events = events.clone();
        let ready_id = entity_id.clone();
        let lock = self.siri_lock.clone();
        let ended = flags.clone();
        // Returns the number of audio chunks sent to the Apple TV.
        let fut = move |tv: Option<AppleTv>| async move {
            let no_start = || flags.no_start_after_wait(&counter, disconnects);
            // Closed, replaced, aborted or ended without audio during the wait for the
            // connect.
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
            let siri = start_siri(&tv, mode).await?;
            let _ = ready_events.send(AssistantEvent::Ready {
                entity_id: ready_id,
                session_id,
            });
            relay_audio(siri, &mut rx, &flags).await.map(Some)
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
                if act
                    .siri
                    .as_ref()
                    .is_some_and(|s| Arc::ptr_eq(&s.flags, &ended))
                {
                    act.drop_siri(SiriDrop::Done);
                }
                act.siri_running.retain(|f| !Arc::ptr_eq(f, &ended));
                let event = act.siri_end_event(entity_id, session_id, result, &ended);
                let _ = events.send(event);
            });
        });
        Ok(())
    }
}

/// What [`relay_audio`] needs of a running Siri. Tests use a fake.
trait SiriAudio {
    async fn push_pcm(&mut self, pcm: &[i16]) -> Result<(), ratv::Error>;
    fn ended(&self) -> bool;
    async fn finish(self) -> Result<(), ratv::Error>;
}

impl SiriAudio for ratv::Siri {
    async fn push_pcm(&mut self, pcm: &[i16]) -> Result<(), ratv::Error> {
        Self::push_pcm(self, pcm).await
    }

    fn ended(&self) -> bool {
        Self::ended(self)
    }

    async fn finish(self) -> Result<(), ratv::Error> {
        Self::finish(self).await
    }
}

/// Sends the audio of `rx` to `siri` until the end of the audio, a [`VoiceAbort`], the audio
/// timeout or the end of Siri on the Apple TV. Then ends Siri with `finish`. On a push error,
/// Siri is released when it is dropped. Returns the number of audio chunks sent.
async fn relay_audio(
    mut siri: impl SiriAudio,
    rx: &mut mpsc::Receiver<Bytes>,
    flags: &SiriFlags,
) -> Result<u32, ratv::Error> {
    let mut pcm = Vec::new();
    let mut chunks = 0_u32;
    loop {
        match tokio::time::timeout(SIRI_AUDIO_TIMEOUT, rx.recv()).await {
            // The abort can come while the chunk waits in the queue.
            Ok(Some(chunk)) if !chunk.is_empty() && !flags.aborted() => {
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
            // End of audio, session replaced or aborted, or timeout.
            _ => break,
        }
    }
    siri.finish().await?;
    Ok(chunks)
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
/// the Apple TV, `None` if Siri was not started. `quiet`: the session was replaced or aborted,
/// so no audio is not an error.
fn siri_event(
    name: &str,
    entity_id: String,
    session_id: u32,
    chunks: Result<Option<u32>, ratv::Error>,
    quiet: bool,
) -> AssistantEvent {
    // ratv returns `SiriNoAudio` from `finish` when no audio was pushed.
    let no_audio = matches!(chunks, Ok(Some(0)) | Err(ratv::Error::SiriNoAudio));
    let message = match chunks {
        // No audio is an error, unless a newer session replaced this one or it was aborted.
        _ if no_audio && !quiet => {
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
        // A protocol that Siri needs is not open. Companion: no protocol is open, from ratv
        // `start_siri`, or no handle. The code is the same as for a refused `voice_start`
        // without a connection.
        Err(e @ ratv::Error::NotConnected(protocol)) => {
            warn!("[{name}] Siri failed: {e}");
            return if protocol == Protocol::Companion {
                siri_unavailable(entity_id, session_id, "Apple TV is not connected")
            } else {
                siri_unavailable(entity_id, session_id, &e.to_string())
            };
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

impl Handler<VoiceStart> for AppleTvActor {
    type Result = Result<(), ServiceError>;

    fn handle(&mut self, msg: VoiceStart, ctx: &mut Ctx<Self>) -> Self::Result {
        self.voice_start(msg, ctx)
    }
}

impl Handler<VoiceAbort> for AppleTvActor {
    type Result = ();

    fn handle(&mut self, msg: VoiceAbort, _: &mut Ctx<Self>) {
        if let Some(siri) = &self.siri
            && siri.flags.token == msg.token
        {
            info!(
                "[{}] Siri session {} aborted",
                self.cfg.name, siri.session_id
            );
            self.drop_siri(SiriDrop::Aborted);
        } else if let Some(flags) = self.siri_running.iter().find(|f| f.token == msg.token) {
            // The actor let go of the session, and its future still runs.
            info!(
                "[{}] Siri session {:?} aborted after the actor let go of it",
                self.cfg.name, msg.token
            );
            flags.aborted.store(true, Ordering::Relaxed);
        } else {
            debug!(
                "[{}] abort of ended Siri session {:?}",
                self.cfg.name, msg.token
            );
        }
    }
}

impl Handler<AudioChunk> for AppleTvActor {
    type Result = ();

    fn handle(&mut self, msg: AudioChunk, _: &mut Ctx<Self>) {
        let Some(siri) = self.siri.as_mut().filter(|s| s.flags.token == msg.token) else {
            debug!(
                "[{}] audio for ended Siri session {:?}",
                self.cfg.name, msg.token
            );
            return;
        };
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
        AssistantEvents, Run, Step, command, idle_actor, local, new_address, status_and_want, step,
    };
    use crate::device::{Connect, DeviceAddr, Disconnect};
    use std::sync::atomic::AtomicU32;

    #[test]
    fn siri_needs_names_the_protocol_of_the_mode() {
        assert_eq!("Siri needs Companion or MRP", siri_needs(SiriMode::Auto));
        assert!(!siri_needs(SiriMode::Mrp).contains("Companion"));
        assert!(siri_needs(SiriMode::Mrp).contains(SiriMode::Mrp.label()));
    }

    /// Audio of another session with the same session id, for example of another Remote, is
    /// not taken, and its end marker does not end the session.
    #[tokio::test]
    async fn siri_audio_of_another_session_is_not_taken() {
        local(async {
            let actor = idle_actor("siri-two-sessions", None);
            let (own, other) = (VoiceToken::next(), VoiceToken::next());
            let _queue = actor
                .send(Run(move |act: &mut AppleTvActor| {
                    act.new_siri_session(own, 5)
                }))
                .await
                .unwrap();
            let chunk = |token, data: &'static [u8]| AudioChunk {
                token,
                data: Bytes::from_static(data),
            };
            let got_audio = || {
                actor.send(Run(|act: &mut AppleTvActor| {
                    act.siri.as_ref().map(|s| s.got_audio)
                }))
            };
            actor.send(chunk(other, b"pcm")).await.unwrap();
            actor.send(chunk(other, b"")).await.unwrap();
            assert_eq!(Some(false), got_audio().await.unwrap(), "other session");
            actor.send(chunk(own, b"pcm")).await.unwrap();
            assert_eq!(Some(true), got_audio().await.unwrap());
            actor.send(chunk(own, b"")).await.unwrap();
            assert_eq!(None, got_audio().await.unwrap(), "ended");
        })
        .await;
    }

    /// An actor with a running connect, and a voice start with session id 5 that waits for
    /// it. The result of the connect itself is not used: the test ends the connect.
    async fn waiting_voice_start(name: &str) -> (DeviceAddr, AssistantEvents, VoiceToken) {
        let actor = idle_actor(name, None);
        let (events, tx) = AssistantEvents::new();
        let token = VoiceToken::next();
        let start = VoiceStart {
            token,
            session_id: 5,
            events: tx,
        };
        actor.send(start).await.unwrap().expect("accepted");
        let connecting = actor
            .send(Run(|act: &mut AppleTvActor| {
                act.attempt += 1;
                (act.status, act.want, act.siri.is_some())
            }))
            .await
            .unwrap();
        assert_eq!((DeviceStatus::Connecting, true, true), connecting);
        (actor, events, token)
    }

    /// The one assistant event of the session.
    async fn one_event(events: &mut AssistantEvents) -> String {
        let mut all = crate::test_support::until_async(
            "the end event of the session",
            async || events.all(),
            |all| !all.is_empty(),
        )
        .await;
        assert_eq!(1, all.len(), "{all:?}");
        all.remove(0)
    }

    /// The actor holds a Siri session, and the number of session futures that run.
    async fn sessions(actor: &DeviceAddr) -> (bool, usize) {
        actor
            .send(Run(|act: &mut AppleTvActor| {
                (act.siri.is_some(), act.siri_running.len())
            }))
            .await
            .unwrap()
    }

    /// A voice start waits for the connect, and the connect fails: the session goes on to the
    /// start of Siri, which needs a connection.
    #[tokio::test]
    async fn waiting_voice_start_goes_on_when_the_connect_ends() {
        local(async {
            let (actor, mut events, _) = waiting_voice_start("siri-connect-end").await;
            let _ = step(&actor, Step::ConnectFailed).await;
            assert_eq!("Apple TV is not connected", one_event(&mut events).await);
            assert_eq!((false, 0), sessions(&actor).await);
        })
        .await;
    }

    #[tokio::test]
    async fn waiting_voice_start_tells_to_pair_when_the_pairing_fails() {
        local(async {
            let (actor, mut events, _) = waiting_voice_start("siri-pairing").await;
            let _ = step(&actor, Step::PairingFailed).await;
            assert_eq!(PAIRING_INVALID, one_event(&mut events).await);
        })
        .await;
    }

    /// A new configuration closes the connection: Siri is not started on the next one, and the
    /// session gets an error.
    #[tokio::test]
    async fn waiting_voice_start_ends_at_a_config_reconnect() {
        local(async {
            let (actor, mut events, _) = waiting_voice_start("siri-config").await;
            actor.send(new_address()).await.unwrap();
            // The connect with the new configuration ends.
            let _ = step(&actor, Step::ConnectFailed).await;
            assert_eq!(SIRI_CLOSED, one_event(&mut events).await);
        })
        .await;
    }

    /// Audio of the session, and the end marker after it.
    async fn all_audio(actor: &DeviceAddr, token: VoiceToken) {
        for data in [&b"pcm!"[..], b""] {
            let chunk = AudioChunk {
                token,
                data: Bytes::from_static(data),
            };
            actor.send(chunk).await.unwrap();
        }
    }

    /// The same when all audio came before the new configuration: the actor has let go of the
    /// session, and its future still waits.
    #[tokio::test]
    async fn waiting_voice_start_with_all_audio_ends_at_a_config_reconnect() {
        local(async {
            let (actor, mut events, token) = waiting_voice_start("siri-config-audio").await;
            all_audio(&actor, token).await;
            assert_eq!((false, 1), sessions(&actor).await, "all audio came");
            actor.send(new_address()).await.unwrap();
            let _ = step(&actor, Step::ConnectFailed).await;
            assert_eq!(SIRI_CLOSED, one_event(&mut events).await);
        })
        .await;
    }

    #[tokio::test]
    async fn waiting_voice_start_ends_at_a_disconnect() {
        local(async {
            let (actor, mut events, _) = waiting_voice_start("siri-disconnect").await;
            actor.send(Disconnect).await.unwrap();
            assert_eq!(SIRI_CLOSED, one_event(&mut events).await);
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
            let (actor, mut events, _) = waiting_voice_start("siri-disconnect-connect").await;
            actor.do_send(Disconnect);
            actor.do_send(Connect);
            let _ = step(&actor, Step::ConnectFailed).await;
            assert_eq!(SIRI_CLOSED, one_event(&mut events).await);
        })
        .await;
    }

    /// Ends the connect after an abort of the session. Siri is not started: the session ends
    /// without the error of a missing connection. A second abort changes nothing.
    async fn aborted_session_ends_once(
        actor: &DeviceAddr,
        events: &mut AssistantEvents,
        token: VoiceToken,
    ) {
        actor.send(VoiceAbort { token }).await.unwrap();
        assert!(!sessions(actor).await.0, "let go of the session");
        let _ = step(actor, Step::ConnectFailed).await;
        assert_eq!("finished", one_event(events).await);
        assert_eq!((false, 0), sessions(actor).await);
        actor.send(VoiceAbort { token }).await.unwrap();
        let _ = step(actor, Step::Nothing).await;
        assert_eq!(1, events.all().len());
    }

    #[tokio::test]
    async fn abort_before_the_start_ends_the_session_once() {
        local(async {
            let (actor, mut events, token) = waiting_voice_start("siri-abort-start").await;
            aborted_session_ends_once(&actor, &mut events, token).await;
        })
        .await;
    }

    /// The audio waits in the queue, and Siri has not started. For an abort while Siri runs,
    /// see `relay_audio_ends_siri_once`.
    #[tokio::test]
    async fn abort_during_the_audio_ends_the_session_once() {
        local(async {
            let (actor, mut events, token) = waiting_voice_start("siri-abort-audio").await;
            let chunk = AudioChunk {
                token,
                data: Bytes::from_static(b"pcm!"),
            };
            actor.send(chunk).await.unwrap();
            assert_eq!((true, 1), sessions(&actor).await);
            aborted_session_ends_once(&actor, &mut events, token).await;
        })
        .await;
    }

    /// The actor let go of the session at the end marker, and its future still waits.
    #[tokio::test]
    async fn abort_after_the_end_marker_ends_the_session_once() {
        local(async {
            let (actor, mut events, token) = waiting_voice_start("siri-abort-end").await;
            all_audio(&actor, token).await;
            assert_eq!((false, 1), sessions(&actor).await);
            aborted_session_ends_once(&actor, &mut events, token).await;
        })
        .await;
    }

    /// The abort of one session leaves the session that replaced it.
    #[tokio::test]
    async fn abort_of_a_replaced_session_keeps_the_new_one() {
        local(async {
            let (actor, mut old_events, old) = waiting_voice_start("siri-abort-replaced").await;
            let (mut events, tx) = AssistantEvents::new();
            let start = VoiceStart {
                token: VoiceToken::next(),
                session_id: 5,
                events: tx,
            };
            actor.send(start).await.unwrap().expect("accepted");
            actor.send(VoiceAbort { token: old }).await.unwrap();
            assert_eq!((true, 2), sessions(&actor).await, "the new session");
            let _ = step(&actor, Step::ConnectFailed).await;
            assert_eq!("finished", one_event(&mut old_events).await);
            assert_eq!("Apple TV is not connected", one_event(&mut events).await);
        })
        .await;
    }

    /// What `no_start` gives for a session dropped with `Done`, a closed one, a replaced one,
    /// an aborted one and one that ended without audio.
    #[tokio::test]
    async fn dropped_siri_session_tells_if_it_may_start() {
        local(async {
            let actor = idle_actor("siri-drop", None);
            let reasons = actor
                .send(Run(|act: &mut AppleTvActor| {
                    let session =
                        |act: &mut AppleTvActor| act.new_siri_session(VoiceToken::next(), 1).1;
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
                    act.drop_siri(SiriDrop::Aborted);
                    let no_audio = session(act);
                    act.siri.as_mut().expect("session").note_chunk(true);
                    let active = [done, closed, replaced, aborted, no_audio].map(|f| f.no_start());
                    (active, act.siri.is_some())
                }))
                .await
                .unwrap();
            let expected = [
                None,
                Some(NoStart::Closed),
                Some(NoStart::Replaced),
                Some(NoStart::Aborted),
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
                    act.new_siri_session(VoiceToken::next(), 5)
                }))
                .await
                .unwrap();
            let (mut events, tx) = AssistantEvents::new();
            let start = VoiceStart {
                token: VoiceToken::next(),
                session_id: 5,
                events: tx,
            };
            assert!(actor.send(start).await.unwrap().is_err());
            let kept = actor
                .send(Run(move |act: &mut AppleTvActor| {
                    let same = act
                        .siri
                        .as_ref()
                        .is_some_and(|s| Arc::ptr_eq(&s.flags, &flags));
                    same && !flags.replaced.load(Ordering::Relaxed) && act.siri_running.len() == 1
                }))
                .await
                .unwrap();
            assert!(kept);
            assert!(events.all().is_empty(), "no event for a refused start");
        })
        .await;
    }

    /// A `voice_start` as a [`Command`](crate::device::Command) has no channel for its events.
    /// It is refused and starts no connect.
    #[tokio::test]
    async fn voice_command_without_a_session_channel_does_not_connect() {
        local(async {
            let actor = idle_actor("voice-no-channel", None);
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
            assert_eq!((false, 0), sessions(&actor).await);
        })
        .await;
    }

    /// A fake Siri that counts the audio and the calls of `finish`.
    struct FakeSiri<'a> {
        pushed: &'a AtomicU32,
        finished: &'a AtomicU32,
        /// Set after the first push, like a [`VoiceAbort`] that comes while the audio is sent.
        abort_after_push: Option<&'a SiriFlags>,
        /// The Apple TV ends Siri after this many pushes.
        ends_after: Option<u32>,
    }

    impl SiriAudio for FakeSiri<'_> {
        fn push_pcm(&mut self, pcm: &[i16]) -> impl Future<Output = Result<(), ratv::Error>> {
            assert_eq!(2, pcm.len(), "two samples");
            self.pushed.fetch_add(1, Ordering::Relaxed);
            if let Some(flags) = self.abort_after_push {
                flags.aborted.store(true, Ordering::Relaxed);
            }
            std::future::ready(Ok(()))
        }

        fn ended(&self) -> bool {
            self.ends_after
                .is_some_and(|n| self.pushed.load(Ordering::Relaxed) >= n)
        }

        fn finish(self) -> impl Future<Output = Result<(), ratv::Error>> {
            self.finished.fetch_add(1, Ordering::Relaxed);
            std::future::ready(Ok(()))
        }
    }

    /// When a test of [`relay_audio`] aborts the session.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Abort {
        No,
        Before,
        AfterFirstPush,
    }

    /// Runs [`relay_audio`] on a queue with two chunks of two samples and the end marker. The
    /// sender is dropped, as after the end marker. Returns the result, the number of pushes and
    /// the number of `finish` calls.
    async fn relay(abort: Abort, ends_after: Option<u32>) -> (u32, u32, u32) {
        let flags = SiriFlags::new(VoiceToken::next());
        let (tx, mut rx) = mpsc::channel(SIRI_QUEUE);
        for data in [&b"pcm!"[..], b"pcm!", b""] {
            tx.try_send(Bytes::from_static(data)).unwrap();
        }
        drop(tx);
        if abort == Abort::Before {
            flags.aborted.store(true, Ordering::Relaxed);
        }
        let (pushed, finished) = (AtomicU32::new(0), AtomicU32::new(0));
        let siri = FakeSiri {
            pushed: &pushed,
            finished: &finished,
            abort_after_push: (abort == Abort::AfterFirstPush).then_some(&flags),
            ends_after,
        };
        let chunks = relay_audio(siri, &mut rx, &flags).await.expect("relay");
        (chunks, pushed.into_inner(), finished.into_inner())
    }

    /// Siri ends once with `finish`: at the end marker, at an abort while Siri starts (before
    /// the first chunk) or while the audio is sent, and when the Apple TV ends Siri.
    #[tokio::test]
    async fn relay_audio_ends_siri_once() {
        assert_eq!((2, 2, 1), relay(Abort::No, None).await, "end marker");
        assert_eq!((0, 0, 1), relay(Abort::Before, None).await, "abort before");
        assert_eq!(
            (1, 1, 1),
            relay(Abort::AfterFirstPush, None).await,
            "abort during"
        );
        assert_eq!(
            (1, 1, 1),
            relay(Abort::No, Some(1)).await,
            "ended by the Apple TV"
        );
    }

    /// The abort ends the wait for audio: the actor drops the sender of the queue.
    #[tokio::test(start_paused = true)]
    async fn relay_audio_ends_siri_at_an_abort_in_the_wait() {
        let flags = SiriFlags::new(VoiceToken::next());
        let (tx, mut rx) = mpsc::channel::<Bytes>(SIRI_QUEUE);
        let (pushed, finished) = (AtomicU32::new(0), AtomicU32::new(0));
        let siri = FakeSiri {
            pushed: &pushed,
            finished: &finished,
            abort_after_push: None,
            ends_after: None,
        };
        let abort = async {
            tokio::task::yield_now().await;
            flags.aborted.store(true, Ordering::Relaxed);
            drop(tx);
        };
        let start = tokio::time::Instant::now();
        let (chunks, ()) = tokio::join!(relay_audio(siri, &mut rx, &flags), abort);
        assert_eq!(Some(0), chunks.ok());
        assert_eq!(1, finished.into_inner());
        assert!(start.elapsed() < SIRI_AUDIO_TIMEOUT, "not the timeout");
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
    fn end_before_audio_stops_the_start() {
        let session = |got_audio| SiriSession {
            session_id: 1,
            audio: mpsc::channel(1).0,
            flags: Arc::new(SiriFlags::new(VoiceToken::next())),
            got_audio,
        };
        let mut s = session(false);
        s.note_chunk(true);
        assert!(s.flags.no_audio.load(Ordering::Relaxed));

        let mut s = session(false);
        s.note_chunk(false);
        s.note_chunk(true);
        assert!(!s.flags.no_audio.load(Ordering::Relaxed));
    }

    /// A missing connection has the code of a refused `voice_start` without a connection.
    #[test]
    fn siri_without_connection_is_unavailable() {
        let code = |e| match siri_event("tv", "voice".into(), 1, Err(e), false) {
            AssistantEvent::Error { data, .. } => Some(data.code),
            _ => None,
        };
        for protocol in [Protocol::Companion, Protocol::Mrp] {
            let code = code(ratv::Error::NotConnected(protocol));
            assert!(
                matches!(code, Some(AssistantErrorCode::ServiceUnavailable)),
                "{code:?}"
            );
        }
        let code = code(ratv::Error::Timeout);
        assert!(
            matches!(code, Some(AssistantErrorCode::UnexpectedError)),
            "{code:?}"
        );
    }

    #[test]
    fn siri_without_audio_is_an_error() {
        let event = |chunks, quiet| match siri_event("tv", "voice".into(), 1, chunks, quiet) {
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
