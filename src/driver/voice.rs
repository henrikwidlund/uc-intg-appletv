// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! The voice handler: relays the audio of a Remote to Siri in the device actor.
//!
//! Siri runs in the device actor. The handler starts the Siri session there, tells the Remote
//! to send audio when Siri listens, sends each audio chunk on the audio queue of the session,
//! and returns when the actor ends the session. While the queue is full, the handler waits, so
//! no audio is dropped. When the session is aborted, or the library drops the handler, the
//! actor gets a [`DeviceMsg::VoiceAbort`] and ends Siri itself.

use crate::device::{DEVICE_STOPPED, DeviceAddr, DeviceMsg, SiriEvent, VoiceStart, VoiceToken};
use crate::entities::voice::{VOICE_SAMPLE_RATE, siri_audio};
use crate::errors::ServiceError;
use bytes::Bytes;
use log::{debug, info};
use tokio::sync::mpsc;
use ucr_integration::voice::{AudioConfig, VoiceError, VoiceHandler, VoiceSession};

/// The voice handler of the voice assistant entity of one Apple TV.
pub struct SiriVoice {
    actor: DeviceAddr,
}

impl SiriVoice {
    /// A handler that runs Siri on the device actor at `actor`.
    pub const fn new(actor: DeviceAddr) -> Self {
        Self { actor }
    }
}

impl VoiceHandler for SiriVoice {
    async fn session(&self, session: VoiceSession) -> Result<(), VoiceError> {
        relay(&self.actor, session).await
    }
}

/// Runs one voice session on the actor at `addr`, from the start of Siri to its end.
async fn relay(addr: &DeviceAddr, mut session: VoiceSession) -> Result<(), VoiceError> {
    check_audio(session.audio())?;
    let session_id = session.session_id();
    let (start, mut events) = VoiceStart::new(session_id);
    let token = start.token();
    // Queued at once, so the start reaches the actor before the abort of the guard.
    let answer = addr.send(start);
    let guard = SiriGuard {
        addr,
        session_id,
        token: Some(token),
    };
    let answer = tokio::select! {
        biased;
        () = session.aborted() => return Err(VoiceError::aborted()),
        answer = answer => answer,
    };
    match answer {
        Ok(Ok(())) => {}
        // The actor did not start a session.
        Ok(Err(e)) => return guard.ended(Err(start_error(e))),
        Err(_) => return guard.ended(Err(VoiceError::service_unavailable(DEVICE_STOPPED))),
    }

    // The Remote sends audio after `Ready`. Before Siri listens, it would only fill the audio
    // queue of the library.
    let audio = match next_event(&session, &mut events).await? {
        SiriEvent::Ready(audio) => audio,
        SiriEvent::End(result) => return guard.ended(result),
    };
    session.ready().await?;

    let (mut chunks, mut bytes) = (0_u32, 0_usize);
    loop {
        tokio::select! {
            biased;
            event = events.recv() => {
                // The actor ended Siri before the end of the audio.
                if let SiriEvent::End(result) = event.unwrap_or_else(actor_stopped) {
                    return guard.ended(result);
                }
            }
            chunk = session.next_chunk() => match chunk? {
                // The Remote can send an empty chunk. It has no audio for Siri.
                Some(data) if data.is_empty() => {}
                Some(data) => {
                    let len = data.len();
                    match queue_chunk(&session, &mut events, &audio, data).await? {
                        Queued::Yes => {
                            chunks += 1;
                            bytes += len;
                        }
                        // The actor ends the session: its end event comes next.
                        Queued::Closed => return end_event(&session, &mut events, guard).await,
                        Queued::Ended(result) => return guard.ended(result),
                    }
                }
                None => break,
            },
        }
    }
    // The end of the audio for the actor.
    drop(audio);
    info!(
        "[{}] Siri session {session_id}: {chunks} chunks, {bytes} bytes, {:.2} s of audio",
        session.entity_id(),
        bytes as f64 / f64::from(VOICE_SAMPLE_RATE * 2)
    );
    end_event(&session, &mut events, guard).await
}

