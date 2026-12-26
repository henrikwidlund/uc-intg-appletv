// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Siri voice sessions.

use super::connect::{JoinWait, connect_ended};
use super::run::not_connected;
use super::{AppleTvActor, Ctx, IntoSpan, PAIRING_INVALID};
use crate::config_store::SiriMode;
use crate::device::{DeviceStatus, SiriEvent, VoiceStart, VoiceToken};
use crate::errors::ServiceError;
use bytes::Bytes;
use log::{debug, info, warn};
use ratv::companion::AttentionState;
use ratv::{AppleTv, Protocol};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::{Notify, mpsc};
use ucr_integration::voice::VoiceError;

/// Siri ends if no audio arrives in this time.
const SIRI_AUDIO_TIMEOUT: Duration = Duration::from_secs(10);
/// Audio chunks that wait to be sent to Siri. The voice handler waits while the queue is full.
/// The Remote sends audio after `Ready`, which comes after the start of Siri.
const SIRI_QUEUE: usize = 256;
/// Longest wait for the session before to end.
const SIRI_WAIT: Duration = Duration::from_secs(15);
/// Text of the error for a Siri session that did not start Siri, because the connection closed
/// for a disconnect, or a reconnect for a new configuration came, while it waited for the connect
/// or for the session before. Also for a session whose connection closed while Siri started,
/// while the Apple TV woke up or before the first audio chunk was sent to Siri.
const SIRI_CLOSED: &str = "The connection to the Apple TV closed before Siri started";
/// Longest wait for a sleeping Apple TV to be awake, from the failed start of Siri. The wake
/// key is sent in this time.
const SIRI_WAKE_WAIT: Duration = Duration::from_secs(15);
/// Text of the error for a Siri session whose Apple TV was asleep and was not awake in
/// [`SIRI_WAKE_WAIT`], or was asleep again at the second start of Siri.
const SIRI_NOT_AWAKE: &str = "Apple TV did not wake up in time for Siri";

pub(super) struct SiriSession {
    /// Session id of the Remote, for the log.
    session_id: u32,
    /// Shared with the future that runs the session.
    flags: Arc<SiriFlags>,
    /// Whether the session waits for the connect or the MRP join. A close keeps a session that
    /// waits, see [`AppleTvActor::drop_siri_at_close`].
    stage: ConnectStage,
}

impl SiriSession {
    /// The session waits for the connect or the MRP join.
    const fn waits_for_connect(&self) -> bool {
        matches!(self.stage, ConnectStage::Waits)
    }
}

/// Whether a Siri session waits for the connect, see [`SiriSession::stage`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConnectStage {
    /// The session waits for the connect or the MRP join.
    Waits,
    /// The session is past the connect wait. It can still wait for the session before or for
    /// the Apple TV to wake.
    Past,
}

/// State of a Siri session that the actor sets and the session future reads.
pub(super) struct SiriFlags {
    token: VoiceToken,
    /// Set when a newer session replaces this one.
    replaced: AtomicBool,
    /// Set by the session future after each wait before the start (for the connect, for the
    /// session before, for the Apple TV to wake), when in the wait the connection closed for a
    /// [`Disconnect`], or a reconnect for a new configuration came. The connection can then be
    /// another one than the session was started for. See [`AppleTvActor::closes`].
    ///
    /// [`Disconnect`]: crate::device::DeviceMsg::Disconnect
    closed: AtomicBool,
    /// Set by a [`VoiceAbort`]. Siri is then not started, or it ends before the next audio
    /// chunk.
    ///
    /// [`VoiceAbort`]: crate::device::DeviceMsg::VoiceAbort
    aborted: AtomicBool,
    /// Notified when the actor lets go of the session, see [`Self::let_go`].
    let_go: Notify,
    /// Notified when the Apple TV tells that it stopped listening, see
    /// [`AppleTvActor::siri_endpoint`].
    endpoint: Notify,
    /// Notified when the power state is set or Companion closes, see
    /// [`AppleTvActor::siri_power_changed`].
    power: Notify,
}

impl SiriFlags {
    const fn new(token: VoiceToken) -> Self {
        Self {
            token,
            replaced: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            aborted: AtomicBool::new(false),
            let_go: Notify::const_new(),
            endpoint: Notify::const_new(),
            power: Notify::const_new(),
        }
    }

    /// The actor lets go of the session. Sets the flag of `why` and ends the wait of
    /// [`start_awake`] for the awake state and the wait of [`relay_audio`] for audio.
    fn let_go(&self, why: SiriDrop) {
        match why {
            SiriDrop::Replaced => self.replaced.store(true, Ordering::Relaxed),
            SiriDrop::Aborted => self.aborted.store(true, Ordering::Relaxed),
            SiriDrop::Done => {}
        }
        // Kept until `start_awake` or `relay_audio` waits, if none of them waits now.
        self.let_go.notify_one();
    }

    fn aborted(&self) -> bool {
        self.aborted.load(Ordering::Relaxed)
    }

    /// [`Self::no_start`] for the session future, after each wait before the start. Sets
    /// `closed` first, if `counter` ([`AppleTvActor::closes`]) is not at `closes`.
    fn no_start_after_wait(&self, counter: &AtomicU64, closes: u64) -> Option<NoStart> {
        if counter.load(Ordering::Relaxed) != closes {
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
}

/// How far a Siri session came, as its future returns it.
#[derive(Debug)]
enum SiriRun {
    /// Siri was not started.
    NotStarted(NoStart),
    /// The connection closed while Siri started, while the Apple TV woke up or before the first
    /// audio chunk was sent, with the error.
    StartClosed(ratv::Error),
    /// The Apple TV was asleep and was not awake in [`SIRI_WAKE_WAIT`], or was asleep again at
    /// the second start, with the error.
    NotAwake(ratv::Error),
    /// Siri was started and has ended, with the number of audio chunks sent to the Apple TV.
    Sent(u32),
}

/// Why the actor lets go of its Siri session, see [`AppleTvActor::drop_siri`].
#[derive(Clone, Copy)]
pub(super) enum SiriDrop {
    /// A newer session takes its place. A session that waits does not start Siri.
    Replaced,
    /// A [`VoiceAbort`] came. A session that waits does not start Siri.
    ///
    /// [`VoiceAbort`]: crate::device::DeviceMsg::VoiceAbort
    Aborted,
    /// The session ended, or the connection closed or the actor stops while the session is
    /// past its connect wait. A close keeps a session that waits for the connect, see
    /// [`AppleTvActor::drop_siri_at_close`]. A session that waits for the session before goes
    /// on to the start of Siri, see [`SiriFlags::closed`] for when it does not. A session that
    /// waits for the Apple TV to wake does not start Siri, see [`start_awake`].
    Done,
}

impl AppleTvActor {
    /// Result of a Siri session with `flags` for the Remote, see [`siri_result`].
    fn siri_end(
        &self,
        session_id: u32,
        run: Result<SiriRun, ratv::Error>,
        flags: &SiriFlags,
    ) -> Result<(), VoiceError> {
        // No audio is not an error for a session that the Remote does not wait for.
        let quiet = flags.replaced.load(Ordering::Relaxed) || flags.aborted();
        let auth_error = self.status == DeviceStatus::AuthError;
        siri_result(&self.cfg.name, session_id, run, quiet, auth_error)
    }

    /// Let go of the Siri session. Every path that ends or replaces the session calls this,
    /// except the stop of the actor for a session that waits for the connect: that session ends
    /// with the actor. A replaced or aborted session is told so. A session that sends audio takes
    /// no new audio and ends Siri after the audio in its queue. An aborted session drops that
    /// audio, and so does a session at the end of listening on the Apple TV.
    pub(super) fn drop_siri(&mut self, why: SiriDrop) -> Option<SiriSession> {
        let siri = self.siri.take()?;
        siri.flags.let_go(why);
        Some(siri)
    }

    /// [`Self::drop_siri`] with [`SiriDrop::Done`] at a close of the connection. Keeps a session
    /// that waits for the connect: it goes on with the next connect, or ends when its wait ends.
    pub(super) fn drop_siri_at_close(&mut self) {
        if !self
            .siri
            .as_ref()
            .is_some_and(SiriSession::waits_for_connect)
        {
            self.drop_siri(SiriDrop::Done);
        }
    }

    /// The wait for the connect of the session with `flags` has ended. A newer session keeps
    /// its stage.
    fn siri_connect_wait_ended(&mut self, flags: &Arc<SiriFlags>) {
        if let Some(siri) = self.siri.as_mut()
            && Arc::ptr_eq(&siri.flags, flags)
        {
            siri.stage = ConnectStage::Past;
        }
    }

    /// The Apple TV tells that it stopped listening. Tells each session whose future runs.
    pub(super) fn siri_endpoint(&self) {
        debug!("[{}] Siri endpoint from the Apple TV", self.cfg.name);
        for flags in &self.siri_running {
            // Kept until `relay_audio` waits, if it does not wait now.
            flags.endpoint.notify_one();
        }
    }

    /// The power state was set, or Companion closed. Tells each session whose future runs.
    pub(super) fn siri_power_changed(&self) {
        for flags in &self.siri_running {
            // Kept until `start_awake` waits, if it does not wait now.
            flags.power.notify_one();
        }
    }

    /// Replaces the Siri session. `stage` tells whether it waits for the connect. Returns the
    /// flags of the new one.
    fn new_siri_session(
        &mut self,
        token: VoiceToken,
        session_id: u32,
        stage: ConnectStage,
    ) -> Arc<SiriFlags> {
        if let Some(old) = self.drop_siri(SiriDrop::Replaced) {
            info!(
                "[{}] Siri session {} replaced by {session_id}",
                self.cfg.name, old.session_id
            );
        }
        let flags = Arc::new(SiriFlags::new(token));
        self.siri_running.push(flags.clone());
        self.siri = Some(SiriSession {
            session_id,
            flags: flags.clone(),
            stage,
        });
        flags
    }

    /// Starts a Siri session. The session sends its events on `msg.events`, see [`VoiceStart`].
    pub(super) fn voice_start(
        &mut self,
        msg: VoiceStart,
        ctx: &mut Ctx<Self>,
    ) -> Result<(), ServiceError> {
        let VoiceStart {
            token,
            session_id,
            events,
        } = msg;
        self.connect_for_command(ctx);
        // After a close for a `Disconnect` or a reconnect for a new configuration, the session
        // does not start Siri. A `Connect` in the wait of a `Disconnect` keeps the connection,
        // and the session goes on.
        let closes = self.close_count();
        let counter = self.closes.clone();
        let mode = self.cfg.siri_mode;
        // For the log lines of the wake.
        let name = self.cfg.name.clone();
        // The voice button can wake the Remote. Siri then starts when the connect has ended.
        // When it fails and the driver connects again at once, Siri starts after that connect.
        let connecting = self.running_connect();
        let stage = if connecting.is_some() {
            ConnectStage::Waits
        } else {
            let tv = self.tv.as_ref().ok_or_else(|| not_connected(self.status))?;
            if !siri_available(tv, mode) {
                return Err(ServiceError::ServiceUnavailable(siri_needs(mode).into()));
            }
            ConnectStage::Past
        };
        let flags = self.new_siri_session(token, session_id, stage);

        debug!(
            "[{}] Siri session {session_id}: mode {}",
            self.cfg.name,
            mode.label()
        );
        let ready_events = events.clone();
        let lock = self.siri_lock.clone();
        let ended = flags.clone();
        let fut = move |tv: Option<AppleTv>| async move {
            let no_start = || flags.no_start_after_wait(&counter, closes);
            // Closed, replaced or aborted during the wait for the connect.
            if let Some(no) = no_start() {
                return Ok(SiriRun::NotStarted(no));
            }
            // The error of ratv `start_siri` when no protocol is open.
            let tv = tv.ok_or(ratv::Error::NotConnected(Protocol::Companion))?;
            // ratv allows one session. The session before ends after its audio is sent.
            let _active = tokio::time::timeout(SIRI_WAIT, lock.lock_owned())
                .await
                .map_err(|_| ratv::Error::SiriActive)?;
            // The same during the wait for the session before.
            if let Some(no) = no_start() {
                return Ok(SiriRun::NotStarted(no));
            }
            let device = TvSiri { tv: &tv, mode };
            let siri = match start_awake(&device, &flags, &no_start, &name, session_id).await {
                Ok(siri) => siri,
                Err(end) => return end,
            };
            // The queue closes when this future ends. A handler that is gone drops the sender,
            // which ends the audio.
            let (audio, mut rx) = mpsc::channel(SIRI_QUEUE);
            let _ = ready_events.send(SiriEvent::Ready(audio));
            relay_audio(siri, &mut rx, &flags).await
        };
        // Siri over MRP needs MRP. Over Companion it starts after the short join wait.
        let join_wait = if mode == SiriMode::Mrp {
            JoinWait::Full
        } else {
            JoinWait::Deadline
        };
        ctx.spawn(connect_ended(connecting, join_wait), move |(), act, ctx| {
            act.siri_connect_wait_ended(&ended);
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
                let result = act.siri_end(session_id, result, &ended);
                let _ = events.send(SiriEvent::End(result));
            });
        });
        Ok(())
    }
}

