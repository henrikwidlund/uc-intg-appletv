// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! The voice handler: relays the audio of a Remote to Siri in the device actor.
//!
//! Siri runs in the device actor. The handler starts the Siri session there, tells the Remote
//! to send audio when Siri listens, sends each audio chunk to the actor, and returns when the
//! actor ends the session. When the session is aborted, or the library drops the handler, the
//! actor gets a [`VoiceAbort`] and ends Siri itself.

#![cfg_attr(not(test), allow(dead_code))]

use crate::controller::VOICE_SAMPLE_RATE;
use crate::device::{AudioChunk, DeviceAddr, VoiceAbort, VoiceStart, VoiceToken};
use crate::errors::ServiceError;
use bytes::Bytes;
use log::{debug, info};
use tokio::sync::mpsc;
use uc_api::intg::{AssistantError, AssistantErrorCode, AssistantEvent};
use ucr_integration::voice::{AudioConfig, SampleFormat, VoiceError, VoiceHandler, VoiceSession};

/// Text of the error for a voice session whose device actor stopped: the device was removed or
/// changed.
const DEVICE_STOPPED: &str = "The Apple TV was removed or changed.";

/// The voice handler of the voice assistant entity of one Apple TV.
pub struct SiriVoice {
    addr: DeviceAddr,
}

impl SiriVoice {
    /// A handler that runs Siri on the device actor at `addr`.
    pub const fn new(addr: DeviceAddr) -> Self {
        Self { addr }
    }
}

impl VoiceHandler for SiriVoice {
    async fn session(&self, session: VoiceSession) -> Result<(), VoiceError> {
        relay(&self.addr, session).await
    }
}

/// Runs one voice session on the actor at `addr`, from the start of Siri to its end.
async fn relay(addr: &DeviceAddr, mut session: VoiceSession) -> Result<(), VoiceError> {
    check_audio(session.audio())?;
    let session_id = session.session_id();
    let (start, mut events) = VoiceStart::new(session_id);
    let token = start.token();
    // Queued at once, so the start reaches the actor before the audio and before the abort of
    // the guard.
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
    if let ActorEvent::End(result) = next_event(&session, &mut events).await? {
        return guard.ended(result);
    }
    session.ready().await?;

    let (mut chunks, mut bytes) = (0_u32, 0_usize);
    loop {
        tokio::select! {
            biased;
            event = events.recv() => {
                // The actor ended Siri before the end of the audio.
                if let Some(ActorEvent::End(result)) = ActorEvent::of(event) {
                    return guard.ended(result);
                }
            }
            chunk = session.next_chunk() => match chunk? {
                // The Remote can send an empty chunk. For the actor, it would end the audio.
                Some(data) if data.is_empty() => {}
                Some(data) => {
                    chunks += 1;
                    bytes += data.len();
                    addr.do_send(AudioChunk { token, data });
                }
                None => {
                    // The end marker.
                    addr.do_send(AudioChunk { token, data: Bytes::new() });
                    break;
                }
            },
        }
    }
    info!(
        "[{}] Siri session {session_id}: {chunks} chunks, {bytes} bytes, {:.2} s of audio",
        session.entity_id(),
        bytes as f64 / f64::from(VOICE_SAMPLE_RATE * 2)
    );

    loop {
        if let ActorEvent::End(result) = next_event(&session, &mut events).await? {
            return guard.ended(result);
        }
    }
}

/// Ends the Siri session on the actor with a [`VoiceAbort`] when it is dropped before the actor
/// sent the end event of the session: at each return without that event, and when the library
/// drops the handler at the session timeout or after an abort.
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
            self.addr.do_send(VoiceAbort { token });
        }
    }
}

/// An assistant event of the actor, as the handler uses it.
enum ActorEvent {
    /// Siri listens.
    Ready,
    /// The session has ended on the actor, with this result for the Remote.
    End(Result<(), VoiceError>),
}