/// What [`queue_chunk`] did with its chunk.
enum Queued {
    /// The chunk is in the audio queue.
    Yes,
    /// The actor closed the audio queue: the session ends there. The chunk is dropped.
    Closed,
    /// The actor ended the session with this result. The chunk is dropped.
    Ended(Result<(), VoiceError>),
}

/// Puts `data` in the audio queue of the session. Waits while the queue is full, until the actor
/// ends the session. Fails when the session is aborted.
async fn queue_chunk(
    session: &VoiceSession,
    events: &mut mpsc::UnboundedReceiver<SiriEvent>,
    audio: &mpsc::Sender<Bytes>,
    data: Bytes,
) -> Result<Queued, VoiceError> {
    loop {
        tokio::select! {
            biased;
            () = session.aborted() => return Err(VoiceError::aborted()),
            event = events.recv() => {
                if let SiriEvent::End(result) = event.unwrap_or_else(actor_stopped) {
                    return Ok(Queued::Ended(result));
                }
            }
            place = audio.reserve() => {
                let Ok(place) = place else {
                    return Ok(Queued::Closed);
                };
                place.send(data);
                return Ok(Queued::Yes);
            }
        }
    }
}

/// Waits for the end event of the session on the actor and returns its result. Fails when the
/// session is aborted.
async fn end_event(
    session: &VoiceSession,
    events: &mut mpsc::UnboundedReceiver<SiriEvent>,
    guard: SiriGuard<'_>,
) -> Result<(), VoiceError> {
    loop {
        if let SiriEvent::End(result) = next_event(session, events).await? {
            return guard.ended(result);
        }
    }
}

/// Ends the Siri session on the actor with a [`DeviceMsg::VoiceAbort`] when it is dropped before
/// the actor sent the end event of the session: at each return without that event, and when the
/// library drops the handler at the session timeout or after an abort.
struct SiriGuard<'a> {
    addr: &'a DeviceAddr,
    /// Session id of the Remote, for the log.
    session_id: u32,
    /// `None` when the session has ended on the actor.
    token: Option<VoiceToken>,
}

impl SiriGuard<'_> {
    /// The session has ended on the actor, with `result`.
    fn ended(mut self, result: Result<(), VoiceError>) -> Result<(), VoiceError> {
        self.token = None;
        result
    }
}

impl Drop for SiriGuard<'_> {
    fn drop(&mut self) {
        if let Some(token) = self.token {
            debug!("Siri session {} aborted ({token:?})", self.session_id);
            self.addr.do_send(DeviceMsg::VoiceAbort(token));
        }
    }
}

/// The end of a session whose event channel closed: the actor has stopped.
fn actor_stopped() -> SiriEvent {
    SiriEvent::End(Err(VoiceError::service_unavailable(DEVICE_STOPPED)))
}

/// Waits for the next event of the actor, see [`actor_stopped`] for a closed channel. Fails
/// when the session is aborted.
async fn next_event(
    session: &VoiceSession,
    events: &mut mpsc::UnboundedReceiver<SiriEvent>,
) -> Result<SiriEvent, VoiceError> {
    tokio::select! {
        biased;
        () = session.aborted() => Err(VoiceError::aborted()),
        event = events.recv() => Ok(event.unwrap_or_else(actor_stopped)),
    }
}

/// Siri takes 16 kHz mono audio with signed 16-bit samples, as the entity asks for.
fn check_audio(audio: AudioConfig) -> Result<(), VoiceError> {
    if audio == siri_audio() {
        return Ok(());
    }
    Err(VoiceError::invalid_audio(format!(
        "Siri needs 16 kHz mono audio with signed 16-bit samples, not {} channel(s), {} Hz, {:?}",
        audio.channels, audio.sample_rate, audio.sample_format
    )))
}