/// What [`relay_audio`] needs of a running Siri. Tests use a fake.
trait SiriAudio {
    async fn push_pcm(&mut self, pcm: &[i16]) -> Result<(), ratv::Error>;
    fn ended(&self) -> bool;
    /// The Apple TV tells on this path when it stops listening (Companion).
    fn has_endpoint(&self) -> bool;
    async fn finish(self) -> Result<(), ratv::Error>;
}

impl SiriAudio for ratv::Siri {
    async fn push_pcm(&mut self, pcm: &[i16]) -> Result<(), ratv::Error> {
        Self::push_pcm(self, pcm).await
    }

    fn ended(&self) -> bool {
        Self::ended(self)
    }

    fn has_endpoint(&self) -> bool {
        matches!(self, Self::Companion(_))
    }

    async fn finish(self) -> Result<(), ratv::Error> {
        Self::finish(self).await
    }
}

/// Sends the audio of `rx` to `siri` until the end of the audio (the sender is dropped), a
/// [`VoiceAbort`], the audio timeout, the end of listening on the Apple TV
/// ([`SiriFlags::endpoint`]) or a Menu key press that ended Siri. When the actor lets go of the
/// session, the queue is closed: the voice handler cannot add audio, and the audio in the queue
/// is still sent. After a [`VoiceAbort`] and after the end of listening, the audio in the queue
/// is dropped. The end of listening counts only after the first chunk was sent, and only when
/// `siri` has it ([`SiriAudio::has_endpoint`]). After the audio, ends Siri with `finish`. On a
/// push error, Siri is released when it is dropped. Returns [`SiriRun::Sent`] with the number of
/// audio chunks sent. An error of `siri` before the first chunk was sent is an error of the
/// start, see [`start_result`].
///
/// [`VoiceAbort`]: crate::device::DeviceMsg::VoiceAbort
async fn relay_audio(
    mut siri: impl SiriAudio,
    rx: &mut mpsc::Receiver<Bytes>,
    flags: &SiriFlags,
) -> Result<SiriRun, ratv::Error> {
    let mut pcm = Vec::new();
    let mut chunks = 0_u32;
    let mut open = true;
    let has_endpoint = siri.has_endpoint();
    loop {
        let chunk = tokio::select! {
            // The let go comes first, so it is seen also while audio keeps coming.
            biased;
            () = flags.let_go.notified(), if open => {
                // `recv` gives the audio in the queue, and the chunks that the voice handler
                // has a place for, then `None`.
                rx.close();
                open = false;
                // An aborted session drops this audio.
                if flags.aborted() {
                    break;
                }
                continue;
            }
            () = flags.endpoint.notified(), if has_endpoint => {
                // Ignored before the first chunk: most likely a late signal of the session
                // before.
                if chunks == 0 {
                    continue;
                }
                break;
            }
            chunk = tokio::time::timeout(SIRI_AUDIO_TIMEOUT, rx.recv()) => chunk,
        };
        match chunk {
            // The abort can come while the chunk waits in the queue.
            Ok(Some(chunk)) if !flags.aborted() => {
                pcm.clear();
                pcm.extend(
                    chunk
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|b| i16::from_le_bytes(*b)),
                );
                if let Err(e) = siri.push_pcm(&pcm).await {
                    return audio_error(e, chunks);
                }
                chunks += 1;
                // A Menu key press over Companion ended Siri.
                if siri.ended() {
                    break;
                }
            }
            // End of audio, abort or timeout.
            _ => break,
        }
    }
    match siri.finish().await {
        Ok(()) => Ok(SiriRun::Sent(chunks)),
        Err(e) => audio_error(e, chunks),
    }
}

/// Result of a Siri session whose audio or `finish` failed with `e` after `chunks` chunks were
/// sent. With no chunk sent it is an error of the start, see [`start_result`].
const fn audio_error(e: ratv::Error, chunks: u32) -> Result<SiriRun, ratv::Error> {
    if chunks == 0 { start_result(e) } else { Err(e) }
}

/// The protocol that `mode` needs for Siri is connected.
pub(super) fn siri_available(tv: &AppleTv, mode: SiriMode) -> bool {
    siri_open(mode, |p| tv.is_open(p))
}

/// [`siri_available`] with `is_open` for the open protocols.
fn siri_open(mode: SiriMode, is_open: impl Fn(Protocol) -> bool) -> bool {
    match mode {
        SiriMode::Auto => is_open(Protocol::Companion) || is_open(Protocol::Mrp),
        SiriMode::Mrp => is_open(Protocol::Mrp),
    }
}

/// Error text when [`siri_available`] is false for `mode`.
const fn siri_needs(mode: SiriMode) -> &'static str {
    match mode {
        SiriMode::Auto => "Siri needs Companion or MRP",
        SiriMode::Mrp => "Siri needs MRP (Siri mode: MRP only)",
    }
}

/// What [`start_awake`] needs of the Apple TV. Tests use a fake.
trait SiriDevice {
    /// The Siri that a start returns.
    type Siri;
    async fn start_siri(&self) -> Result<Self::Siri, ratv::Error>;
    /// Sends the wake key. The awake state comes later.
    async fn turn_on(&self) -> Result<(), ratv::Error>;
    /// The last power state, without a request.
    fn power(&self) -> AttentionState;
    fn companion_open(&self) -> bool;
}

/// The Apple TV with the Siri mode of its configuration.
struct TvSiri<'a> {
    tv: &'a AppleTv,
    mode: SiriMode,
}

impl SiriDevice for TvSiri<'_> {
    type Siri = ratv::Siri;

    /// Starts Siri on the path of the mode.
    async fn start_siri(&self) -> Result<ratv::Siri, ratv::Error> {
        match self.mode {
            SiriMode::Auto => self.tv.start_siri().await,
            SiriMode::Mrp => {
                let mrp = self
                    .tv
                    .mrp()
                    .ok_or(ratv::Error::NotConnected(Protocol::Mrp))?;
                mrp.start_siri().await.map(ratv::Siri::Mrp)
            }
        }
    }

    async fn turn_on(&self) -> Result<(), ratv::Error> {
        self.tv.turn_on().await
    }

    fn power(&self) -> AttentionState {
        self.tv.last_power_state()
    }

    fn companion_open(&self) -> bool {
        self.tv.is_open(Protocol::Companion)
    }
}

/// How the wake of [`start_awake`] ended.
enum Wake {
    /// The Apple TV is awake.
    Awake,
    /// The wake key failed, with the error.
    Failed(ratv::Error),
    /// Companion is not open.
    Closed,
    /// The actor let go of the session.
    LetGo,
    /// [`SIRI_WAKE_WAIT`] has passed.
    Late,
}

/// Starts Siri on `tv`. When the start fails because the Apple TV is asleep, wakes it, waits
/// until it is awake and starts Siri one more time. The wake and the wait take at most
/// [`SIRI_WAKE_WAIT`] together; a let go of the session ([`SiriFlags::let_go`]) ends them, and
/// Siri is then not started. Awake is a power state that is on: an unknown state does not
/// count. `no_start` is asked after each wait. `name` and `session_id` are for the log.
///
/// Returns the Siri, or the result of the session that did not start it: a closed connection
/// is [`SiriRun::StartClosed`], an Apple TV that is not awake is [`SiriRun::NotAwake`], and
/// other start errors stay errors, see [`start_result`].
async fn start_awake<D: SiriDevice>(
    tv: &D,
    flags: &SiriFlags,
    no_start: &impl Fn() -> Option<NoStart>,
    name: &str,
    session_id: u32,
) -> Result<D::Siri, Result<SiriRun, ratv::Error>> {
    let asleep = match tv.start_siri().await {
        Ok(siri) => return Ok(siri),
        Err(e @ ratv::Error::SiriAsleep) => e,
        Err(e) => return Err(start_result(e)),
    };
    let since = tokio::time::Instant::now();
    // Closed, replaced or aborted during the start.
    if let Some(no) = no_start() {
        return Err(Ok(SiriRun::NotStarted(no)));
    }
    let wake = async {
        info!("[{name}] Siri session {session_id}: Apple TV is asleep, waking it");
        if let Err(e) = tv.turn_on().await {
            return Wake::Failed(e);
        }
        loop {
            if !tv.companion_open() {
                return Wake::Closed;
            }
            if tv.power().is_on() {
                return Wake::Awake;
            }
            flags.power.notified().await;
        }
    };
    let wake = tokio::select! {
        biased;
        () = flags.let_go.notified() => Wake::LetGo,
        () = tokio::time::sleep_until(since + SIRI_WAKE_WAIT) => Wake::Late,
        wake = wake => wake,
    };
    match wake {
        Wake::Awake => {}
        Wake::Failed(e) if e.is_closed() || !tv.companion_open() => {
            return Err(Ok(SiriRun::StartClosed(e)));
        }
        Wake::Failed(e) => return Err(Ok(SiriRun::NotAwake(e))),
        Wake::Closed => return Err(Ok(SiriRun::StartClosed(ratv::Error::Closed))),
        // A let go with no reason for `no_start`: the connection closed.
        Wake::LetGo => {
            return Err(Ok(no_start().map_or(
                SiriRun::StartClosed(ratv::Error::Closed),
                SiriRun::NotStarted,
            )));
        }
        Wake::Late => return Err(Ok(SiriRun::NotAwake(asleep))),
    }
    info!(
        "[{name}] Siri session {session_id}: Apple TV is awake after {} ms",
        since.elapsed().as_millis()
    );
    // Closed, replaced or aborted during the wake.
    if let Some(no) = no_start() {
        return Err(Ok(SiriRun::NotStarted(no)));
    }
    match tv.start_siri().await {
        Ok(siri) => Ok(siri),
        Err(e @ ratv::Error::SiriAsleep) => Err(Ok(SiriRun::NotAwake(e))),
        Err(e) => Err(start_result(e)),
    }
}