impl ActorEvent {
    /// The event of an item of the event channel. `None` for an event that the handler does not
    /// use. A closed channel ends the session: the actor has stopped.
    fn of(event: Option<AssistantEvent>) -> Option<Self> {
        match event {
            Some(AssistantEvent::Ready { .. }) => Some(Self::Ready),
            Some(AssistantEvent::Finished { .. }) => Some(Self::End(Ok(()))),
            Some(AssistantEvent::Error { data, .. }) => Some(Self::End(Err(event_error(data)))),
            Some(_) => None,
            None => Some(Self::End(Err(VoiceError::service_unavailable(
                DEVICE_STOPPED,
            )))),
        }
    }
}

/// Waits for the next [`ActorEvent`]. Fails when the session is aborted.
async fn next_event(
    session: &VoiceSession,
    events: &mut mpsc::UnboundedReceiver<AssistantEvent>,
) -> Result<ActorEvent, VoiceError> {
    loop {
        let event = tokio::select! {
            biased;
            () = session.aborted() => return Err(VoiceError::aborted()),
            event = events.recv() => event,
        };
        if let Some(event) = ActorEvent::of(event) {
            return Ok(event);
        }
    }
}

/// Siri takes 16 kHz mono audio with signed 16-bit samples, as the entity asks for.
fn check_audio(audio: AudioConfig) -> Result<(), VoiceError> {
    if audio == AudioConfig::new(1, VOICE_SAMPLE_RATE, SampleFormat::I16) {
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
        ServiceError::NotConnected => VoiceError::service_unavailable(e.to_string()),
        ServiceError::Timeout => VoiceError::timeout(e.to_string()),
        ServiceError::InternalServerError(text)
        | ServiceError::SerializationError(text)
        | ServiceError::BadRequest(text)
        | ServiceError::NotFound(text)
        | ServiceError::NotSupported(text) => VoiceError::unexpected(text),
    }
}