/// The error for a `VoiceStart` that the actor refused.
fn start_error(e: ServiceError) -> VoiceError {
    // No `_` arm, so a new variant must be added to one of the arms.
    match e {
        ServiceError::ServiceUnavailable(text) => VoiceError::service_unavailable(text),
        ServiceError::NotConnected | ServiceError::TooManyWaiting => {
            VoiceError::service_unavailable(e.to_string())
        }
        ServiceError::Timeout => VoiceError::timeout(e.to_string()),
        ServiceError::BadRequest(text)
        | ServiceError::NotFound(text)
        | ServiceError::NotSupported(text) => VoiceError::unexpected(text),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{TestDriver, WAIT_LIMIT, until};
    use serde_json::{Value, json};
    use std::time::Duration;
    use strum::IntoEnumIterator;
    use ucr_integration::entity::VoiceAssistant;
    use ucr_integration::voice::{SampleFormat, VoiceErrorKind};
    use ucr_integration_testing::TestRemote;

    const ENTITY: &str = "voice_assistant.test";

    /// Own limit: longest time from the close of the Remote to the abort on the actor, when the
    /// handler sees the abort itself. Well under the 5 s after which the library drops a handler.
    const HANDLER_ABORT_LIMIT: Duration = Duration::from_secs(2);

    /// Plays the device actor: reads the messages that the handler sends.
    struct FakeActor(mpsc::UnboundedReceiver<DeviceMsg>);

    impl FakeActor {
        async fn next(&mut self) -> DeviceMsg {
            tokio::time::timeout(WAIT_LIMIT, self.0.recv())
                .await
                .expect("a message for the actor in time")
                .expect("the handler keeps the address")
        }

        /// Takes the next message, a [`VoiceStart`], and answers it with `answer`.
        async fn start(&mut self, answer: Result<(), ServiceError>) -> VoiceStart {
            match self.next().await {
                DeviceMsg::VoiceStart(start, reply) => {
                    let _ = reply.send(answer);
                    start
                }
                other => panic!("not a voice start: {}", name(&other)),
            }
        }

        /// Takes the next message, a [`DeviceMsg::VoiceAbort`], and returns its token.
        async fn abort(&mut self) -> VoiceToken {
            match self.next().await {
                DeviceMsg::VoiceAbort(token) => token,
                other => panic!("not an abort: {}", name(&other)),
            }
        }

        /// No message waits.
        fn idle(&mut self) -> bool {
            self.0.try_recv().is_err()
        }
    }

    fn name(msg: &DeviceMsg) -> &'static str {
        match msg {
            DeviceMsg::VoiceStart(..) => "VoiceStart",
            DeviceMsg::VoiceAbort(_) => "VoiceAbort",
            _ => "another message",
        }
    }

    /// Sends an event as the actor does.
    fn send(start: &VoiceStart, event: SiriEvent) {
        start
            .events()
            .send(event)
            .expect("the handler reads the events");
    }

    /// Siri listens. Returns the audio queue of the session, as the actor reads it.
    fn ready(start: &VoiceStart) -> mpsc::Receiver<Bytes> {
        ready_with(start, 8)
    }

    /// [`ready`] with an audio queue for `queue` chunks.
    fn ready_with(start: &VoiceStart, queue: usize) -> mpsc::Receiver<Bytes> {
        let (tx, rx) = mpsc::channel(queue);
        send(start, SiriEvent::Ready(tx));
        rx
    }

    /// The next chunk of the audio queue. `None` when the handler ended the audio.
    async fn chunk(audio: &mut mpsc::Receiver<Bytes>) -> Option<Bytes> {
        tokio::time::timeout(WAIT_LIMIT, audio.recv())
            .await
            .expect("audio or its end in time")
    }

    fn finished(start: &VoiceStart) {
        send(start, SiriEvent::End(Ok(())));
    }

    fn error(start: &VoiceStart, error: VoiceError) {
        send(start, SiriEvent::End(Err(error)));
    }

    /// A driver with the voice assistant [`ENTITY`], whose handler sends to the returned fake
    /// actor.
    async fn driver() -> (TestDriver, FakeActor) {
        let driver = TestDriver::start().await;
        let (tx, rx) = mpsc::unbounded_channel();
        let entity = VoiceAssistant::entity(ENTITY, "Siri").with_audio(siri_audio());
        driver
            .handle()
            .add_voice_assistant(entity, SiriVoice::new(DeviceAddr::new(tx)))
            .await
            .expect("add the entity");
        (driver, FakeActor(rx))
    }

    /// Sends a `voice_start` with `params` and returns the request id.
    async fn send_voice_start(remote: &mut TestRemote, params: Value) -> u32 {
        let command = json!({
            "entity_type": "voice_assistant",
            "entity_id": ENTITY,
            "cmd_id": "voice_start",
            "params": params
        });
        remote
            .send_request("entity_command", Some(command))
            .await
            .unwrap()
    }

    /// Checks that the next message is the OK answer to request `id`.
    async fn ok_answer(remote: &mut TestRemote, id: u32) {
        let answer = remote.next_message().await.unwrap();
        assert_eq!(
            (json!(id), json!(200)),
            (answer["req_id"].clone(), answer["code"].clone()),
            "{answer}"
        );
    }

    /// Sends a `voice_start` for `session_id` and checks the answer.
    async fn voice_start(remote: &mut TestRemote, session_id: u32) {
        let id = send_voice_start(remote, json!({ "session_id": session_id })).await;
        ok_answer(remote, id).await;
    }

    /// The data of the next assistant event.
    async fn event(remote: &mut TestRemote) -> Value {
        let event = remote.expect_event("assistant_event").await.unwrap();
        event["msg_data"].clone()
    }

    /// The type of the next assistant event, with the session id.
    async fn event_type(remote: &mut TestRemote) -> (String, u64) {
        let data = event(remote).await;
        let kind = data["type"].as_str().unwrap_or_default().to_owned();
        (kind, data["session_id"].as_u64().unwrap_or_default())
    }

    /// The code and message of the next assistant event, an error.
    async fn error_event(remote: &mut TestRemote) -> (String, String) {
        let data = event(remote).await;
        assert_eq!("error", data["type"], "{data}");
        let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        (text(&data["data"]["code"]), text(&data["data"]["message"]))
    }

    /// Closes the Remote and stops the driver.
    async fn stop(driver: TestDriver, remote: TestRemote) {
        remote.close().await;
        driver.stop().await.expect("a clean stop");
    }

    /// The answer comes before the events. Audio after `Ready` reaches the actor in order, and
    /// the end of the audio closes the queue. The end event of the actor ends the session: no
    /// abort.
    #[tokio::test]
    async fn audio_after_ready_reaches_the_actor_in_order() {
        let (driver, mut actor) = driver().await;
        let mut remote = driver.remote().await;
        let id = send_voice_start(&mut remote, json!({ "session_id": 8 })).await;
        let start = actor.start(Ok(())).await;
        // Sent before the test reads the answer.
        let mut audio = ready(&start);
        ok_answer(&mut remote, id).await;
        assert_eq!(("ready".into(), 8), event_type(&mut remote).await);

        remote
            .voice_begin(8, 1, VOICE_SAMPLE_RATE, "I16")
            .await
            .unwrap();
        for data in [&[1_u8, 0][..], &[], &[2, 0], &[3, 0]] {
            remote.voice_data(8, data).await.unwrap();
        }
        remote.voice_end(8).await.unwrap();
        // The empty chunk of the Remote is not sent.
        for expected in [&[1_u8, 0][..], &[2, 0], &[3, 0]] {
            assert_eq!(Some(expected), chunk(&mut audio).await.as_deref());
        }
        assert_eq!(None, chunk(&mut audio).await, "the end of the audio");

        finished(&start);
        assert_eq!(("finished".into(), 8), event_type(&mut remote).await);
        // The handler has returned before the Remote gets the end event.
        assert!(actor.idle(), "no abort after the end event");
        stop(driver, remote).await;
    }

    /// An error event of the actor ends the session with its kind and text, before and after
    /// `Ready`.
    #[tokio::test]
    async fn error_event_of_the_actor_ends_the_session() {
        let (driver, mut actor) = driver().await;
        let mut remote = driver.remote().await;

        voice_start(&mut remote, 1).await;
        let start = actor.start(Ok(())).await;
        let not_connected = "Apple TV is not connected";
        error(&start, VoiceError::service_unavailable(not_connected));
        let expected = ("SERVICE_UNAVAILABLE".into(), not_connected.into());
        assert_eq!(expected, error_event(&mut remote).await);

        voice_start(&mut remote, 2).await;
        let start = actor.start(Ok(())).await;
        let mut audio = ready(&start);
        assert_eq!(("ready".into(), 2), event_type(&mut remote).await);
        remote.voice_data(2, &[1, 0]).await.unwrap();
        assert!(chunk(&mut audio).await.is_some());
        error(&start, VoiceError::unexpected("Timeout"));
        let expected = ("UNEXPECTED_ERROR".into(), "Timeout".into());
        assert_eq!(expected, error_event(&mut remote).await);
        assert!(actor.idle(), "no abort after the end event");
        stop(driver, remote).await;
    }

    /// A start that the actor refuses ends the session with an error event, without an abort.
    #[tokio::test]
    async fn refused_start_ends_the_session() {
        let (driver, mut actor) = driver().await;
        let mut remote = driver.remote().await;
        voice_start(&mut remote, 1).await;
        actor.start(Err(ServiceError::NotConnected)).await;
        let expected = (
            "SERVICE_UNAVAILABLE".into(),
            "Apple TV is not connected".into(),
        );
        assert_eq!(expected, error_event(&mut remote).await);
        assert!(actor.idle(), "no abort for a refused start");
        stop(driver, remote).await;
    }

    /// Where the session is when the Remote disconnects.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Stage {
        /// The handler waits for the answer to the start.
        Answer,
        /// The handler waits for `Ready`.
        Ready,
        /// The audio is sent.
        Audio,
        /// The audio has ended, the handler waits for the end event.
        End,
    }

    /// A Remote that disconnects aborts its session at each stage: the actor gets the abort and
    /// ends Siri.
    #[tokio::test]
    async fn disconnect_aborts_the_session() {
        let (driver, mut actor) = driver().await;
        for stage in [Stage::Answer, Stage::Ready, Stage::Audio, Stage::End] {
            let mut remote = driver.remote().await;
            send_voice_start(&mut remote, json!({ "session_id": 4 })).await;
            let DeviceMsg::VoiceStart(start, reply) = actor.next().await else {
                panic!("not a voice start");
            };
            if stage != Stage::Answer {
                let _ = reply.send(Ok(()));
            }
            if matches!(stage, Stage::Audio | Stage::End) {
                let mut audio = ready(&start);
                assert_eq!(("ready".into(), 4), event_type(&mut remote).await);
                remote.voice_data(4, &[1, 0]).await.unwrap();
                assert!(chunk(&mut audio).await.is_some(), "{stage:?}");
                if stage == Stage::End {
                    remote.voice_end(4).await.unwrap();
                    assert_eq!(None, chunk(&mut audio).await, "{stage:?}");
                }
            }
            remote.close().await;
            assert_eq!(start.token(), actor.abort().await, "{stage:?}");
            assert!(actor.idle(), "{stage:?}");
        }
        driver.stop().await.expect("a clean stop");
    }

    /// A device that is removed stops its actor: the session ends with one error, before the
    /// answer to the start, after it, and after the end of the audio.
    #[tokio::test]
    async fn removed_device_ends_the_session_with_one_error() {
        let (driver, mut actor) = driver().await;
        let mut remote = driver.remote().await;
        let expected = ("SERVICE_UNAVAILABLE".to_owned(), DEVICE_STOPPED.to_owned());

        voice_start(&mut remote, 1).await;
        // The actor stops before the answer: the answer channel closes.
        drop(actor.next().await);
        assert_eq!(expected, error_event(&mut remote).await);
        assert!(actor.idle(), "no abort for a stopped actor");

        // The actor stops while Siri starts.
        voice_start(&mut remote, 2).await;
        drop(actor.start(Ok(())).await);
        assert_eq!(expected, error_event(&mut remote).await);
        assert!(actor.idle(), "no abort for a stopped actor");

        voice_start(&mut remote, 3).await;
        let start = actor.start(Ok(())).await;
        let audio = ready(&start);
        assert_eq!(("ready".into(), 3), event_type(&mut remote).await);
        // The actor stops: the audio queue and the event channel close without an end event.
        drop((audio, start));
        assert_eq!(expected, error_event(&mut remote).await);
        assert!(actor.idle(), "no abort for a stopped actor");

        // The actor stops after it got all audio.
        voice_start(&mut remote, 4).await;
        let start = actor.start(Ok(())).await;
        let mut audio = ready(&start);
        assert_eq!(("ready".into(), 4), event_type(&mut remote).await);
        remote.voice_end(4).await.unwrap();
        assert_eq!(None, chunk(&mut audio).await, "the end of the audio");
        drop(start);
        assert_eq!(expected, error_event(&mut remote).await);
        assert!(actor.idle(), "no abort for a stopped actor");
        // Time for a second end event that must not come.
        remote
            .expect_silence(Duration::from_millis(200))
            .await
            .unwrap();
        stop(driver, remote).await;
    }

    /// A session with a full audio queue of one chunk, and a handler that waits for a place in
    /// it for the second chunk. Returns the start and the queue.
    async fn full_queue(
        remote: &mut TestRemote,
        actor: &mut FakeActor,
        session_id: u32,
    ) -> (VoiceStart, mpsc::Receiver<Bytes>) {
        voice_start(remote, session_id).await;
        let start = actor.start(Ok(())).await;
        let audio = ready_with(&start, 1);
        let ready = ("ready".into(), u64::from(session_id));
        assert_eq!(ready, event_type(remote).await);
        for data in [[1, 0], [2, 0]] {
            remote.voice_data(session_id, &data).await.unwrap();
        }
        until("the first chunk in the queue", || audio.len() == 1).await;
        // Time for a message that must not come, while the handler reads the second chunk and
        // waits for a place. The test cannot see that wait, so it waits a fixed time.
        remote
            .expect_silence(Duration::from_millis(100))
            .await
            .unwrap();
        (start, audio)
    }

    /// The Remote disconnects while the audio queue is full and the handler waits for a place
    /// in it: the session is aborted, and the chunk that waited is dropped.
    #[tokio::test]
    async fn abort_with_a_full_audio_queue_ends_the_session() {
        let (driver, mut actor) = driver().await;
        let mut remote = driver.remote().await;
        let (start, mut audio) = full_queue(&mut remote, &mut actor, 6).await;
        let closed = std::time::Instant::now();
        remote.close().await;
        assert_eq!(start.token(), actor.abort().await);
        // The handler ends its wait itself. The library would drop a handler that still waits
        // 5 s after the abort (`ABORT_GRACE` in its `voice/session.rs`).
        assert!(
            closed.elapsed() < HANDLER_ABORT_LIMIT,
            "{:?}",
            closed.elapsed()
        );
        assert_eq!(Some(&[1_u8, 0][..]), chunk(&mut audio).await.as_deref());
        assert_eq!(None, chunk(&mut audio).await, "the second chunk is dropped");
        assert!(actor.idle());
        driver.stop().await.expect("a clean stop");
    }

    /// The actor ends the session while the audio queue is full and the handler waits for a
    /// place in it: with the end event, and with a closed queue before the end event.
    #[tokio::test]
    async fn actor_end_with_a_full_audio_queue_ends_the_session() {
        let (driver, mut actor) = driver().await;
        let mut remote = driver.remote().await;

        let (start, _audio) = full_queue(&mut remote, &mut actor, 1).await;
        error(&start, VoiceError::unexpected("Timeout"));
        let expected = ("UNEXPECTED_ERROR".into(), "Timeout".into());
        assert_eq!(expected, error_event(&mut remote).await);

        let (start, audio) = full_queue(&mut remote, &mut actor, 2).await;
        // The session future of the actor has ended: the end event comes after it.
        drop(audio);
        // Time for a message that must not come, while the handler sees the closed queue before
        // the end event. The test cannot see that, so it waits a fixed time.
        remote
            .expect_silence(Duration::from_millis(100))
            .await
            .unwrap();
        finished(&start);
        assert_eq!(("finished".into(), 2), event_type(&mut remote).await);
        assert!(actor.idle(), "no abort after the end event");
        stop(driver, remote).await;
    }

    /// The library drops a handler at the session timeout: the drop still ends Siri.
    #[tokio::test]
    async fn dropped_handler_aborts_the_session() {
        let (driver, mut actor) = driver().await;
        let mut remote = driver.remote().await;
        // Own limit: a session timeout of 1 s, so that the library drops the handler soon.
        let params = json!({ "session_id": 3, "timeout": 1 });
        let id = send_voice_start(&mut remote, params).await;
        ok_answer(&mut remote, id).await;
        // Siri does not start: no `Ready`.
        let start = actor.start(Ok(())).await;
        assert_eq!(start.token(), actor.abort().await);
        assert_eq!("TIMEOUT", error_event(&mut remote).await.0);
        stop(driver, remote).await;
    }

    /// A session with audio that Siri cannot take ends with an error. The actor gets nothing.
    #[tokio::test]
    async fn audio_that_siri_cannot_take_is_refused() {
        let (driver, mut actor) = driver().await;
        let mut remote = driver.remote().await;
        let audio_cfg = json!({ "channels": 1, "sample_rate": 8000, "sample_format": "I16" });
        let params = json!({ "session_id": 1, "audio_cfg": audio_cfg });
        let id = send_voice_start(&mut remote, params).await;
        ok_answer(&mut remote, id).await;
        assert_eq!("INVALID_AUDIO", error_event(&mut remote).await.0);
        assert!(actor.idle(), "no message for the actor");
        stop(driver, remote).await;
    }

    #[test]
    fn audio_check() {
        let audio = |channels, rate, format| check_audio(AudioConfig::new(channels, rate, format));
        assert_eq!(Ok(()), audio(1, 16_000, SampleFormat::I16));
        let error = audio(2, 16_000, SampleFormat::I16).unwrap_err();
        assert_eq!(VoiceErrorKind::InvalidAudio, error.kind());
        assert_eq!(
            "Siri needs 16 kHz mono audio with signed 16-bit samples, not 2 channel(s), 16000 Hz, I16",
            error.message()
        );
        assert!(audio(1, 16_000, SampleFormat::U16).is_err());
        assert!(audio(1, 44_100, SampleFormat::I16).is_err());
    }

    #[test]
    fn start_error_kinds() {
        use ServiceError as E;
        use VoiceErrorKind as K;
        for e in ServiceError::iter() {
            // A variant with a text gets the text "x", which the error keeps.
            let (e, kind, text) = match e {
                E::ServiceUnavailable(_) => (
                    E::ServiceUnavailable("x".into()),
                    K::ServiceUnavailable,
                    "x",
                ),
                E::NotConnected => (e, K::ServiceUnavailable, "Apple TV is not connected"),
                E::Timeout => (e, K::Timeout, "Timeout"),
                E::TooManyWaiting => (
                    e,
                    K::ServiceUnavailable,
                    "Too many commands are waiting for the Apple TV",
                ),
                E::BadRequest(_) => (E::BadRequest("x".into()), K::Unexpected, "x"),
                E::NotFound(_) => (E::NotFound("x".into()), K::Unexpected, "x"),
                E::NotSupported(_) => (E::NotSupported("x".into()), K::Unexpected, "x"),
            };
            let error = start_error(e);
            assert_eq!((kind, text), (error.kind(), error.message()));
        }
    }
}