/// Result of a Siri session whose start failed with `e`. A closed connection is
/// [`SiriRun::StartClosed`]; other errors stay errors.
const fn start_result(e: ratv::Error) -> Result<SiriRun, ratv::Error> {
    if e.is_closed() {
        Ok(SiriRun::StartClosed(e))
    } else {
        Err(e)
    }
}

/// Result of a Siri session for the Remote. `quiet`: the session was replaced or aborted, so no
/// audio is not an error. `auth_error`: the connect failed on the pairing, so a missing
/// connection gets the [`PAIRING_INVALID`] text.
fn siri_result(
    name: &str,
    session_id: u32,
    run: Result<SiriRun, ratv::Error>,
    quiet: bool,
    auth_error: bool,
) -> Result<(), VoiceError> {
    match run {
        Ok(SiriRun::NotStarted(NoStart::Closed)) => {
            info!("[{name}] Siri session {session_id} not started: connection closed");
            Err(VoiceError::service_unavailable(SIRI_CLOSED))
        }
        // The same code and text as a close before the start.
        Ok(SiriRun::StartClosed(e)) => {
            warn!("[{name}] Siri failed: {e}");
            Err(VoiceError::service_unavailable(SIRI_CLOSED))
        }
        Ok(SiriRun::NotAwake(e)) => {
            warn!("[{name}] Siri failed: {e}");
            Err(VoiceError::service_unavailable(SIRI_NOT_AWAKE))
        }
        // ratv returns `SiriNoAudio` from `finish` when no audio was pushed. No audio is an
        // error, unless a newer session replaced this one or it was aborted.
        Ok(SiriRun::Sent(0)) | Err(ratv::Error::SiriNoAudio) => {
            if quiet {
                return Ok(());
            }
            warn!("[{name}] Siri session {session_id}: no audio from the Remote");
            Err(VoiceError::unexpected("No audio from the Remote"))
        }
        // Siri got audio, or the Remote does not wait for a session that did not start Siri.
        Ok(SiriRun::Sent(_) | SiriRun::NotStarted(NoStart::Replaced | NoStart::Aborted)) => Ok(()),
        Err(e @ ratv::Error::SiriDisabled) => {
            warn!("[{name}] Siri failed: {e}");
            Err(VoiceError::service_unavailable(
                "Siri is off on the Apple TV: Settings > General > Siri",
            ))
        }
        // Seen on MRP when Siri is off on the Apple TV.
        Err(e @ ratv::Error::SiriNotRecording) => {
            warn!("[{name}] Siri failed: {e}. Is Siri on in the Apple TV settings?");
            Err(VoiceError::service_unavailable(
                "Apple TV did not start listening, check that Siri is on: Settings > General > \
                 Siri",
            ))
        }
        // A protocol that Siri needs is not open. Companion: no protocol is open, from ratv
        // `start_siri`, or no handle. The code is the same as for a refused `voice_start`
        // without a connection.
        Err(e @ ratv::Error::NotConnected(protocol)) => {
            warn!("[{name}] Siri failed: {e}");
            Err(if auth_error {
                VoiceError::service_unavailable(PAIRING_INVALID)
            } else if protocol == Protocol::Companion {
                VoiceError::service_unavailable("Apple TV is not connected")
            } else {
                VoiceError::service_unavailable(e.to_string())
            })
        }
        Err(e) => {
            warn!("[{name}] Siri failed: {e}");
            Err(VoiceError::unexpected(e.to_string()))
        }
    }
}

impl AppleTvActor {
    /// See [`VoiceAbort`].
    ///
    /// [`VoiceAbort`]: crate::device::DeviceMsg::VoiceAbort
    pub(super) fn voice_abort(&mut self, token: VoiceToken) {
        if let Some(siri) = &self.siri
            && siri.flags.token == token
        {
            info!(
                "[{}] Siri session {} aborted",
                self.cfg.name, siri.session_id
            );
            self.drop_siri(SiriDrop::Aborted);
        } else if let Some(flags) = self.siri_running.iter().find(|f| f.token == token) {
            // The actor let go of the session, and its future still runs.
            info!(
                "[{}] Siri session {token:?} aborted after the actor let go of it",
                self.cfg.name
            );
            flags.aborted.store(true, Ordering::Relaxed);
        } else {
            debug!("[{}] abort of ended Siri session {token:?}", self.cfg.name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::actor::tests::{
        Run, RunCtx, SiriEvents, Step, end_connect, idle_actor, local, new_address,
        status_and_want, step,
    };
    use crate::device::{DeviceAddr, DeviceMsg};
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicU32;
    use std::task::{Context, Poll, Waker};
    use ucr_integration::voice::VoiceErrorKind;

    #[test]
    fn siri_needs_names_the_protocol_of_the_mode() {
        assert_eq!("Siri needs Companion or MRP", siri_needs(SiriMode::Auto));
        assert!(!siri_needs(SiriMode::Mrp).contains("Companion"));
        assert!(siri_needs(SiriMode::Mrp).contains(SiriMode::Mrp.label()));
    }

    /// With Companion only, Siri can start in the Auto mode and not in the MRP mode. With MRP,
    /// both modes can start it.
    #[test]
    fn siri_mode_picks_the_protocol() {
        let companion = |p| p == Protocol::Companion;
        assert!(siri_open(SiriMode::Auto, companion));
        assert!(!siri_open(SiriMode::Mrp, companion));
        for mode in [SiriMode::Auto, SiriMode::Mrp] {
            assert!(siri_open(mode, |p| p == Protocol::Mrp), "{mode:?}");
            assert!(!siri_open(mode, |_| false), "{mode:?}");
        }
    }

    /// An actor that shows a connect, and a voice start with session id 5 that waits for it.
    /// The connect itself is stopped: the test ends the connect.
    async fn waiting_voice_start(name: &str) -> (DeviceAddr, SiriEvents, VoiceToken) {
        let actor = idle_actor(name);
        let (events, tx) = SiriEvents::new();
        let token = VoiceToken::next();
        let start = VoiceStart {
            token,
            session_id: 5,
            events: tx,
        };
        actor.send(start).await.unwrap().expect("accepted");
        let connecting = actor
            .send(RunCtx(|act: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                let connect = act.timers.connect.take().expect("a running connect");
                ctx.cancel(connect);
                (act.status, act.want, act.siri.is_some())
            }))
            .await
            .unwrap();
        assert_eq!((DeviceStatus::Connecting, true, true), connecting);
        (actor, events, token)
    }

    /// The one event of the session.
    async fn one_event(events: &mut SiriEvents) -> String {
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
            assert_eq!(vec![VoiceErrorKind::ServiceUnavailable], events.errors());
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
            assert_eq!(vec![VoiceErrorKind::ServiceUnavailable], events.errors());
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
            assert_eq!(vec![VoiceErrorKind::ServiceUnavailable], events.errors());
        })
        .await;
    }

    #[tokio::test]
    async fn waiting_voice_start_ends_at_a_disconnect() {
        local(async {
            let (actor, mut events, _) = waiting_voice_start("siri-disconnect").await;
            actor.send(DeviceMsg::Disconnect).await.unwrap();
            assert_eq!(SIRI_CLOSED, one_event(&mut events).await);
            assert_eq!(
                (DeviceStatus::Disconnected, false),
                status_and_want(&actor).await
            );
        })
        .await;
    }

    /// A `Disconnect` and a `Connect` in one mailbox run while the actor connects: the
    /// `Disconnect` closes at once, and the new connect is not the one that the session waited
    /// for.
    #[tokio::test]
    async fn waiting_voice_start_ends_at_a_disconnect_and_connect() {
        local(async {
            let (actor, mut events, _) = waiting_voice_start("siri-disconnect-connect").await;
            actor.do_send(DeviceMsg::Disconnect);
            actor.do_send(DeviceMsg::Connect);
            let _ = step(&actor, Step::ConnectFailed).await;
            assert_eq!(SIRI_CLOSED, one_event(&mut events).await);
        })
        .await;
    }

    /// A standby found with its end while the actor connects closes nothing: the session goes on
    /// to the start of Siri when the connect ends, which needs a connection.
    #[tokio::test]
    async fn waiting_voice_start_goes_on_at_a_standby_end() {
        local(async {
            let (actor, mut events, _) = waiting_voice_start("siri-standby-end").await;
            actor.send(DeviceMsg::StandbyEnded).await.unwrap();
            assert_eq!(
                (DeviceStatus::Connecting, true),
                status_and_want(&actor).await
            );
            let _ = step(&actor, Step::ConnectFailed).await;
            assert_eq!("Apple TV is not connected", one_event(&mut events).await);
        })
        .await;
    }

    /// A connected actor without a handle, and a voice start with session id 5 that waits for
    /// the MRP join. The test ends the join, or a close ends it.
    async fn joining_voice_start(name: &str) -> (DeviceAddr, SiriEvents) {
        let actor = idle_actor(name);
        actor
            .send(Run(|act: &mut AppleTvActor| {
                act.want = true;
                act.set_status(DeviceStatus::Connected);
                // Own limit: the end of the join, far past the test, so only the test ends it.
                let end = tokio::time::Instant::now() + Duration::from_secs(60);
                act.mrp_join.send_replace(Some(end));
            }))
            .await
            .unwrap();
        let (events, tx) = SiriEvents::new();
        let start = VoiceStart {
            token: VoiceToken::next(),
            session_id: 5,
            events: tx,
        };
        actor.send(start).await.unwrap().expect("accepted");
        assert_eq!((true, 1), sessions(&actor).await);
        (actor, events)
    }

    /// A `Disconnect` and a `Connect` in one mailbox run while connected, as at a quick standby
    /// of the Remote: the connection stays, and the waiting session goes on to the start of
    /// Siri, which needs a handle.
    #[tokio::test]
    async fn waiting_voice_start_goes_on_when_a_connect_keeps_the_connection() {
        local(async {
            let (actor, mut events) = joining_voice_start("siri-kept").await;
            actor.do_send(DeviceMsg::Disconnect);
            actor.do_send(DeviceMsg::Connect);
            // Time for the wait of the `Disconnect`: the command lock is free.
            let _ = step(&actor, Step::Nothing).await;
            assert_eq!(
                (DeviceStatus::Connected, true),
                status_and_want(&actor).await
            );
            actor
                .send(Run(|act: &mut AppleTvActor| act.end_mrp_join()))
                .await
                .unwrap();
            assert_eq!("Apple TV is not connected", one_event(&mut events).await);
        })
        .await;
    }