/// The error for an error event of the actor.
fn event_error(data: AssistantError) -> VoiceError {
    let AssistantError { code, message } = data;
    match code {
        AssistantErrorCode::ServiceUnavailable => VoiceError::service_unavailable(message),
        AssistantErrorCode::InvalidAudio => VoiceError::invalid_audio(message),
        AssistantErrorCode::NoTextRecognized => VoiceError::no_text_recognized(message),
        AssistantErrorCode::IntentFailed => VoiceError::intent_failed(message),
        AssistantErrorCode::TtsFailed => VoiceError::tts_failed(message),
        AssistantErrorCode::Timeout => VoiceError::timeout(message),
        AssistantErrorCode::UnexpectedError => VoiceError::unexpected(message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::DeviceMsg;
    use crate::test_support::{TestDriver, WAIT_LIMIT};
    use serde_json::{Value, json};
    use std::time::Duration;
    use strum::IntoEnumIterator;
    use ucr_integration::entity::VoiceAssistant;
    use ucr_integration::setup::{SetupContext, SetupError};
    use ucr_integration::voice::VoiceErrorKind;
    use ucr_integration_testing::RemoteSimulator;

    const ENTITY: &str = "voice_assistant.test";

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

        async fn chunk(&mut self) -> AudioChunk {
            match self.next().await {
                DeviceMsg::AudioChunk(chunk) => chunk,
                other => panic!("not an audio chunk: {}", name(&other)),
            }
        }

        /// Takes the next message, a [`VoiceAbort`], and returns its token.
        async fn abort(&mut self) -> VoiceToken {
            match self.next().await {
                DeviceMsg::VoiceAbort(abort) => abort.token,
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
            DeviceMsg::AudioChunk(_) => "AudioChunk",
            _ => "another message",
        }
    }

    /// Sends an assistant event as the actor does. The handler does not read its ids.
    fn send(start: &VoiceStart, event: AssistantEvent) {
        start
            .events()
            .send(event)
            .expect("the handler reads the events");
    }

    fn ready(start: &VoiceStart) {
        let (entity_id, session_id) = (ENTITY.into(), 0);
        send(
            start,
            AssistantEvent::Ready {
                entity_id,
                session_id,
            },
        );
    }

    fn finished(start: &VoiceStart) {
        let (entity_id, session_id) = (ENTITY.into(), 0);
        send(
            start,
            AssistantEvent::Finished {
                entity_id,
                session_id,
            },
        );
    }

    fn error(start: &VoiceStart, code: AssistantErrorCode, message: &str) {
        let data = AssistantError {
            code,
            message: message.into(),
        };
        let (entity_id, session_id) = (ENTITY.into(), 0);
        send(
            start,
            AssistantEvent::Error {
                entity_id,
                session_id,
                data,
            },
        );
    }

    /// A driver with the voice assistant [`ENTITY`], whose handler sends to the returned fake
    /// actor. The test gets the handle of the driver from a setup flow.
    async fn driver() -> (TestDriver, FakeActor) {
        let (handles, mut handle) = mpsc::unbounded_channel();
        let flow = move |ctx: SetupContext| {
            let _ = handles.send(ctx.integration().clone());
            async { Ok::<(), SetupError>(()) }
        };
        let driver = TestDriver::start(|builder| builder.setup(flow)).await;
        let mut setup = driver.remote().await;
        let data = json!({ "setup_data": {} });
        let answer = setup.request("setup_driver", Some(data)).await.unwrap();
        assert_eq!(200, answer["code"], "{answer}");
        let handle = tokio::time::timeout(WAIT_LIMIT, handle.recv())
            .await
            .expect("the setup flow runs")
            .expect("a handle");
        setup.close().await;

        let (tx, rx) = mpsc::unbounded_channel();
        let audio = AudioConfig::new(1, VOICE_SAMPLE_RATE, SampleFormat::I16);
        let entity = VoiceAssistant::entity(ENTITY, "Siri").with_audio(audio);
        handle
            .add_voice_assistant(entity, SiriVoice::new(DeviceAddr::new(tx)))
            .await
            .expect("add the entity");
        (driver, FakeActor(rx))
    }

    /// Sends a `voice_start` with `params` and returns the request id.
    async fn send_voice_start(remote: &mut RemoteSimulator, params: Value) -> u32 {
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
    async fn ok_answer(remote: &mut RemoteSimulator, id: u32) {
        let answer = remote.next_message().await.unwrap();
        assert_eq!(
            (json!(id), json!(200)),
            (answer["req_id"].clone(), answer["code"].clone()),
            "{answer}"
        );
    }

    /// Sends a `voice_start` for `session_id` and checks the answer.
    async fn voice_start(remote: &mut RemoteSimulator, session_id: u32) {
        let id = send_voice_start(remote, json!({ "session_id": session_id })).await;
        ok_answer(remote, id).await;
    }

    /// The data of the next assistant event.
    async fn event(remote: &mut RemoteSimulator) -> Value {
        let event = remote.expect_event("assistant_event").await.unwrap();
        event["msg_data"].clone()
    }

    /// The type of the next assistant event, with the session id.
    async fn event_type(remote: &mut RemoteSimulator) -> (String, u64) {
        let data = event(remote).await;
        let kind = data["type"].as_str().unwrap_or_default().to_owned();
        (kind, data["session_id"].as_u64().unwrap_or_default())
    }

    /// The code and message of the next assistant event, an error.
    async fn error_event(remote: &mut RemoteSimulator) -> (String, String) {
        let data = event(remote).await;
        assert_eq!("error", data["type"], "{data}");
        let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        (text(&data["data"]["code"]), text(&data["data"]["message"]))
    }

    /// Closes the Remote and stops the driver.
    async fn stop(driver: TestDriver, remote: RemoteSimulator) {
        remote.close().await;
        driver.stop().await.expect("a clean stop");
    }

    /// The answer comes before the events. Audio after `Ready` reaches the actor in order, and
    /// the end marker ends the audio. The end event of the actor ends the session: no abort.
    #[tokio::test]
    async fn audio_after_ready_reaches_the_actor_in_order() {
        let (driver, mut actor) = driver().await;
        let mut remote = driver.remote().await;
        let id = send_voice_start(&mut remote, json!({ "session_id": 8 })).await;
        let start = actor.start(Ok(())).await;
        // Sent before the test reads the answer.
        ready(&start);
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
        // The empty chunk of the Remote is not sent: only the end marker is empty.
        for expected in [&[1_u8, 0][..], &[2, 0], &[3, 0], &[]] {
            let chunk = actor.chunk().await;
            assert_eq!(start.token(), chunk.token);
            assert_eq!(expected, &chunk.data[..]);
        }

        finished(&start);
        assert_eq!(("finished".into(), 8), event_type(&mut remote).await);
        // The handler has returned before the Remote gets the end event.
        assert!(actor.idle(), "no abort after the end event");
        stop(driver, remote).await;
    }

    /// An error event of the actor ends the session with its code and text, before and after
    /// `Ready`.
    #[tokio::test]
    async fn error_event_of_the_actor_ends_the_session() {
        let (driver, mut actor) = driver().await;
        let mut remote = driver.remote().await;

        voice_start(&mut remote, 1).await;
        let start = actor.start(Ok(())).await;
        let not_connected = "Apple TV is not connected";
        error(
            &start,
            AssistantErrorCode::ServiceUnavailable,
            not_connected,
        );
        let expected = ("SERVICE_UNAVAILABLE".into(), not_connected.into());
        assert_eq!(expected, error_event(&mut remote).await);

        voice_start(&mut remote, 2).await;
        let start = actor.start(Ok(())).await;
        ready(&start);
        assert_eq!(("ready".into(), 2), event_type(&mut remote).await);
        remote.voice_data(2, &[1, 0]).await.unwrap();
        assert_eq!(start.token(), actor.chunk().await.token);
        error(&start, AssistantErrorCode::UnexpectedError, "Timeout");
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
        let siri_needs = "Siri needs Companion or MRP";
        let refusals = [
            (
                ServiceError::ServiceUnavailable(siri_needs.into()),
                siri_needs,
            ),
            (ServiceError::NotConnected, "Apple TV is not connected"),
        ];
        for (session_id, (refusal, text)) in (1..).zip(refusals) {
            voice_start(&mut remote, session_id).await;
            actor.start(Err(refusal)).await;
            let expected = ("SERVICE_UNAVAILABLE".into(), text.into());
            assert_eq!(expected, error_event(&mut remote).await);
            assert!(actor.idle(), "no abort for a refused start");
        }
        stop(driver, remote).await;
    }

    /// A second `voice_start` of the same Remote aborts the first session. Only the new one
    /// sends events.
    #[tokio::test]
    async fn second_voice_start_of_the_same_remote_aborts_the_first() {
        let (driver, mut actor) = driver().await;
        let mut remote = driver.remote().await;
        voice_start(&mut remote, 8).await;
        let first = actor.start(Ok(())).await;
        ready(&first);
        assert_eq!(("ready".into(), 8), event_type(&mut remote).await);

        voice_start(&mut remote, 9).await;
        // The abort and the new start come from two handlers, in any order.
        let (mut aborted, mut second) = (None, None);
        while aborted.is_none() || second.is_none() {
            match actor.next().await {
                DeviceMsg::VoiceAbort(abort) => aborted = Some(abort.token),
                DeviceMsg::VoiceStart(start, reply) => {
                    let _ = reply.send(Ok(()));
                    second = Some(start);
                }
                other => panic!("unexpected message: {}", name(&other)),
            }
        }
        assert_eq!(Some(first.token()), aborted);
        let second = second.expect("the new start");

        // The first handler has returned: the end event of the aborted session goes nowhere.
        // The handler drops its receiver right after the abort, in the same poll on the
        // current-thread runtime of the test.
        assert!(first.events().is_closed());
        ready(&second);
        assert_eq!(("ready".into(), 9), event_type(&mut remote).await);
        remote.voice_end(9).await.unwrap();
        assert!(actor.chunk().await.data.is_empty(), "the end marker");
        finished(&second);
        assert_eq!(("finished".into(), 9), event_type(&mut remote).await);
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
                ready(&start);
                assert_eq!(("ready".into(), 4), event_type(&mut remote).await);
                remote.voice_data(4, &[1, 0]).await.unwrap();
                assert!(!actor.chunk().await.data.is_empty(), "{stage:?}");
            }
            if stage == Stage::End {
                remote.voice_end(4).await.unwrap();
                assert!(actor.chunk().await.data.is_empty(), "{stage:?}");
            }
            remote.close().await;
            assert_eq!(start.token(), actor.abort().await, "{stage:?}");
            assert!(actor.idle(), "{stage:?}");
        }
        driver.stop().await.expect("a clean stop");
    }

    /// A device that is removed stops its actor: the session ends with one error, before the
    /// answer to the start, and after it.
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
        ready(&start);
        assert_eq!(("ready".into(), 3), event_type(&mut remote).await);
        // The actor stops: the event channel closes without an end event.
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
        let formats = [
            json!({ "channels": 1, "sample_rate": 8000, "sample_format": "I16" }),
            json!({ "channels": 2, "sample_rate": VOICE_SAMPLE_RATE, "sample_format": "I16" }),
            json!({ "channels": 1, "sample_rate": VOICE_SAMPLE_RATE, "sample_format": "U16" }),
        ];
        for (session_id, audio_cfg) in (1..).zip(formats) {
            let params = json!({ "session_id": session_id, "audio_cfg": audio_cfg });
            let id = send_voice_start(&mut remote, params).await;
            ok_answer(&mut remote, id).await;
            assert_eq!("INVALID_AUDIO", error_event(&mut remote).await.0);
        }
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
                E::InternalServerError(_) => {
                    (E::InternalServerError("x".into()), K::Unexpected, "x")
                }
                E::SerializationError(_) => (E::SerializationError("x".into()), K::Unexpected, "x"),
                E::BadRequest(_) => (E::BadRequest("x".into()), K::Unexpected, "x"),
                E::NotFound(_) => (E::NotFound("x".into()), K::Unexpected, "x"),
                E::NotSupported(_) => (E::NotSupported("x".into()), K::Unexpected, "x"),
            };
            let error = start_error(e);
            assert_eq!((kind, text), (error.kind(), error.message()));
        }
    }

    #[test]
    fn event_error_keeps_the_code_and_the_text() {
        use AssistantErrorCode as Code;
        let cases = [
            (Code::ServiceUnavailable, VoiceErrorKind::ServiceUnavailable),
            (Code::InvalidAudio, VoiceErrorKind::InvalidAudio),
            (Code::NoTextRecognized, VoiceErrorKind::NoTextRecognized),
            (Code::IntentFailed, VoiceErrorKind::IntentFailed),
            (Code::TtsFailed, VoiceErrorKind::TtsFailed),
            (Code::Timeout, VoiceErrorKind::Timeout),
            (Code::UnexpectedError, VoiceErrorKind::Unexpected),
        ];
        for (code, kind) in cases {
            let message = "text".to_owned();
            let error = event_error(AssistantError { code, message });
            assert_eq!((kind, "text"), (error.kind(), error.message()));
        }
    }

    /// Each start has its own token, also for equal session ids of two Remotes.
    #[test]
    fn equal_session_ids_get_their_own_token() {
        let (a, _) = VoiceStart::new(9);
        let (b, _) = VoiceStart::new(9);
        assert_ne!(a.token(), b.token());
    }
}