    /// A `Disconnect` while connected closes the connection after its wait: the waiting session
    /// ends.
    #[tokio::test]
    async fn waiting_voice_start_ends_when_a_disconnect_closes_the_connection() {
        local(async {
            let (actor, mut events) = joining_voice_start("siri-close").await;
            actor.send(DeviceMsg::Disconnect).await.unwrap();
            assert_eq!(SIRI_CLOSED, one_event(&mut events).await);
            assert_eq!(
                (DeviceStatus::Disconnected, false),
                status_and_want(&actor).await
            );
        })
        .await;
    }

    /// Ends the connect after an abort of the session. Siri is not started: the session ends
    /// without the error of a missing connection. A second abort changes nothing.
    async fn aborted_session_ends_once(
        actor: &DeviceAddr,
        events: &mut SiriEvents,
        token: VoiceToken,
    ) {
        actor.send(DeviceMsg::VoiceAbort(token)).await.unwrap();
        assert!(!sessions(actor).await.0, "let go of the session");
        let _ = step(actor, Step::ConnectFailed).await;
        assert_eq!("finished", one_event(events).await);
        assert_eq!((false, 0), sessions(actor).await);
        actor.send(DeviceMsg::VoiceAbort(token)).await.unwrap();
        let _ = step(actor, Step::Nothing).await;
        assert_eq!(1, events.all().len());
    }

    /// For an abort while Siri runs, see `relay_audio_ends_siri_once`.
    #[tokio::test]
    async fn abort_before_the_start_ends_the_session_once() {
        local(async {
            let (actor, mut events, token) = waiting_voice_start("siri-abort-start").await;
            aborted_session_ends_once(&actor, &mut events, token).await;
        })
        .await;
    }

    /// The abort of one session leaves the session that replaced it.
    #[tokio::test]
    async fn abort_of_a_replaced_session_keeps_the_new_one() {
        local(async {
            let (actor, mut old_events, old) = waiting_voice_start("siri-abort-replaced").await;
            let (mut events, tx) = SiriEvents::new();
            let start = VoiceStart {
                token: VoiceToken::next(),
                session_id: 5,
                events: tx,
            };
            actor.send(start).await.unwrap().expect("accepted");
            actor.send(DeviceMsg::VoiceAbort(old)).await.unwrap();
            assert_eq!((true, 2), sessions(&actor).await, "the new session");
            let _ = step(&actor, Step::ConnectFailed).await;
            assert_eq!("finished", one_event(&mut old_events).await);
            assert_eq!("Apple TV is not connected", one_event(&mut events).await);
        })
        .await;
    }

    /// When the Remote asks for the device in [`connect_at_once_session`].
    #[derive(Clone, Copy)]
    enum Ask {
        /// While connect A runs: its failure starts connect B at once.
        DuringTheConnect,
        /// Right after the failure of connect A: the ask starts connect B.
        AfterTheFailure,
    }

    /// What [`connect_at_once_session`] returns.
    struct AtOnceSession {
        actor: DeviceAddr,
        events: SiriEvents,
        token: VoiceToken,
        /// The flags of the session, also when the actor let go of it.
        flags: Arc<SiriFlags>,
        /// The status, the number of connects started after connect A, whether the actor holds
        /// the session, and the number of events.
        state: (DeviceStatus, u64, bool, usize),
    }

    /// An actor with a voice start with session id 5 that waits for connect A. In the same
    /// handler, connect A fails and connect B starts, with a Remote ask at `ask`. Both connects
    /// are stopped before their first poll, so the test does no IO. Then two passes of the actor
    /// poll the wait of the session.
    async fn connect_at_once_session(name: &str, ask: Ask) -> AtOnceSession {
        let actor = idle_actor(name);
        let (mut events, tx) = SiriEvents::new();
        let token = VoiceToken::next();
        let start = VoiceStart {
            token,
            session_id: 5,
            events: tx,
        };
        let (flags, connects) = actor
            .send(RunCtx(move |act: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                act.voice_start(start, ctx).expect("accepted");
                let connects = act.connects;
                end_connect(act, ctx);
                if matches!(ask, Ask::DuringTheConnect) {
                    act.dispatch(DeviceMsg::Connect, ctx);
                }
                act.connect_failed(tokio::time::Instant::now(), ctx);
                if matches!(ask, Ask::AfterTheFailure) {
                    act.dispatch(DeviceMsg::Connect, ctx);
                }
                end_connect(act, ctx);
                (act.siri_running[0].clone(), connects)
            }))
            .await
            .unwrap();
        // A wait that a handler starts is polled two passes later.
        for _ in 0..2 {
            let _ = step(&actor, Step::Nothing).await;
        }
        let held = flags.clone();
        let (status, started, kept) = actor
            .send(Run(move |act: &mut AppleTvActor| {
                let kept = act
                    .siri
                    .as_ref()
                    .is_some_and(|s| Arc::ptr_eq(&s.flags, &held));
                (act.status, act.connects - connects, kept)
            }))
            .await
            .unwrap();
        let state = (status, started, kept, events.all().len());
        AtOnceSession {
            actor,
            events,
            token,
            flags,
            state,
        }
    }

    /// Runs [`relay_audio`] with `flags` on an empty queue. Two chunks come after its first
    /// poll, as the Remote sends audio only after `ready`, then the audio ends. Returns the
    /// number of chunks sent.
    async fn relay_late_audio(flags: &SiriFlags) -> u32 {
        let (tx, mut rx) = mpsc::channel(SIRI_QUEUE);
        let (pushed, finished) = (AtomicU32::new(0), AtomicU32::new(0));
        let siri = FakeSiri::new(&pushed, &finished);
        let audio = async move {
            tokio::task::yield_now().await;
            for _ in 0..2 {
                // Fails when the queue is closed.
                let _ = tx.send(Bytes::from_static(b"pcm!")).await;
            }
        };
        let (run, ()) = tokio::join!(relay_audio(siri, &mut rx, flags), audio);
        sent(run)
    }

    /// A voice start waits for a connect that fails after a Remote asked for the device: the
    /// session waits for the connect that starts at once, and its audio reaches Siri. A plain
    /// failure of that connect then ends it with the text of a missing connection.
    #[tokio::test]
    async fn waiting_voice_start_waits_for_the_connect_at_once() {
        local(async {
            let AtOnceSession {
                actor,
                mut events,
                flags,
                state,
                ..
            } = connect_at_once_session("siri-at-once", Ask::DuringTheConnect).await;
            let relayed = relay_late_audio(&flags).await;
            let _ = step(&actor, Step::ConnectFailed).await;
            let text = one_event(&mut events).await;
            assert_eq!(
                (
                    (DeviceStatus::Connecting, 1, true, 0),
                    2,
                    "Apple TV is not connected".to_owned(),
                    (false, 0)
                ),
                (state, relayed, text, sessions(&actor).await)
            );
        })
        .await;
    }

    /// A press or a Remote ask that starts a new connect right after a failed connect: the
    /// waiting session goes on with that connect, and its audio reaches Siri.
    #[tokio::test]
    async fn waiting_voice_start_goes_on_with_a_connect_right_after_a_failure() {
        local(async {
            let AtOnceSession {
                actor: _actor,
                flags,
                state,
                ..
            } = connect_at_once_session("siri-after-failure", Ask::AfterTheFailure).await;
            assert_eq!(
                ((DeviceStatus::Connecting, 1, true, 0), 2),
                (state, relay_late_audio(&flags).await)
            );
        })
        .await;
    }

    /// A sleeping Apple TV after the connect at once: the session wakes it and starts Siri.
    #[tokio::test]
    async fn waiting_voice_start_wakes_after_the_connect_at_once() {
        local(async {
            let AtOnceSession {
                actor: _actor,
                flags,
                state,
                ..
            } = connect_at_once_session("siri-at-once-wake", Ask::DuringTheConnect).await;
            let tv = FakeTv {
                power_after_turn_on: Some(AttentionState::Awake),
                ..FakeTv::asleep()
            };
            let (ended, _) = wake(&tv, &flags, &AtomicU64::new(0), std::future::ready(())).await;
            assert_eq!(
                ((DeviceStatus::Connecting, 1, true, 0), Ended::Siri(2), 1),
                (state, ended, tv.calls().1)
            );
        })
        .await;
    }

    /// An abort while the connect at once runs: Siri is not started, and the session ends once.
    #[tokio::test]
    async fn abort_during_the_connect_at_once_ends_the_session_once() {
        local(async {
            let AtOnceSession {
                actor,
                mut events,
                token,
                ..
            } = connect_at_once_session("siri-at-once-abort", Ask::DuringTheConnect).await;
            aborted_session_ends_once(&actor, &mut events, token).await;
        })
        .await;
    }

    /// A close keeps a session that waits for the connect, and lets go of a session past that
    /// wait. Each case has its own actor: a second session replaces the first.
    #[tokio::test]
    async fn close_keeps_only_a_session_that_waits_for_the_connect() {
        local(async {
            let mut kept = Vec::new();
            for stage in [ConnectStage::Waits, ConnectStage::Past] {
                let actor = idle_actor(&format!("siri-close-{stage:?}"));
                let flags = actor
                    .send(Run(move |act: &mut AppleTvActor| {
                        act.new_siri_session(VoiceToken::next(), 1, stage)
                    }))
                    .await
                    .unwrap();
                let _ = step(&actor, Step::Close).await;
                let held = actor
                    .send(Run(|act: &mut AppleTvActor| act.siri.is_some()))
                    .await
                    .unwrap();
                kept.push((held, is_notified(&flags.let_go)));
            }
            assert_eq!(vec![(true, false), (false, true)], kept);
        })
        .await;
    }

    /// The end of the connect wait of a session sets only that session past the wait.
    #[tokio::test]
    async fn connect_wait_end_clears_only_its_own_session() {
        local(async {
            let actor = idle_actor("siri-wait-end");
            let stages = actor
                .send(Run(|act: &mut AppleTvActor| {
                    let stage = |act: &AppleTvActor| act.siri.as_ref().map(|s| s.stage);
                    let old = act.new_siri_session(VoiceToken::next(), 1, ConnectStage::Waits);
                    let new = act.new_siri_session(VoiceToken::next(), 2, ConnectStage::Waits);
                    act.siri_connect_wait_ended(&old);
                    let after_old = stage(act);
                    act.siri_connect_wait_ended(&new);
                    (after_old, stage(act))
                }))
                .await
                .unwrap();
            assert_eq!(
                (Some(ConnectStage::Waits), Some(ConnectStage::Past)),
                stages
            );
        })
        .await;
    }

    /// What `no_start` gives for a session dropped with `Done`, a closed one, a replaced one
    /// and an aborted one.
    #[tokio::test]
    async fn dropped_siri_session_tells_if_it_may_start() {
        local(async {
            let actor = idle_actor("siri-drop");
            let reasons = actor
                .send(Run(|act: &mut AppleTvActor| {
                    let session = |act: &mut AppleTvActor| {
                        act.new_siri_session(VoiceToken::next(), 1, ConnectStage::Past)
                    };
                    let done = session(act);
                    act.drop_siri(SiriDrop::Done);
                    // The session future does this after a wait before the start.
                    let closed = session(act);
                    let count = act.close_count();
                    assert_eq!(None, closed.no_start_after_wait(&act.closes, count));
                    act.closes.fetch_add(1, Ordering::Relaxed);
                    assert_eq!(
                        Some(NoStart::Closed),
                        closed.no_start_after_wait(&act.closes, count)
                    );
                    let replaced = session(act);
                    let aborted = session(act);
                    act.drop_siri(SiriDrop::Aborted);
                    let active = [done, closed, replaced, aborted].map(|f| f.no_start());
                    (active, act.siri.is_some())
                }))
                .await
                .unwrap();
            let expected = [
                None,
                Some(NoStart::Closed),
                Some(NoStart::Replaced),
                Some(NoStart::Aborted),
            ];
            assert_eq!((expected, false), reasons);
        })
        .await;
    }

    /// A `voice_start` that fails its checks leaves the running session as it is.
    #[tokio::test]
    async fn failed_voice_start_keeps_the_running_session() {
        local(async {
            let actor = idle_actor("siri-failed-start");
            let flags = actor
                .send(Run(|act: &mut AppleTvActor| {
                    // No connect starts in this state, so the start fails. The test sets the state
                    // by hand, because it cannot hold a connection.
                    act.set_status(DeviceStatus::AuthError);
                    act.new_siri_session(VoiceToken::next(), 5, ConnectStage::Past)
                }))
                .await
                .unwrap();
            let (mut events, tx) = SiriEvents::new();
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

    /// A fake Siri that counts the audio and the calls of `finish`.
    struct FakeSiri<'a> {
        pushed: &'a AtomicU32,
        finished: &'a AtomicU32,
        /// Set after the first push, like a [`VoiceAbort`] that comes while the audio is sent.
        ///
        /// [`VoiceAbort`]: crate::device::DeviceMsg::VoiceAbort
        abort_after_push: Option<&'a SiriFlags>,
        /// A Menu key press ends Siri after this many pushes.
        ends_after: Option<u32>,
        /// The push with this number, from 1, fails with the error.
        push_error: Option<(u32, ratv::Error)>,
        /// `finish` fails with this error.
        finish_error: Option<ratv::Error>,
        /// Notified in the first push, like an end of listening that comes while the audio is
        /// sent.
        endpoint_in_push: Option<&'a SiriFlags>,
        /// Siri over MRP: it has no end of listening.
        mrp: bool,
    }

    impl<'a> FakeSiri<'a> {
        /// A Siri over Companion that takes all audio.
        const fn new(pushed: &'a AtomicU32, finished: &'a AtomicU32) -> Self {
            Self {
                pushed,
                finished,
                abort_after_push: None,
                ends_after: None,
                push_error: None,
                finish_error: None,
                endpoint_in_push: None,
                mrp: false,
            }
        }
    }

    impl SiriAudio for FakeSiri<'_> {
        fn push_pcm(&mut self, pcm: &[i16]) -> impl Future<Output = Result<(), ratv::Error>> {
            assert_eq!(2, pcm.len(), "two samples");
            let pushes = self.pushed.fetch_add(1, Ordering::Relaxed) + 1;
            if let Some(flags) = self.abort_after_push {
                flags.aborted.store(true, Ordering::Relaxed);
            }
            if pushes == 1
                && let Some(flags) = self.endpoint_in_push
            {
                flags.endpoint.notify_one();
            }
            let result = match self.push_error.take_if(|(n, _)| *n == pushes) {
                Some((_, e)) => Err(e),
                None => Ok(()),
            };
            std::future::ready(result)
        }

        fn ended(&self) -> bool {
            self.ends_after
                .is_some_and(|n| self.pushed.load(Ordering::Relaxed) >= n)
        }

        fn has_endpoint(&self) -> bool {
            !self.mrp
        }

        fn finish(self) -> impl Future<Output = Result<(), ratv::Error>> {
            self.finished.fetch_add(1, Ordering::Relaxed);
            std::future::ready(self.finish_error.map_or(Ok(()), Err))
        }
    }

    /// The number of chunks of a session that sent its audio.
    fn sent(run: Result<SiriRun, ratv::Error>) -> u32 {
        match run {
            Ok(SiriRun::Sent(chunks)) => chunks,
            other => panic!("not sent: {other:?}"),
        }
    }

    /// When a test of [`relay_audio`] aborts the session.
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Abort {
        No,
        Before,
        AfterFirstPush,
    }

    /// Runs [`relay_audio`] on a queue with two chunks of two samples. The sender is dropped,
    /// as at the end of the audio. Returns the result, the number of pushes and the number of
    /// `finish` calls.
    async fn relay(abort: Abort, ends_after: Option<u32>) -> (u32, u32, u32) {
        let flags = SiriFlags::new(VoiceToken::next());
        let (tx, mut rx) = mpsc::channel(SIRI_QUEUE);
        for _ in 0..2 {
            tx.try_send(Bytes::from_static(b"pcm!")).unwrap();
        }
        drop(tx);
        if abort == Abort::Before {
            flags.aborted.store(true, Ordering::Relaxed);
        }
        let (pushed, finished) = (AtomicU32::new(0), AtomicU32::new(0));
        let siri = FakeSiri {
            abort_after_push: (abort == Abort::AfterFirstPush).then_some(&flags),
            ends_after,
            ..FakeSiri::new(&pushed, &finished)
        };
        let chunks = sent(relay_audio(siri, &mut rx, &flags).await);
        (chunks, pushed.into_inner(), finished.into_inner())
    }

    /// Siri ends once with `finish`: at the end of the audio, at an abort while Siri starts
    /// (before the first chunk) or while the audio is sent, and when a Menu key press ended
    /// Siri.
    #[tokio::test]
    async fn relay_audio_ends_siri_once() {
        assert_eq!((2, 2, 1), relay(Abort::No, None).await, "end of audio");
        assert_eq!((0, 0, 1), relay(Abort::Before, None).await, "abort before");
        assert_eq!(
            (1, 1, 1),
            relay(Abort::AfterFirstPush, None).await,
            "abort during"
        );
        assert_eq!(
            (1, 1, 1),
            relay(Abort::No, Some(1)).await,
            "ended by a Menu key press"
        );
    }

    /// Runs [`relay_audio`] on a queue with `queued` chunks of two samples and a dropped
    /// sender, with a fake Siri that `set` changes. Returns the result, the number of pushes
    /// and the number of `finish` calls.
    async fn relay_with(
        queued: usize,
        set: impl for<'a> FnOnce(&mut FakeSiri<'a>, &'a SiriFlags),
    ) -> (Result<SiriRun, ratv::Error>, u32, u32) {
        let flags = SiriFlags::new(VoiceToken::next());
        let (tx, mut rx) = mpsc::channel(SIRI_QUEUE);
        for _ in 0..queued {
            tx.try_send(Bytes::from_static(b"pcm!")).unwrap();
        }
        drop(tx);
        let (pushed, finished) = (AtomicU32::new(0), AtomicU32::new(0));
        let mut siri = FakeSiri::new(&pushed, &finished);
        set(&mut siri, &flags);
        let run = relay_audio(siri, &mut rx, &flags).await;
        (run, pushed.into_inner(), finished.into_inner())
    }

    /// Kind and text of the event of a session with the result `run`.
    fn end_error(run: Result<SiriRun, ratv::Error>) -> Option<(VoiceErrorKind, String)> {
        siri_result("tv", 1, run, false, false)
            .err()
            .map(|e| (e.kind(), e.message().to_owned()))
    }

    /// A close that the first push reports, or `finish` of a session without audio, has the
    /// result of a close while Siri starts. A push error is not followed by `finish`.
    #[tokio::test]
    async fn relay_audio_close_before_the_first_chunk_is_a_start_close() {
        let closed = Some((VoiceErrorKind::ServiceUnavailable, SIRI_CLOSED.to_owned()));
        for e in [ratv::Error::Closed, ratv::Error::Disconnected] {
            let text = e.to_string();
            let (run, pushed, finished) =
                relay_with(2, |siri, _| siri.push_error = Some((1, e))).await;
            assert!(matches!(run, Ok(SiriRun::StartClosed(_))), "{run:?}");
            assert_eq!((1, 0), (pushed, finished), "one push, no finish: {text}");
            assert_eq!(closed, end_error(run), "push: {text}");
        }
        for e in [ratv::Error::Closed, ratv::Error::Disconnected] {
            let text = e.to_string();
            let (run, pushed, finished) =
                relay_with(0, |siri, _| siri.finish_error = Some(e)).await;
            assert!(matches!(run, Ok(SiriRun::StartClosed(_))), "{run:?}");
            assert_eq!((0, 1), (pushed, finished), "no push, one finish: {text}");
            assert_eq!(closed, end_error(run), "finish: {text}");
        }
    }

    /// A close after a chunk was sent stays an error, from a push and from `finish`. A push
    /// error is not followed by `finish`.
    #[tokio::test]
    async fn relay_audio_close_after_a_chunk_is_unexpected() {
        let (run, pushed, finished) = relay_with(2, |siri, _| {
            siri.push_error = Some((2, ratv::Error::Closed));
        })
        .await;
        assert!(matches!(run, Err(ratv::Error::Closed)), "{run:?}");
        assert_eq!((2, 0), (pushed, finished), "two pushes, no finish");
        assert_eq!(
            Some(VoiceErrorKind::Unexpected),
            end_error(run).map(|e| e.0),
            "close in the second push"
        );
        let (run, pushed, finished) =
            relay_with(2, |siri, _| siri.finish_error = Some(ratv::Error::Closed)).await;
        assert!(matches!(run, Err(ratv::Error::Closed)), "{run:?}");
        assert_eq!((2, 1), (pushed, finished), "two pushes, one finish");
        assert_eq!(
            Some(VoiceErrorKind::Unexpected),
            end_error(run).map(|e| e.0),
            "close in finish"
        );
    }

    /// An error of the start that is not a close stays an error, also before the first chunk.
    #[tokio::test]
    async fn relay_audio_start_error_without_close_is_unexpected() {
        let errors = || [ratv::Error::NoAnswer("x"), ratv::Error::SendTimeout("x")];
        for e in errors() {
            let text = e.to_string();
            let (run, pushed, finished) =
                relay_with(2, |siri, _| siri.push_error = Some((1, e))).await;
            assert_eq!((1, 0), (pushed, finished), "one push, no finish: {text}");
            assert_eq!(
                Some((VoiceErrorKind::Unexpected, text)),
                end_error(run),
                "error in the first push"
            );
        }
        for e in errors() {
            let text = e.to_string();
            let (run, pushed, finished) =
                relay_with(0, |siri, _| siri.finish_error = Some(e)).await;
            assert_eq!((0, 1), (pushed, finished), "no push, one finish: {text}");
            assert_eq!(
                Some((VoiceErrorKind::Unexpected, text)),
                end_error(run),
                "error in finish"
            );
        }
    }

    /// An end of listening before the first chunk is ignored: both chunks are sent.
    #[tokio::test]
    async fn relay_audio_ignores_an_endpoint_before_the_first_chunk() {
        let (run, pushed, finished) = relay_with(2, |_, flags| flags.endpoint.notify_one()).await;
        assert_eq!(
            (2, 2, 1),
            (sent(run), pushed, finished),
            "both chunks sent, finish once"
        );
    }

    /// An end of listening that comes while the first chunk is sent ends Siri with `finish`:
    /// the second chunk is not sent.
    #[tokio::test]
    async fn relay_audio_ends_siri_at_an_endpoint_after_the_first_chunk() {
        let (run, pushed, finished) =
            relay_with(2, |siri, flags| siri.endpoint_in_push = Some(flags)).await;
        assert_eq!(
            (1, 1, 1),
            (sent(run), pushed, finished),
            "second chunk not sent, finish once"
        );
    }

    /// An end of listening before the first chunk is ignored, and one that comes while the
    /// first chunk is sent still ends Siri.
    #[tokio::test]
    async fn relay_audio_ends_siri_at_an_endpoint_after_an_ignored_one() {
        let (run, pushed, finished) = relay_with(2, |siri, flags| {
            flags.endpoint.notify_one();
            siri.endpoint_in_push = Some(flags);
        })
        .await;
        assert_eq!(
            (1, 1, 1),
            (sent(run), pushed, finished),
            "second chunk not sent, finish once"
        );
    }

    /// After the actor let go of the session without an abort, an end of listening that comes
    /// while the first chunk is sent ends Siri: the second chunk in the queue is not sent.
    #[tokio::test]
    async fn relay_audio_ends_siri_at_an_endpoint_after_the_actor_let_go() {
        let (run, pushed, finished) = relay_with(2, |siri, flags| {
            flags.let_go(SiriDrop::Replaced);
            siri.endpoint_in_push = Some(flags);
        })
        .await;
        assert_eq!(
            (1, 1, 1),
            (sent(run), pushed, finished),
            "second chunk not sent, finish once"
        );
    }

    /// Siri over MRP does not end at an end of listening: both chunks are sent.
    #[tokio::test]
    async fn relay_audio_of_mrp_ignores_an_endpoint() {
        let (run, pushed, finished) = relay_with(2, |siri, flags| {
            siri.mrp = true;
            siri.endpoint_in_push = Some(flags);
        })
        .await;
        assert_eq!(
            (2, 2, 1),
            (sent(run), pushed, finished),
            "both chunks sent, finish once"
        );
    }

    /// An end of listening while [`relay_audio`] waits for audio on an empty queue, after one
    /// chunk was sent: the wait ends, also while the voice handler keeps the sender of the
    /// queue. The queue is not closed.
    #[tokio::test(start_paused = true)]
    async fn relay_audio_ends_siri_at_an_endpoint_in_the_wait() {
        let flags = SiriFlags::new(VoiceToken::next());
        let (tx, mut rx) = mpsc::channel(SIRI_QUEUE);
        tx.try_send(Bytes::from_static(b"pcm!")).unwrap();
        let (pushed, finished) = (AtomicU32::new(0), AtomicU32::new(0));
        let siri = FakeSiri::new(&pushed, &finished);
        // `join!` runs `relay_audio` first, up to its wait for the second chunk.
        let endpoint = async {
            tokio::task::yield_now().await;
            assert_eq!(1, pushed.load(Ordering::Relaxed), "the first chunk is sent");
            flags.endpoint.notify_one();
        };
        let start = tokio::time::Instant::now();
        let (run, ()) = tokio::join!(relay_audio(siri, &mut rx, &flags), endpoint);
        assert_eq!(
            (1, 1, 1),
            (sent(run), pushed.into_inner(), finished.into_inner()),
            "one chunk sent, finish once"
        );
        assert!(start.elapsed() < SIRI_AUDIO_TIMEOUT, "not the timeout");
        assert!(!tx.is_closed(), "the queue is not closed");
    }

    /// A wait on `notify` ends at once. Takes the notification.
    fn is_notified(notify: &Notify) -> bool {
        let notified = std::pin::pin!(notify.notified());
        matches!(
            notified.poll(&mut Context::from_waker(Waker::noop())),
            Poll::Ready(())
        )
    }

    /// `siri_endpoint` notifies each session whose future runs, also one that was replaced.
    #[tokio::test]
    async fn siri_endpoint_notifies_each_running_session() {
        local(async {
            let actor = idle_actor("siri-endpoint");
            let ready = actor
                .send(Run(|act: &mut AppleTvActor| {
                    let old = act.new_siri_session(VoiceToken::next(), 1, ConnectStage::Past);
                    let new = act.new_siri_session(VoiceToken::next(), 2, ConnectStage::Past);
                    assert_eq!(2, act.siri_running.len(), "both futures run");
                    let is_ready = |flags: &SiriFlags| is_notified(&flags.endpoint);
                    let before = [is_ready(&old), is_ready(&new)];
                    act.siri_endpoint();
                    (before, [is_ready(&old), is_ready(&new)])
                }))
                .await
                .unwrap();
            assert_eq!(
                ([false, false], [true, true]),
                ready,
                "not notified before the call, both after it"
            );
        })
        .await;
    }

    /// `siri_power_changed` notifies each session whose future runs, also one that was
    /// replaced.
    #[tokio::test]
    async fn siri_power_changed_notifies_each_running_session() {
        local(async {
            let actor = idle_actor("siri-power");
            let ready = actor
                .send(Run(|act: &mut AppleTvActor| {
                    let old = act.new_siri_session(VoiceToken::next(), 1, ConnectStage::Past);
                    let new = act.new_siri_session(VoiceToken::next(), 2, ConnectStage::Past);
                    assert_eq!(2, act.siri_running.len(), "both futures run");
                    let is_ready = |flags: &SiriFlags| is_notified(&flags.power);
                    let before = [is_ready(&old), is_ready(&new)];
                    act.siri_power_changed();
                    (before, [is_ready(&old), is_ready(&new)])
                }))
                .await
                .unwrap();
            assert_eq!(
                ([false, false], [true, true]),
                ready,
                "not notified before the call, both after it"
            );
        })
        .await;
    }

    /// A power state of the Apple TV notifies a session whose future runs.
    #[tokio::test]
    async fn set_attention_notifies_a_running_session() {
        local(async {
            let actor = idle_actor("siri-attention");
            let ready = actor
                .send(RunCtx(|act: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                    let flags = act.new_siri_session(VoiceToken::next(), 1, ConnectStage::Past);
                    let before = is_notified(&flags.power);
                    act.set_attention(ctx, AttentionState::Awake);
                    (before, is_notified(&flags.power))
                }))
                .await
                .unwrap();
            assert_eq!((false, true), ready, "notified by the power state");
        })
        .await;
    }

    /// What `turn_on` of [`FakeTv`] does.
    enum TurnOn {
        /// Returns `Ok`.
        Ok,
        Fails(ratv::Error),
        /// Never ends, like an Apple TV that does not answer the wake key.
        Hangs,
    }

    /// A fake Apple TV that counts the starts of Siri and the calls of `turn_on`. Its Siri is
    /// the number of the start, from 1.
    struct FakeTv<'a> {
        /// Errors of the starts, in order. A start after them works.
        start_errors: RefCell<VecDeque<ratv::Error>>,
        starts: Cell<u32>,
        turn_on: Cell<TurnOn>,
        turn_ons: Cell<u32>,
        power: Cell<AttentionState>,
        /// The power state after a `turn_on` that returned `Ok`.
        power_after_turn_on: Option<AttentionState>,
        companion: Cell<bool>,
        /// Flags whose `aborted` is set in the first start, like a [`VoiceAbort`] that comes
        /// while Siri starts.
        ///
        /// [`VoiceAbort`]: crate::device::DeviceMsg::VoiceAbort
        abort_in_start: Option<&'a SiriFlags>,
    }

    impl FakeTv<'_> {
        /// A sleeping Apple TV with an open Companion, whose starts fail with `start_errors`.
        fn new(start_errors: impl IntoIterator<Item = ratv::Error>) -> Self {
            Self {
                start_errors: RefCell::new(start_errors.into_iter().collect()),
                starts: Cell::new(0),
                turn_on: Cell::new(TurnOn::Ok),
                turn_ons: Cell::new(0),
                power: Cell::new(AttentionState::Asleep),
                power_after_turn_on: None,
                companion: Cell::new(true),
                abort_in_start: None,
            }
        }

        /// A sleeping Apple TV whose first start fails with `SiriAsleep`.
        fn asleep() -> Self {
            Self::new([ratv::Error::SiriAsleep])
        }

        /// The number of starts and of `turn_on` calls.
        fn calls(&self) -> (u32, u32) {
            (self.starts.get(), self.turn_ons.get())
        }
    }

    impl SiriDevice for FakeTv<'_> {
        type Siri = u32;

        fn start_siri(&self) -> impl Future<Output = Result<u32, ratv::Error>> {
            let start = self.starts.get() + 1;
            self.starts.set(start);
            if start == 1
                && let Some(flags) = self.abort_in_start
            {
                flags.aborted.store(true, Ordering::Relaxed);
            }
            let error = self.start_errors.borrow_mut().pop_front();
            std::future::ready(error.map_or(Ok(start), Err))
        }

        async fn turn_on(&self) -> Result<(), ratv::Error> {
            self.turn_ons.set(self.turn_ons.get() + 1);
            match self.turn_on.replace(TurnOn::Ok) {
                TurnOn::Ok => {
                    if let Some(power) = self.power_after_turn_on {
                        self.power.set(power);
                    }
                    Ok(())
                }
                TurnOn::Fails(e) => Err(e),
                TurnOn::Hangs => std::future::pending().await,
            }
        }

        fn power(&self) -> AttentionState {
            self.power.get()
        }

        fn companion_open(&self) -> bool {
            self.companion.get()
        }
    }

    /// How [`start_awake`] ended: the Siri, or the result of the session with the text of its
    /// error.
    #[derive(Debug, PartialEq, Eq)]
    enum Ended {
        Siri(u32),
        NotStarted(NoStart),
        StartClosed(String),
        NotAwake(String),
        Error(String),
    }

    /// Runs [`start_awake`] on `tv` with `flags` and the close counter `closes`,
    /// which was 0 at the start of the session. `act` runs when `start_awake` waits. Returns
    /// how it ended and the time that it took, in whole seconds.
    async fn wake(
        tv: &FakeTv<'_>,
        flags: &SiriFlags,
        closes: &AtomicU64,
        act: impl Future<Output = ()>,
    ) -> (Ended, Duration) {
        let no_start = || flags.no_start_after_wait(closes, 0);
        let begin = tokio::time::Instant::now();
        let (result, ()) = tokio::join!(start_awake(tv, flags, &no_start, "tv", 1), act);
        let start = match result {
            Ok(siri) => Ended::Siri(siri),
            Err(Ok(SiriRun::NotStarted(no))) => Ended::NotStarted(no),
            Err(Ok(SiriRun::StartClosed(e))) => Ended::StartClosed(e.to_string()),
            Err(Ok(SiriRun::NotAwake(e))) => Ended::NotAwake(e.to_string()),
            Err(Ok(run @ SiriRun::Sent(_))) => panic!("not a start result: {run:?}"),
            Err(Err(e)) => Ended::Error(e.to_string()),
        };
        // The paused clock can end a sleep a millisecond late.
        (start, Duration::from_secs(begin.elapsed().as_secs()))
    }

    /// [`wake`] with new flags and nothing that happens during the wait.
    async fn wake_alone(tv: &FakeTv<'_>) -> (Ended, Duration) {
        let flags = SiriFlags::new(VoiceToken::next());
        wake(tv, &flags, &AtomicU64::new(0), std::future::ready(())).await
    }

    /// The text of `SiriAsleep`.
    fn asleep_text() -> String {
        ratv::Error::SiriAsleep.to_string()
    }

    /// A first start that works returns its Siri. A first start that fails with another error
    /// than `SiriAsleep` ends the session with the result of a failed start. No wake is made.
    #[tokio::test(start_paused = true)]
    async fn start_awake_makes_no_wake_without_an_asleep_error() {
        let tv = FakeTv::new([]);
        assert_eq!((Ended::Siri(1), Duration::ZERO), wake_alone(&tv).await);
        assert_eq!((1, 0), tv.calls(), "one start, no wake");
        for e in [ratv::Error::Closed, ratv::Error::Disconnected] {
            let text = e.to_string();
            let tv = FakeTv::new([e]);
            assert_eq!(Ended::StartClosed(text), wake_alone(&tv).await.0);
            assert_eq!((1, 0), tv.calls(), "one start, no wake");
        }
        let tv = FakeTv::new([ratv::Error::NoAnswer("x")]);
        let text = ratv::Error::NoAnswer("x").to_string();
        assert_eq!(Ended::Error(text), wake_alone(&tv).await.0);
        assert_eq!((1, 0), tv.calls(), "one start, no wake");
    }

    /// The Apple TV is asleep at the first start and awake after a power state event: Siri
    /// starts one more time, and that Siri is returned.
    #[tokio::test(start_paused = true)]
    async fn start_awake_starts_again_when_the_apple_tv_is_awake() {
        let tv = FakeTv::asleep();
        let flags = SiriFlags::new(VoiceToken::next());
        let awake = async {
            // Fake delay: the awake state comes 5 s into the wait.
            tokio::time::sleep(Duration::from_secs(5)).await;
            assert_eq!((1, 1), tv.calls(), "the wake is sent, no second start");
            tv.power.set(AttentionState::Awake);
            flags.power.notify_one();
        };
        assert_eq!(
            (Ended::Siri(2), Duration::from_secs(5)),
            wake(&tv, &flags, &AtomicU64::new(0), awake).await
        );
        assert_eq!((2, 1), tv.calls(), "two starts, one wake");
    }

    /// A state that is on after `turn_on` needs no notification.
    #[tokio::test(start_paused = true)]
    async fn start_awake_reads_the_power_state_before_it_waits() {
        use AttentionState::{Awake, Idle, Screensaver};
        for power in [Screensaver, Awake, Idle] {
            let tv = FakeTv {
                power_after_turn_on: Some(power),
                ..FakeTv::asleep()
            };
            assert_eq!(
                (Ended::Siri(2), Duration::ZERO),
                wake_alone(&tv).await,
                "{power:?}"
            );
            assert_eq!((2, 1), tv.calls(), "{power:?}");
        }
    }

    /// A notification with a state that is not on does not end the wait: Siri starts only
    /// after the awake state.
    #[tokio::test(start_paused = true)]
    async fn start_awake_waits_while_the_power_state_is_not_on() {
        for power in [AttentionState::Unknown, AttentionState::Asleep] {
            let tv = FakeTv::asleep();
            let flags = SiriFlags::new(VoiceToken::next());
            let states = async {
                // Fake delay: the state comes 1 s into the wait.
                tokio::time::sleep(Duration::from_secs(1)).await;
                tv.power.set(power);
                flags.power.notify_one();
                // Time for a second start that must not come.
                tokio::time::sleep(Duration::from_secs(1)).await;
                assert_eq!((1, 1), tv.calls(), "no second start: {power:?}");
                tv.power.set(AttentionState::Awake);
                flags.power.notify_one();
            };
            assert_eq!(
                (Ended::Siri(2), Duration::from_secs(2)),
                wake(&tv, &flags, &AtomicU64::new(0), states).await,
                "{power:?}"
            );
        }
    }

    /// Without the awake state the wait ends at `SIRI_WAKE_WAIT` with the error of the first
    /// start, also while `turn_on` still runs and when the state stays unknown.
    #[tokio::test(start_paused = true)]
    async fn start_awake_ends_at_the_deadline() {
        let not_awake = || (Ended::NotAwake(asleep_text()), SIRI_WAKE_WAIT);
        let tv = FakeTv::asleep();
        assert_eq!(not_awake(), wake_alone(&tv).await, "asleep");
        assert_eq!((1, 1), tv.calls(), "one start, one wake");
        let tv = FakeTv {
            power_after_turn_on: Some(AttentionState::Unknown),
            ..FakeTv::asleep()
        };
        assert_eq!(not_awake(), wake_alone(&tv).await, "unknown");
        assert_eq!((1, 1), tv.calls(), "one start, one wake");
        let tv = FakeTv {
            turn_on: Cell::new(TurnOn::Hangs),
            ..FakeTv::asleep()
        };
        assert_eq!(not_awake(), wake_alone(&tv).await, "turn_on runs");
        assert_eq!((1, 1), tv.calls(), "one start, one wake");
    }

    /// The second start fails: `SiriAsleep` ends the session as not awake, with no second
    /// wake. A close and other errors have the result of a failed start.
    #[tokio::test(start_paused = true)]
    async fn start_awake_starts_siri_at_most_twice() {
        let second = |e| FakeTv {
            power_after_turn_on: Some(AttentionState::Awake),
            ..FakeTv::new([ratv::Error::SiriAsleep, e])
        };
        let tv = second(ratv::Error::SiriAsleep);
        assert_eq!(Ended::NotAwake(asleep_text()), wake_alone(&tv).await.0);
        assert_eq!((2, 1), tv.calls(), "two starts, one wake");
        let tv = second(ratv::Error::Closed);
        let text = ratv::Error::Closed.to_string();
        assert_eq!(Ended::StartClosed(text), wake_alone(&tv).await.0);
        assert_eq!((2, 1), tv.calls(), "two starts, one wake");
        let tv = second(ratv::Error::NoAnswer("x"));
        let text = ratv::Error::NoAnswer("x").to_string();
        assert_eq!(Ended::Error(text), wake_alone(&tv).await.0);
        assert_eq!((2, 1), tv.calls(), "two starts, one wake");
    }

    /// A `turn_on` that fails ends the session with no second start: a close, and each error
    /// while Companion is not open, as a close of the start, other errors as not awake.
    #[tokio::test(start_paused = true)]
    async fn start_awake_ends_when_turn_on_fails() {
        let failed = |e, companion| FakeTv {
            turn_on: Cell::new(TurnOn::Fails(e)),
            companion: Cell::new(companion),
            ..FakeTv::asleep()
        };
        let no_answer = || ratv::Error::NoAnswer("x");
        let tv = failed(ratv::Error::Closed, true);
        let text = ratv::Error::Closed.to_string();
        assert_eq!(
            (Ended::StartClosed(text), Duration::ZERO),
            wake_alone(&tv).await
        );
        assert_eq!((1, 1), tv.calls(), "one start, one wake");
        let tv = failed(no_answer(), true);
        assert_eq!(
            (Ended::NotAwake(no_answer().to_string()), Duration::ZERO),
            wake_alone(&tv).await
        );
        assert_eq!((1, 1), tv.calls(), "one start, one wake");
        let tv = failed(no_answer(), false);
        assert_eq!(
            (Ended::StartClosed(no_answer().to_string()), Duration::ZERO),
            wake_alone(&tv).await
        );
        assert_eq!((1, 1), tv.calls(), "one start, one wake");
    }

    /// Companion closes during the wait and the actor keeps the session: the notification
    /// ends the wait as a close of the start. The unknown power state does not count as awake.
    #[tokio::test(start_paused = true)]
    async fn start_awake_ends_when_companion_is_not_open() {
        let tv = FakeTv::asleep();
        let flags = SiriFlags::new(VoiceToken::next());
        let lost = async {
            // Fake delay: Companion closes 1 s into the wait.
            tokio::time::sleep(Duration::from_secs(1)).await;
            tv.companion.set(false);
            tv.power.set(AttentionState::Unknown);
            flags.power.notify_one();
        };
        assert_eq!(
            (
                Ended::StartClosed(ratv::Error::Closed.to_string()),
                Duration::from_secs(1)
            ),
            wake(&tv, &flags, &AtomicU64::new(0), lost).await
        );
        assert_eq!((1, 1), tv.calls(), "one start, one wake");
    }

    /// The actor lets go of the session during the wake, also while `turn_on` runs: the wait
    /// ends at once and Siri is not started. An abort, a newer session and a changed
    /// close count give their reason. A let go with no reason is a close of the start.
    #[tokio::test(start_paused = true)]
    async fn start_awake_ends_when_the_actor_lets_go() {
        let start_closed = || Ended::StartClosed(ratv::Error::Closed.to_string());
        let cases = [
            (
                SiriDrop::Aborted,
                false,
                Ended::NotStarted(NoStart::Aborted),
            ),
            (
                SiriDrop::Replaced,
                false,
                Ended::NotStarted(NoStart::Replaced),
            ),
            (SiriDrop::Done, true, Ended::NotStarted(NoStart::Closed)),
            (SiriDrop::Done, false, start_closed()),
        ];
        for (why, disconnect, expected) in cases {
            for hangs in [false, true] {
                let tv = FakeTv {
                    turn_on: Cell::new(if hangs { TurnOn::Hangs } else { TurnOn::Ok }),
                    ..FakeTv::asleep()
                };
                let flags = SiriFlags::new(VoiceToken::next());
                let closes = AtomicU64::new(0);
                let let_go = async {
                    // Part of the time check: the let go comes 1 s into the wait.
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    if disconnect {
                        closes.fetch_add(1, Ordering::Relaxed);
                    }
                    flags.let_go(why);
                };
                let (start, took) = wake(&tv, &flags, &closes, let_go).await;
                assert_eq!(expected, start, "turn_on hangs: {hangs}");
                assert_eq!(Duration::from_secs(1), took, "{expected:?}");
                assert_eq!((1, 1), tv.calls(), "one start, one wake: {expected:?}");
            }
        }
    }

    /// A close count that changed during the wake, with no let go: the check after the
    /// awake state finds it, and Siri is not started again.
    #[tokio::test(start_paused = true)]
    async fn start_awake_checks_the_close_count_when_awake() {
        let tv = FakeTv::asleep();
        let flags = SiriFlags::new(VoiceToken::next());
        let closes = AtomicU64::new(0);
        let awake = async {
            // Fake delay: the awake state comes 1 s into the wait.
            tokio::time::sleep(Duration::from_secs(1)).await;
            closes.fetch_add(1, Ordering::Relaxed);
            tv.power.set(AttentionState::Awake);
            flags.power.notify_one();
        };
        assert_eq!(
            Ended::NotStarted(NoStart::Closed),
            wake(&tv, &flags, &closes, awake).await.0
        );
        assert_eq!((1, 1), tv.calls(), "one start, one wake");
    }

    /// A flag that is set during the first start ends the session before the wake.
    #[tokio::test(start_paused = true)]
    async fn start_awake_makes_no_wake_after_an_abort_in_the_start() {
        let flags = SiriFlags::new(VoiceToken::next());
        let tv = FakeTv {
            abort_in_start: Some(&flags),
            ..FakeTv::asleep()
        };
        let (start, took) = wake(&tv, &flags, &AtomicU64::new(0), std::future::ready(())).await;
        assert_eq!(
            (Ended::NotStarted(NoStart::Aborted), Duration::ZERO),
            (start, took)
        );
        assert_eq!((1, 0), tv.calls(), "one start, no wake");
    }

    /// A let go that came during the first start ends the session before the wake: no wake key
    /// is sent after a close.
    #[tokio::test(start_paused = true)]
    async fn start_awake_makes_no_wake_after_a_let_go_in_the_start() {
        let tv = FakeTv::asleep();
        let flags = SiriFlags::new(VoiceToken::next());
        flags.let_go(SiriDrop::Done);
        let (start, took) = wake(&tv, &flags, &AtomicU64::new(0), std::future::ready(())).await;
        assert_eq!(
            (
                Ended::StartClosed(ratv::Error::Closed.to_string()),
                Duration::ZERO
            ),
            (start, took)
        );
        assert_eq!((1, 0), tv.calls(), "one start, no wake");
    }

    /// The actor lets go of the session while [`relay_audio`] waits for audio on an empty
    /// queue: the wait ends, also while the voice handler keeps the sender of the queue.
    #[tokio::test(start_paused = true)]
    async fn relay_audio_ends_siri_when_the_actor_lets_go_in_the_wait() {
        for why in [SiriDrop::Aborted, SiriDrop::Replaced, SiriDrop::Done] {
            let flags = SiriFlags::new(VoiceToken::next());
            let (_tx, mut rx) = mpsc::channel::<Bytes>(SIRI_QUEUE);
            let (pushed, finished) = (AtomicU32::new(0), AtomicU32::new(0));
            let siri = FakeSiri::new(&pushed, &finished);
            let let_go = async {
                tokio::task::yield_now().await;
                flags.let_go(why);
            };
            let start = tokio::time::Instant::now();
            let (run, ()) = tokio::join!(relay_audio(siri, &mut rx, &flags), let_go);
            assert_eq!(0, sent(run));
            assert_eq!(1, finished.into_inner());
            assert!(start.elapsed() < SIRI_AUDIO_TIMEOUT, "not the timeout");
        }
    }

    /// The actor lets go of the session before [`relay_audio`] waits, while the voice handler
    /// keeps the sender and two chunks are in the queue: both chunks are sent, then Siri ends
    /// with `finish`, without the audio timeout. The queue is closed: the handler cannot add
    /// a chunk.
    #[tokio::test(start_paused = true)]
    async fn relay_audio_sends_the_queue_after_the_actor_let_go() {
        for why in [SiriDrop::Done, SiriDrop::Replaced] {
            let flags = SiriFlags::new(VoiceToken::next());
            let (tx, mut rx) = mpsc::channel(SIRI_QUEUE);
            for _ in 0..2 {
                tx.try_send(Bytes::from_static(b"pcm!")).unwrap();
            }
            flags.let_go(why);
            let (pushed, finished) = (AtomicU32::new(0), AtomicU32::new(0));
            let siri = FakeSiri::new(&pushed, &finished);
            let start = tokio::time::Instant::now();
            let chunks = sent(relay_audio(siri, &mut rx, &flags).await);
            assert_eq!(
                (2, 2, 1),
                (chunks, pushed.into_inner(), finished.into_inner())
            );
            assert!(start.elapsed() < SIRI_AUDIO_TIMEOUT, "not the timeout");
            assert!(tx.is_closed(), "the queue is closed");
            assert!(tx.try_send(Bytes::from_static(b"pcm!")).is_err());
        }
    }

    /// The actor lets go of the session while the voice handler keeps the queue filled: the
    /// audio that is in the queue then is sent, the next chunk of the handler is refused, and
    /// Siri ends with `finish`.
    #[tokio::test(start_paused = true)]
    async fn relay_audio_takes_no_new_audio_after_the_actor_let_go() {
        for why in [SiriDrop::Done, SiriDrop::Replaced] {
            let flags = SiriFlags::new(VoiceToken::next());
            let (tx, mut rx) = mpsc::channel(2);
            let (pushed, finished) = (AtomicU32::new(0), AtomicU32::new(0));
            let siri = FakeSiri::new(&pushed, &finished);
            // Like the voice handler: a place in the queue first, then the chunk.
            let handler = async {
                let mut queued = 0_u32;
                // The limit ends the test when the queue is not closed.
                while queued < 64
                    && let Ok(permit) = tx.reserve().await
                {
                    permit.send(Bytes::from_static(b"pcm!"));
                    queued += 1;
                    if queued == 5 {
                        flags.let_go(why);
                    }
                }
                queued
            };
            let start = tokio::time::Instant::now();
            let (chunks, queued) = tokio::join!(relay_audio(siri, &mut rx, &flags), handler);
            let chunks = sent(chunks);
            // Each queued chunk is sent. At most the queue and one waiting chunk came after
            // the let go.
            assert_eq!(queued, chunks);
            assert!((5..=8).contains(&queued), "{queued}");
            assert_eq!((chunks, 1), (pushed.into_inner(), finished.into_inner()));
            assert!(start.elapsed() < SIRI_AUDIO_TIMEOUT, "not the timeout");
        }
    }

    /// A missing connection has the kind of a refused `voice_start` without a connection. Siri
    /// off is unavailable too, other errors are unexpected.
    #[test]
    fn siri_without_connection_is_unavailable() {
        let kind = |e| {
            siri_result("tv", 1, Err(e), false, false)
                .err()
                .map(|e| e.kind())
        };
        let unavailable = [
            ratv::Error::NotConnected(Protocol::Companion),
            ratv::Error::NotConnected(Protocol::Mrp),
            ratv::Error::SiriDisabled,
            ratv::Error::SiriNotRecording,
        ];
        for e in unavailable {
            assert_eq!(Some(VoiceErrorKind::ServiceUnavailable), kind(e));
        }
        assert_eq!(Some(VoiceErrorKind::Unexpected), kind(ratv::Error::Timeout));
    }

    #[test]
    fn siri_without_audio_is_an_error() {
        let event = |run, quiet| {
            siri_result("tv", 1, run, quiet, false)
                .err()
                .map(|e| e.message().to_owned())
        };
        let sent = |chunks| Ok(SiriRun::Sent(chunks));
        assert_eq!(
            Some("No audio from the Remote".into()),
            event(sent(0), false)
        );
        assert_eq!(None, event(sent(0), true));
        assert_eq!(
            Some("No audio from the Remote".into()),
            event(Err(ratv::Error::SiriNoAudio), false)
        );
        assert_eq!(None, event(Err(ratv::Error::SiriNoAudio), true));
        assert_eq!(None, event(sent(3), false));
        assert!(event(Err(ratv::Error::Timeout), false).is_some());
        assert_eq!(
            Some(
                "Apple TV did not start listening, check that Siri is on: Settings > General > \
                 Siri"
                    .into()
            ),
            event(Err(ratv::Error::SiriNotRecording), false)
        );
        assert_eq!(
            Some("Siri is off on the Apple TV: Settings > General > Siri".into()),
            event(Err(ratv::Error::SiriDisabled), false)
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

    /// A session that did not start Siri is an error only when the connection closed.
    #[test]
    fn siri_not_started_is_an_error_only_when_closed() {
        let event = |no| {
            siri_result("tv", 1, Ok(SiriRun::NotStarted(no)), false, false)
                .err()
                .map(|e| (e.kind(), e.message().to_owned()))
        };
        assert_eq!(
            Some((VoiceErrorKind::ServiceUnavailable, SIRI_CLOSED.into())),
            event(NoStart::Closed)
        );
        assert_eq!(None, event(NoStart::Replaced));
        assert_eq!(None, event(NoStart::Aborted));
    }

    /// A close while Siri starts has the code and text of a close before the start. Other
    /// errors of the start keep their result, also a close after the start.
    #[test]
    fn siri_start_close_is_unavailable() {
        let event = |run, auth_error| {
            siri_result("tv", 1, run, false, auth_error)
                .err()
                .map(|e| (e.kind(), e.message().to_owned()))
        };
        let closed = Some((VoiceErrorKind::ServiceUnavailable, SIRI_CLOSED.into()));
        for e in [ratv::Error::Closed, ratv::Error::Disconnected] {
            assert_eq!(closed, event(start_result(e), false));
        }
        assert_eq!(closed, event(start_result(ratv::Error::Closed), true));
        let no_protocol = ratv::Error::NotConnected;
        assert_eq!(
            event(Err(no_protocol(Protocol::Companion)), false),
            event(start_result(no_protocol(Protocol::Companion)), false)
        );
        assert_eq!(
            Some((VoiceErrorKind::ServiceUnavailable, PAIRING_INVALID.into())),
            event(start_result(no_protocol(Protocol::Mrp)), true)
        );
        assert_eq!(
            Some(VoiceErrorKind::Unexpected),
            event(start_result(ratv::Error::Timeout), false).map(|e| e.0)
        );
        assert_eq!(
            Some(VoiceErrorKind::Unexpected),
            event(Err(ratv::Error::Closed), false).map(|e| e.0)
        );
    }

    /// An Apple TV that did not wake in time is unavailable, with its own text.
    #[test]
    fn siri_not_awake_is_unavailable() {
        let run = Ok(SiriRun::NotAwake(ratv::Error::SiriAsleep));
        assert_eq!(
            Some((
                VoiceErrorKind::ServiceUnavailable,
                SIRI_NOT_AWAKE.to_owned()
            )),
            end_error(run)
        );
    }

    /// After a connect that failed on the pairing, a missing connection tells to pair again.
    /// Other results keep their text.
    #[test]
    fn siri_text_after_auth_error() {
        let event = |run, auth_error| {
            siri_result("tv", 1, run, true, auth_error)
                .err()
                .map(|e| (e.kind(), e.message().to_owned()))
        };
        let not_connected = |p| Err(ratv::Error::NotConnected(p));
        let pair = Some((VoiceErrorKind::ServiceUnavailable, PAIRING_INVALID.into()));
        assert_eq!(pair, event(not_connected(Protocol::Companion), true));
        assert_eq!(pair, event(not_connected(Protocol::Mrp), true));
        assert_ne!(pair, event(not_connected(Protocol::Companion), false));
        assert_eq!(None, event(Ok(SiriRun::Sent(0)), true));
        let timeout = event(Err(ratv::Error::Timeout), true);
        assert_eq!(event(Err(ratv::Error::Timeout), false), timeout);
        assert!(timeout.is_some());
    }
}
