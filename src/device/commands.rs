// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Turn entity actions into Apple TV calls.

use crate::apple_music::browse::{Learned, SessionStart};
use crate::apple_music::ids;
use crate::apple_music::play::{self, Play};
use crate::device::browse::{APP_PREFIX, QUEUE_PREFIX};
use crate::device::state::{Power, Snapshot};
use crate::entities::media_player::{Action, SelectOp, Swipe};
use crate::entities::{SelectKind, select};
use crate::errors::ServiceError;
use crate::logging::RemoteText;
use log::debug;
use ratv::mrp::{
    LanguageOption, RepeatMode, ShuffleMode, SubtitleState, Volume, VolumeCapabilities,
    language_index, skip_interval, subtitle_state,
};
use ratv::{AppleTv, Key, KeyHold, Protocol, SwipeDirection};
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::{Instant, timeout};

/// Time for a swipe.
const SWIPE_TIME: Duration = Duration::from_millis(200);
/// Length of a swipe, as a part of the touch area.
const SWIPE_DISTANCE: f64 = 0.6;
/// Longest wait of a [`Call::MuteToggle`] for the volume capabilities.
const CAPABILITIES_WAIT: Duration = Duration::from_secs(1);

/// Active fast forward or rewind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Seek {
    FastForward,
    Rewind,
}

/// One call to the Apple TV.
#[derive(Debug, Clone, PartialEq)]
pub enum Call {
    TurnOn,
    TurnOff,
    Press(Key),
    Hold(Key, Duration),
    /// Press a key and keep it down, see [`Sender`].
    KeyDown(Key),
    /// Release the key of the last [`Call::KeyDown`].
    KeyUp,
    PlayPause,
    Play,
    Pause,
    Stop,
    Next,
    Previous,
    BeginFastForward,
    EndFastForward,
    BeginRewind,
    EndRewind,
    Seek(f64),
    Skip(f64),
    AppSwitcher,
    ContextMenu,
    ControlCenter,
    /// Level from 0.0 to 1.0, and other outputs that get the same level.
    Volume(f32, Vec<String>),
    Mute(bool),
    /// A mute toggle while the first volume capabilities of the connection can still come:
    /// wait for them, then press the Mute key, or set mute to the value, see
    /// [`mute_key_after_wait`].
    MuteToggle(bool),
    Repeat(RepeatMode),
    Shuffle(ShuffleMode),
    Swipe(Swipe),
    LaunchApp(String),
    /// All output uids of the new group, with the Apple TV.
    SetOutputs(Vec<String>),
    PlayQueueItem(usize),
    EnableLanguage(LanguageOption),
    DisableSubtitles,
    /// The captions button of the iPhone remote.
    ToggleCaptions,
    NextChapter,
    PreviousChapter,
    Like,
    Dislike,
    /// Account id.
    SwitchAccount(String),
    PlaybackRate(f32),
    Sleep(Duration),
    /// Replace the queue of the Music app, see [`play::play`].
    PlayMusic(Box<Play>),
}

/// State that changes how actions are run.
pub struct Planner<'a> {
    pub s: &'a Snapshot,
    /// Changed by the plan. Use it only if the plan succeeds.
    pub seek: &'a mut Option<Seek>,
    /// Power and mute for toggles: the last set values until the device reports them.
    pub power: Power,
    pub muted: Option<bool>,
    /// The first volume capabilities of the connection can still come, so a mute toggle waits
    /// for them.
    pub volume_due: bool,
    /// Set by the plan: it refused an app that is not in the app list, see [`play_media`].
    pub app_missing: bool,
    /// The tokens for the play of an Apple Music id.
    pub music: play::Tokens,
}

impl Planner<'_> {
    /// Add the calls of an action.
    #[allow(
        clippy::too_many_lines,
        reason = "one `match` with an arm for each action"
    )]
    pub fn plan(&mut self, action: &Action, out: &mut Vec<Call>) -> Result<(), ServiceError> {
        if action.needs_power() && self.power == Power::Off {
            out.push(Call::TurnOn);
            self.power = Power::On;
        }
        self.end_seek(action, out);
        let s = self.s;
        let call = match action {
            Action::On => Call::TurnOn,
            Action::Off => Call::TurnOff,
            Action::Toggle => {
                if self.power == Power::On {
                    Call::TurnOff
                } else {
                    Call::TurnOn
                }
            }
            Action::Press(k) => Call::Press(*k),
            Action::Hold(k, d) => Call::Hold(*k, *d),
            Action::KeyDown(k) => Call::KeyDown(*k),
            // ratv wakes the device from the screensaver.
            Action::PlayPause => Call::PlayPause,
            Action::PlayPauseKey => Call::Press(Key::PlayPause),
            Action::Play => Call::Play,
            Action::Pause => Call::Pause,
            Action::Stop => Call::Stop,
            Action::Next => Call::Next,
            Action::Previous => Call::Previous,
            Action::FastForwardBegin => {
                *self.seek = Some(Seek::FastForward);
                Call::BeginFastForward
            }
            Action::RewindBegin => {
                *self.seek = Some(Seek::Rewind);
                Call::BeginRewind
            }
            Action::FastForwardEnd => Call::EndFastForward,
            Action::RewindEnd => Call::EndRewind,
            Action::Seek(p) => Call::Seek(*p),
            Action::Skip(forward) => {
                // ratv seeks instead if the app has no skip command, and while paused.
                if *forward {
                    Call::Skip(skip_interval(s.skip_forward_interval))
                } else {
                    Call::Skip(-skip_interval(s.skip_backward_interval))
                }
            }
            Action::Volume(v) => {
                let others = if s.global_volume {
                    s.grouped_uids().map(str::to_string).collect()
                } else {
                    Vec::new()
                };
                Call::Volume(f32::from(*v) / 100.0, others)
            }
            Action::VolumeUp => Call::Press(Key::VolumeUp),
            Action::VolumeDown => Call::Press(Key::VolumeDown),
            // The Apple TV cannot set mute: the Mute key toggles it.
            Action::MuteToggle if s.mute_key => Call::Press(Key::Mute),
            Action::MuteToggle if self.volume_due => Call::MuteToggle(self.muted != Some(true)),
            Action::MuteToggle => Call::Mute(self.muted != Some(true)),
            Action::Mute(m) => Call::Mute(*m),
            Action::Repeat(m) => Call::Repeat(*m),
            Action::Shuffle(m) => Call::Shuffle(*m),
            Action::Swipe(d) => Call::Swipe(*d),
            Action::AppSwitcher => Call::AppSwitcher,
            Action::ContextMenu => Call::ContextMenu,
            Action::ControlCenter => Call::ControlCenter,
            // The names are the unique names of the lists, so the index tells which entry.
            Action::SelectSource(name) => {
                let i = select::app_names(s)
                    .iter()
                    .position(|n| *n == *name)
                    .ok_or_else(|| {
                        ServiceError::BadRequest(format!("Unknown source: {}", RemoteText(name)))
                    })?;
                Call::LaunchApp(s.apps[i].bundle_id.clone())
            }
            Action::SelectSoundMode(name) => {
                let i = select::output_names(s)
                    .iter()
                    .position(|n| *n == *name)
                    .ok_or_else(|| {
                        ServiceError::BadRequest(format!(
                            "Unknown sound mode: {}",
                            RemoteText(name)
                        ))
                    })?;
                self.outputs(i)?
            }
            Action::PlayMedia(id) => play_media(s, id, self.music, &mut self.app_missing)?,
            Action::CycleAudioTrack => {
                let next = next_language(&s.audio_languages, s.audio_language.as_ref())
                    .ok_or_else(|| ServiceError::BadRequest("No audio tracks".into()))?;
                Call::EnableLanguage(next.clone())
            }
            Action::CycleSubtitle => {
                if s.subtitle_languages.is_empty() {
                    return Err(ServiceError::BadRequest("No subtitles".into()));
                }
                // Off, then each subtitle, then off again. Shown as off like the select.
                let current = match subtitle_state(
                    &s.subtitle_languages,
                    s.subtitle_language.as_ref(),
                    s.captions_enabled,
                ) {
                    Some(SubtitleState::Track(i)) => Some(i),
                    // If the Auto option is in the list, the entry after it is next.
                    Some(SubtitleState::Auto) => s
                        .subtitle_language
                        .as_ref()
                        .and_then(|c| language_index(&s.subtitle_languages, c)),
                    Some(SubtitleState::Off) | None => None,
                };
                match current {
                    Some(i) if i + 1 >= s.subtitle_languages.len() => Call::DisableSubtitles,
                    Some(i) => Call::EnableLanguage(s.subtitle_languages[i + 1].clone()),
                    None => Call::EnableLanguage(s.subtitle_languages[0].clone()),
                }
            }
            Action::ToggleCaptions => Call::ToggleCaptions,
            // No call: the device actor runs it when the command comes.
            Action::ClearImageCache => return Ok(()),
            Action::NextChapter => Call::NextChapter,
            Action::PreviousChapter => Call::PreviousChapter,
            Action::Like => Call::Like,
            Action::Dislike => Call::Dislike,
            Action::Select(kind, op) => self.select(*kind, op)?,
        };
        check_support(s, &call)?;
        // Later actions of the same command see the new power and mute state.
        match call {
            Call::TurnOn => self.power = Power::On,
            Call::TurnOff => self.power = Power::Off,
            Call::Mute(m) | Call::MuteToggle(m) => self.muted = Some(m),
            _ => {}
        }
        out.push(call);
        Ok(())
    }

    /// End an active fast forward or rewind before other playback actions.
    fn end_seek(&mut self, action: &Action, out: &mut Vec<Call>) {
        let begin = match action {
            Action::FastForwardBegin => Some(Seek::FastForward),
            Action::RewindBegin => Some(Seek::Rewind),
            _ => None,
        };
        if begin.is_none() && !action.ends_seek() {
            return;
        }
        // The end actions send their own call. Also end the other one if it is active.
        let own = match action {
            Action::FastForwardEnd => Some(Seek::FastForward),
            Action::RewindEnd => Some(Seek::Rewind),
            _ => None,
        };
        // A begin of the active one does not end it.
        let keep = own.or(begin);
        if let Some(seek) = self.seek.take()
            && Some(seek) != keep
        {
            out.push(match seek {
                Seek::FastForward => Call::EndFastForward,
                Seek::Rewind => Call::EndRewind,
            });
        }
    }

    fn select(&self, kind: SelectKind, op: &SelectOp) -> Result<Call, ServiceError> {
        let s = self.s;
        let options = select::options(s, kind);
        // Only next and previous read the current option.
        let current = match op {
            SelectOp::Next { .. } | SelectOp::Previous { .. }
                if kind == SelectKind::Subtitles && select::unlisted_auto(s) =>
            {
                options.first().cloned()
            }
            SelectOp::Next { .. } | SelectOp::Previous { .. } => {
                select::current(s, kind, super::now())
            }
            _ => None,
        };
        let i = select::resolve(op, &options, current.as_deref())?;
        Ok(match kind {
            SelectKind::App => Call::LaunchApp(s.apps[i].bundle_id.clone()),
            SelectKind::AudioOutput => self.outputs(i)?,
            SelectKind::AudioLanguage => Call::EnableLanguage(s.audio_languages[i].clone()),
            SelectKind::Subtitles if i == 0 => Call::DisableSubtitles,
            SelectKind::Subtitles => Call::EnableLanguage(s.subtitle_languages[i - 1].clone()),
            SelectKind::Account => Call::SwitchAccount(s.accounts[i].id.clone()),
            SelectKind::Chapter => {
                let start = s.chapters[i]
                    .start
                    .ok_or_else(|| ServiceError::BadRequest("Chapter has no start".into()))?;
                Call::Seek(start)
            }
            SelectKind::UpNext => Call::PlayQueueItem(i),
            SelectKind::PlaybackSpeed => Call::PlaybackRate(s.supported_rates[i]),
            SelectKind::Shuffle => Call::Shuffle(select::shuffle_mode(i)),
            SelectKind::Repeat => Call::Repeat(select::repeat_mode(i)),
        })
    }

    /// Call to switch to an output combination.
    fn outputs(&self, combo: usize) -> Result<Call, ServiceError> {
        let own = self.s.own_output_uid.as_ref().ok_or_else(|| {
            ServiceError::ServiceUnavailable("Output id of the Apple TV is not known".into())
        })?;
        let combo = &self.s.output_combos[combo];
        let mut uids = Vec::with_capacity(combo.uids.len() + 1);
        uids.push(own.clone());
        uids.extend(combo.uids.iter().cloned());
        Ok(Call::SetOutputs(uids))
    }
}

/// Fail fast when the snapshot has no command list, with a text that says so. The list is empty
/// while nothing plays, for a short time after Companion reported a new item, for an app that
/// sends no list, and while MRP has sent no list. Runs when the call is planned, after the answer
/// to the Remote, so its error is only logged. The snapshot list can lag the live list for a
/// short time.
///
/// ratv sends shuffle and repeat without a command list, and refuses a rate without one with
/// the same error as an app that does not list it. With a list, ratv checks all three, see
/// `ServiceError::from`.
fn check_support(s: &Snapshot, call: &Call) -> Result<(), ServiceError> {
    if !s.commands.is_empty() {
        return Ok(());
    }
    let name = match call {
        Call::PlaybackRate(_) => "playback speed",
        Call::Repeat(_) => "repeat",
        Call::Shuffle(_) => "shuffle",
        _ => return Ok(()),
    };
    Err(ServiceError::NotSupported(format!(
        "No command list from the Apple TV: {name} is not available"
    )))
}

/// Play an app, an Up Next item or an Apple Music id. An Apple Music id is never opened as an
/// app, see [`play::plan`] with `music`. With a known app list, an app that is not in it is not
/// found: the Apple TV answers the launch of such an app without an error and opens nothing.
/// The app list is read every 5 minutes, so an app that was installed after its last read
/// is not found either. `app_missing` is set for an app that is not found: the device actor
/// then reads the app list again, so a later command finds an app that is installed.
fn play_media(
    s: &Snapshot,
    id: &str,
    music: play::Tokens,
    app_missing: &mut bool,
) -> Result<Call, ServiceError> {
    if id.starts_with(ids::PREFIX) {
        return play::plan(id, music).map(|p| Call::PlayMusic(Box::new(p)));
    }
    if let Some(queue_id) = id.strip_prefix(QUEUE_PREFIX) {
        // Only the index works: the device rejects content ids.
        let index = s
            .up_next
            .iter()
            .position(|q| q.id.as_deref() == Some(queue_id))
            .ok_or_else(|| {
                ServiceError::NotFound(format!("Item not in Up Next: {}", RemoteText(queue_id)))
            })?;
        return Ok(Call::PlayQueueItem(index));
    }
    let bundle_id = id.strip_prefix(APP_PREFIX).unwrap_or(id);
    if bundle_id.is_empty() {
        return Err(ServiceError::BadRequest("Empty media_id".into()));
    }
    if !s.apps.is_empty() && !s.apps.iter().any(|a| a.bundle_id == bundle_id) {
        *app_missing = true;
        return Err(ServiceError::NotFound(format!(
            "App not installed: {}",
            RemoteText(bundle_id)
        )));
    }
    Ok(Call::LaunchApp(bundle_id.to_string()))
}

fn next_language<'a>(
    options: &'a [LanguageOption],
    current: Option<&LanguageOption>,
) -> Option<&'a LanguageOption> {
    let next = current
        .and_then(|c| language_index(options, c))
        .map_or(0, |i| (i + 1) % options.len().max(1));
    options.get(next)
}

impl Call {
    /// The call sends one message to the device, so after [`ratv::Error::Closed`] nothing of it
    /// was sent. Presses, holds and calls that try another way after an error send more.
    /// `launch_app` sends its second request only after the device answered that it has no
    /// handler for the first, so the first request opened nothing. A press is unsent after
    /// `Closed` for another reason, see [`Self::unsent_when_closed`].
    ///
    /// Check on each ratv update: the list must match what the ratv calls in [`Sender::exec`]
    /// send. The test helper `sends_one_message` names the ratv call of each entry, and the
    /// test `one_message_list` checks each kind of call against it.
    pub const fn one_message(&self) -> bool {
        match self {
            Self::KeyDown(_)
            | Self::KeyUp
            | Self::Seek(_)
            | Self::Mute(_)
            | Self::Repeat(_)
            | Self::Shuffle(_)
            | Self::LaunchApp(_)
            | Self::SetOutputs(_)
            | Self::PlayQueueItem(_)
            | Self::EnableLanguage(_)
            | Self::DisableSubtitles
            | Self::ToggleCaptions
            | Self::Like
            | Self::Dislike
            | Self::SwitchAccount(_)
            | Self::PlaybackRate(_) => true,
            Self::Volume(_, others) => others.is_empty(),
            _ => false,
        }
    }

    /// After [`ratv::Error::Closed`] nothing of the call was sent: a call of one message, see
    /// [`Self::one_message`], or a press. The Apple TV gets both key events of a press or
    /// neither, over Companion and over MRP. A [`Self::MuteToggle`] sends a press or the one
    /// message of set mute, and its wait sends nothing.
    ///
    /// Check on each ratv update: `press` of the Companion client and of the MRP client must
    /// queue its two events together, and `AppleTv::press` must use one protocol for a call.
    pub const fn unsent_when_closed(&self) -> bool {
        self.one_message() || matches!(self, Self::Press(_) | Self::MuteToggle(_))
    }
}

/// Error of a run of calls.
#[derive(Debug)]
pub struct RunError {
    pub error: CallError,
    /// Nothing of the run was sent, so it can be sent again.
    pub unsent: bool,
}

/// Error of one call of [`Sender::exec`].
#[derive(Debug)]
pub enum CallError {
    /// The error of ratv.
    Tv(ratv::Error),
    /// The song read of a [`Call::PlayMusic`] failed, its songs cannot be played, or the Apple TV
    /// refused them with a reason that the driver names. A new connection cannot help.
    Music(ServiceError),
}

impl From<ratv::Error> for CallError {
    fn from(e: ratv::Error) -> Self {
        Self::Tv(e)
    }
}

impl From<CallError> for ServiceError {
    fn from(e: CallError) -> Self {
        match e {
            CallError::Tv(e) => e.into(),
            CallError::Music(e) => e,
        }
    }
}

impl CallError {
    /// The handle has no client for the protocol of the call.
    pub const fn missing(&self) -> bool {
        matches!(self, Self::Tv(ratv::Error::NotConnected(_)))
    }

    /// No answer, or the Apple TV does not read, see [`crate::errors::timed_out`]. An error of
    /// Apple Music is none.
    pub fn timed_out(&self) -> bool {
        matches!(self, Self::Tv(e) if crate::errors::timed_out(e))
    }

    /// Nothing of the call was sent and a new connection can help, see [`not_sent`]. An error of
    /// Apple Music is none.
    pub const fn not_sent(&self, unsent_when_closed: bool) -> bool {
        match self {
            Self::Tv(e) => not_sent(e, unsent_when_closed),
            Self::Music(_) => false,
        }
    }
}

/// Run the calls in order, each one with `step`: [`Sender::exec`] for the device. Stops
/// at the first error. On error, `unsent` is `true` only if the first call failed and sent
/// nothing (see [`CallError::not_sent`]).
pub async fn exec_all(
    calls: Vec<Call>,
    mut step: impl AsyncFnMut(Call) -> Result<(), CallError>,
) -> Result<(), RunError> {
    for (i, call) in calls.into_iter().enumerate() {
        let unsent_when_closed = call.unsent_when_closed();
        if let Err(error) = step(call).await {
            let unsent = i == 0 && error.not_sent(unsent_when_closed);
            return Err(RunError { error, unsent });
        }
    }
    Ok(())
}

/// Nothing of a call was sent and a new connection can help: it had no connection, or the
/// connection was closed before the call sent a message (`unsent_when_closed`, see
/// [`Call::unsent_when_closed`]).
const fn not_sent(e: &ratv::Error, unsent_when_closed: bool) -> bool {
    match e {
        ratv::Error::NotConnected(_) => true,
        ratv::Error::Closed => unsent_when_closed,
        _ => false,
    }
}

/// Runs calls on the handle of a device and keeps the key that a call holds down.
///
/// When this is dropped with a key down, ratv queues the release of the key.
pub struct Sender {
    tv: AppleTv,
    /// The key of the last [`Call::KeyDown`], until [`Call::KeyUp`] releases it.
    key: Option<KeyHold>,
    /// A [`Call::MuteToggle`] has waited for the volume capabilities. The next one does not
    /// wait, so all calls of a command wait at most [`CAPABILITIES_WAIT`].
    waited: bool,
    /// How the song read of a [`Call::PlayMusic`] starts its session.
    music: Option<SessionStart>,
    /// What the song read learned about the Music User Token.
    learned: Option<Learned>,
}

impl Sender {
    /// A sender on `tv`. `music`: for the song read of a [`Call::PlayMusic`].
    pub const fn new(tv: AppleTv, music: Option<SessionStart>) -> Self {
        Self {
            tv,
            key: None,
            waited: false,
            music,
            learned: None,
        }
    }

    /// What the song read of a [`Call::PlayMusic`] learned about the Music User Token.
    pub const fn take_learned(&mut self) -> Option<Learned> {
        self.learned.take()
    }

    /// Run one call.
    pub async fn exec(&mut self, call: Call) -> Result<(), CallError> {
        let tv = &self.tv;
        let result = match call {
            Call::PlayMusic(p) => {
                // Boxed: the song read makes the future large.
                let (result, learned) = Box::pin(play::play(tv, &p, self.music.take())).await;
                self.learned = learned;
                return result;
            }
            Call::KeyDown(k) => {
                // A key that is still down is released first: its drop queues the release
                // before the new key down.
                self.key = None;
                self.key = Some(tv.key_down(k).await?);
                Ok(())
            }
            // Without a key down there is nothing to release.
            Call::KeyUp => match self.key.take() {
                Some(key) => key.release().await,
                None => Ok(()),
            },
            Call::TurnOn => tv.turn_on().await,
            Call::TurnOff => tv.turn_off().await,
            Call::Press(k) => tv.press(k).await,
            Call::Hold(k, d) => tv.hold(k, d).await,
            Call::PlayPause => tv.play_pause().await,
            Call::Play => tv.play().await,
            Call::Pause => tv.pause().await,
            Call::Stop => tv.stop().await,
            Call::Next => tv.next().await,
            Call::Previous => tv.previous().await,
            Call::BeginFastForward => tv.begin_fast_forward().await,
            Call::EndFastForward => tv.end_fast_forward().await,
            Call::BeginRewind => tv.begin_rewind().await,
            Call::EndRewind => tv.end_rewind().await,
            Call::Seek(p) => tv.seek(p).await,
            Call::Skip(sec) => tv.skip(sec).await,
            Call::AppSwitcher => tv.app_switcher().await,
            Call::ContextMenu => tv.context_menu().await,
            Call::ControlCenter => tv.control_center().await,
            Call::Volume(level, others) => {
                tv.set_volume(level).await?;
                if let Some(mrp) = tv.mrp().filter(|m| m.is_connected()) {
                    for uid in &others {
                        mrp.set_output_volume(uid, level).await?;
                    }
                }
                Ok(())
            }
            Call::Mute(m) => tv.set_muted(m).await,
            Call::MuteToggle(m) => {
                // `volume()` of the handle also returns the channel of a closed MRP client.
                let volume = tv
                    .mrp()
                    .filter(|c| c.is_connected())
                    .map(ratv::mrp::Client::volume);
                let limit = if std::mem::replace(&mut self.waited, true) {
                    Duration::ZERO
                } else {
                    CAPABILITIES_WAIT
                };
                if mute_key_after_wait(volume, limit).await {
                    tv.press(Key::Mute).await
                } else {
                    tv.set_muted(m).await
                }
            }
            Call::Repeat(m) => tv.set_repeat(m).await,
            Call::Shuffle(m) => tv.set_shuffle(m).await,
            Call::Swipe(d) => {
                let direction = match d {
                    Swipe::Left => SwipeDirection::Left,
                    Swipe::Right => SwipeDirection::Right,
                    Swipe::Up => SwipeDirection::Up,
                    Swipe::Down => SwipeDirection::Down,
                };
                tv.swipe_direction(direction, SWIPE_DISTANCE, SWIPE_TIME)
                    .await
            }
            Call::LaunchApp(id) => tv.launch_app(&id).await,
            Call::SetOutputs(uids) => {
                let mrp = tv.mrp().ok_or(ratv::Error::NotConnected(Protocol::Mrp))?;
                let uids: Vec<&str> = uids.iter().map(String::as_str).collect();
                mrp.set_outputs(&uids).await
            }
            Call::PlayQueueItem(i) => tv.play_queue_item(i).await,
            Call::EnableLanguage(o) => tv.enable_language(&o).await,
            Call::DisableSubtitles => tv.disable_subtitles().await,
            Call::ToggleCaptions => tv.toggle_captions().await,
            Call::NextChapter => tv.next_chapter().await,
            Call::PreviousChapter => tv.previous_chapter().await,
            Call::Like => tv.set_liked(true).await,
            Call::Dislike => tv.set_disliked(true).await,
            Call::SwitchAccount(id) => tv.switch_account(&id).await,
            Call::PlaybackRate(r) => tv.set_playback_rate(r).await,
            Call::Sleep(d) => {
                tokio::time::sleep(d).await;
                Ok(())
            }
        };
        result.map_err(CallError::Tv)
    }
}

/// The choice of a [`Call::MuteToggle`]. Waits at most `limit` until `volume` has the volume
/// capabilities, and logs the time. `true`: they lack the mute flag, so the Mute key toggles the
/// mute, as with [`Snapshot::mute_key`]. `false`: set mute. This is also the choice without
/// capabilities after the wait, and without `volume`: MRP is not open.
async fn mute_key_after_wait(volume: Option<watch::Receiver<Volume>>, limit: Duration) -> bool {
    let Some(mut volume) = volume else {
        return false;
    };
    let start = Instant::now();
    let known = volume.wait_for(|v| v.capabilities.is_some());
    // No value: the time is over, or MRP closed.
    let capabilities = match timeout(limit, known).await {
        Ok(Ok(v)) => v.capabilities,
        _ => None,
    };
    let key = capabilities.is_some_and(|c| !c.contains(VolumeCapabilities::MUTE));
    debug!(
        "mute_toggle: waited {} ms for the volume capabilities, got {capabilities:?}: {}",
        start.elapsed().as_millis(),
        if key {
            "press the Mute key"
        } else {
            "set mute"
        }
    );
    key
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::state::AppInfo;
    use ratv::mrp::Command;

    fn plan(s: &Snapshot, seek: &mut Option<Seek>, actions: &[Action]) -> Vec<Call> {
        let mut p = Planner {
            s,
            seek,
            power: s.power,
            muted: s.muted,
            volume_due: false,
            app_missing: false,
            music: play::Tokens::default(),
        };
        let mut out = Vec::new();
        for a in actions {
            p.plan(a, &mut out).expect("plan");
        }
        out
    }

    #[test]
    fn equal_names_select_their_own_entry() {
        let app = |id: &str| AppInfo {
            bundle_id: id.into(),
            name: "TV".into(),
        };
        let mut s = Snapshot {
            name: "Den".into(),
            own_output_uid: Some("ATV".into()),
            ..Snapshot::default()
        };
        s.set_apps(vec![app("a"), app("b")]);
        s.set_airplay_devices(vec![
            ("K1".into(), "Kitchen".into()),
            ("K2".into(), "Kitchen".into()),
        ]);
        let account = |id: &str| crate::device::state::AccountInfo {
            id: id.into(),
            name: "Sam".into(),
        };
        s.set_accounts(vec![account("1"), account("2")]);
        let option = |kind, name: &str| Action::Select(kind, SelectOp::Option(name.into()));
        let calls = plan(
            &s,
            &mut None,
            &[
                Action::SelectSource("TV".into()),
                Action::SelectSource("TV (2)".into()),
                option(SelectKind::App, "TV (2)"),
                Action::SelectSoundMode("Den, Kitchen".into()),
                Action::SelectSoundMode("Den, Kitchen (2)".into()),
                option(SelectKind::AudioOutput, "Den, Kitchen (2)"),
                option(SelectKind::Account, "Sam"),
                option(SelectKind::Account, "Sam (2)"),
            ],
        );
        let outputs = |uid: &str| Call::SetOutputs(vec!["ATV".into(), uid.into()]);
        assert_eq!(
            vec![
                Call::LaunchApp("a".into()),
                Call::LaunchApp("b".into()),
                Call::LaunchApp("b".into()),
                outputs("K1"),
                outputs("K2"),
                outputs("K2"),
                Call::SwitchAccount("1".into()),
                Call::SwitchAccount("2".into()),
            ],
            calls
        );
    }

    #[test]
    fn only_surely_unsent_runs_are_sent_again() {
        let closed = ratv::Error::Closed;
        assert!(not_sent(&ratv::Error::NotConnected(Protocol::Mrp), false));
        assert!(not_sent(&closed, true));
        assert!(
            !not_sent(&closed, false),
            "a hold can have sent its key down"
        );
        for e in [
            ratv::Error::Disconnected,
            ratv::Error::SendTimeout("x"),
            ratv::Error::QueueFull,
            ratv::Error::NoAnswer("x"),
        ] {
            assert!(!not_sent(&e, true), "{e}");
        }
        assert!(Call::LaunchApp("app".into()).one_message());
        assert!(Call::KeyDown(Key::Select).one_message());
        assert!(Call::Volume(0.5, Vec::new()).one_message());
        assert!(!Call::Volume(0.5, vec!["uid".into()]).one_message());
        for call in [
            Call::Press(Key::Select),
            Call::TurnOn,
            Call::PlayPause,
            Call::Next,
            Call::NextChapter,
        ] {
            assert!(!call.one_message(), "{call:?}");
        }
    }

    #[test]
    fn a_press_is_unsent_when_closed() {
        assert!(Call::Press(Key::Select).unsent_when_closed());
        assert!(Call::MuteToggle(true).unsent_when_closed());
        assert!(Call::KeyDown(Key::Select).unsent_when_closed());
        assert!(Call::Volume(0.5, Vec::new()).unsent_when_closed());
        for call in [
            Call::Hold(Key::Select, Duration::from_secs(1)),
            Call::ControlCenter,
            Call::AppSwitcher,
            Call::ContextMenu,
            Call::TurnOn,
            Call::PlayPause,
            Call::Volume(0.5, vec!["uid".into()]),
        ] {
            assert!(!call.unsent_when_closed(), "{call:?}");
        }
    }

    /// A press that is the first call and fails with `Closed` is unsent. It is not unsent with
    /// `Disconnected`, the error of a press that may be sent, or as a later call.
    #[tokio::test]
    async fn a_closed_press_is_unsent_only_as_the_first_call() {
        let press = || Call::Press(Key::Up);
        let fails = |error: fn() -> ratv::Error| {
            async move |call: Call| {
                if call == Call::Press(Key::Up) {
                    Err(CallError::Tv(error()))
                } else {
                    Ok(())
                }
            }
        };
        let end = exec_all(vec![press()], fails(|| ratv::Error::Closed)).await;
        assert!(end.expect_err("the press fails").unsent);

        let end = exec_all(vec![press()], fails(|| ratv::Error::Disconnected)).await;
        assert!(!end.expect_err("the press fails").unsent);

        let calls = vec![Call::Press(Key::Down), press()];
        let end = exec_all(calls, fails(|| ratv::Error::Closed)).await;
        assert!(
            !end.expect_err("the press fails").unsent,
            "the first press was sent"
        );
    }

    /// A play without MRP is unsent, so it is sent once more after the join. A failed song read
    /// is not: a new connection cannot help.
    #[tokio::test]
    async fn an_unsent_play() {
        let play = || vec![Call::PlayMusic(Box::new(Play::Song(1)))];
        let no_mrp = async |_| Err(CallError::Tv(ratv::Error::NotConnected(Protocol::Mrp)));
        let end = exec_all(play(), no_mrp).await.expect_err("no MRP");
        assert!(end.unsent && end.error.missing());
        let read = async |_| Err(CallError::Music(ServiceError::Timeout));
        let end = exec_all(play(), read).await.expect_err("a failed read");
        assert!(!end.unsent && !end.error.missing() && !end.error.timed_out());
        assert_eq!(ServiceError::Timeout, end.error.into());
    }

    /// Check on each ratv update. `true`: the ratv call in [`Sender::exec`] sends one message and
    /// tries no other way after an error. The `match` has no wildcard arm, so each new call
    /// needs a choice here. Add a new call to `one_message_list` too.
    fn sends_one_message(call: &Call) -> bool {
        match call {
            // One call each, in this order: `key_down`, `KeyHold::release`, `seek`, `set_muted`,
            // `set_repeat`, `set_shuffle`, `launch_app`, `mrp::Client::set_outputs`,
            // `play_queue_item`, `enable_language`, `disable_subtitles`, `toggle_captions`,
            // `set_liked`, `set_disliked`, `switch_account`, `set_playback_rate`.
            // `launch_app` sends a second request only after the device answered that it has
            // no handler for the first.
            // `key_down` sends the key down over one protocol. `KeyHold::release` sends the key
            // up over the protocol of the key down.
            Call::KeyDown(_)
            | Call::KeyUp
            | Call::Seek(_)
            | Call::Mute(_)
            | Call::Repeat(_)
            | Call::Shuffle(_)
            | Call::LaunchApp(_)
            | Call::SetOutputs(_)
            | Call::PlayQueueItem(_)
            | Call::EnableLanguage(_)
            | Call::DisableSubtitles
            | Call::ToggleCaptions
            | Call::Like
            | Call::Dislike
            | Call::SwitchAccount(_)
            | Call::PlaybackRate(_) => true,
            // `set_volume`, then one `set_output_volume` for each other output.
            Call::Volume(_, others) => others.is_empty(),
            // More than one message, or another way after an error. A sleep sends nothing.
            // A mute toggle that waits sends `set_muted` or `press`.
            Call::TurnOn
            | Call::TurnOff
            | Call::Press(_)
            | Call::Hold(..)
            | Call::PlayPause
            | Call::Play
            | Call::Pause
            | Call::Stop
            | Call::Next
            | Call::Previous
            | Call::BeginFastForward
            | Call::EndFastForward
            | Call::BeginRewind
            | Call::EndRewind
            | Call::Skip(_)
            | Call::AppSwitcher
            | Call::ContextMenu
            | Call::ControlCenter
            | Call::MuteToggle(_)
            | Call::Swipe(_)
            | Call::NextChapter
            | Call::PreviousChapter
            | Call::Sleep(_)
            | Call::PlayMusic(_) => false,
        }
    }

    #[test]
    fn one_message_list() {
        let calls = [
            Call::TurnOn,
            Call::TurnOff,
            Call::Press(Key::Select),
            Call::Hold(Key::Select, Duration::from_secs(1)),
            Call::KeyDown(Key::Select),
            Call::KeyUp,
            Call::PlayPause,
            Call::Play,
            Call::Pause,
            Call::Stop,
            Call::Next,
            Call::Previous,
            Call::BeginFastForward,
            Call::EndFastForward,
            Call::BeginRewind,
            Call::EndRewind,
            Call::Seek(1.0),
            Call::Skip(10.0),
            Call::AppSwitcher,
            Call::ContextMenu,
            Call::ControlCenter,
            Call::Volume(0.5, Vec::new()),
            Call::Volume(0.5, vec!["uid".into()]),
            Call::Mute(true),
            Call::MuteToggle(true),
            Call::Repeat(RepeatMode::All),
            Call::Shuffle(ShuffleMode::Songs),
            Call::Swipe(Swipe::Left),
            Call::LaunchApp("app".into()),
            Call::SetOutputs(vec!["uid".into()]),
            Call::PlayQueueItem(0),
            Call::EnableLanguage(LanguageOption::default()),
            Call::DisableSubtitles,
            Call::ToggleCaptions,
            Call::NextChapter,
            Call::PreviousChapter,
            Call::Like,
            Call::Dislike,
            Call::SwitchAccount("id".into()),
            Call::PlaybackRate(1.0),
            Call::Sleep(Duration::ZERO),
            Call::PlayMusic(Box::new(Play::Song(1))),
        ];
        for call in &calls {
            assert_eq!(sends_one_message(call), call.one_message(), "{call:?}");
        }
        // 41 kinds of calls, and the volume call two times.
        let kinds: std::collections::HashSet<_> =
            calls.iter().map(std::mem::discriminant).collect();
        assert_eq!(41, kinds.len());
        assert_eq!(42, calls.len());
    }

    #[test]
    fn select_ops_give_the_right_option() {
        let mut s = Snapshot {
            commands: vec![Command::Play],
            ..Snapshot::default()
        };
        let select = |op| Action::Select(SelectKind::Repeat, op);
        // Repeat is "One", the last option.
        s.repeat = Some(RepeatMode::One);
        assert_eq!(
            vec![
                Call::Repeat(RepeatMode::Off),
                Call::Repeat(RepeatMode::All),
                Call::Repeat(RepeatMode::Off),
                Call::Repeat(RepeatMode::One),
                Call::Repeat(RepeatMode::All),
            ],
            plan(
                &s,
                &mut None,
                &[
                    select(SelectOp::Next { cycle: true }),
                    select(SelectOp::Previous { cycle: true }),
                    select(SelectOp::First),
                    select(SelectOp::Last),
                    select(SelectOp::Option("All".into())),
                ]
            )
        );
        let shuffle =
            |name: &str| Action::Select(SelectKind::Shuffle, SelectOp::Option(name.into()));
        assert_eq!(
            vec![
                Call::Shuffle(ShuffleMode::Off),
                Call::Shuffle(ShuffleMode::Songs),
                Call::Shuffle(ShuffleMode::Albums),
            ],
            plan(
                &s,
                &mut None,
                &[shuffle("Off"), shuffle("Songs"), shuffle("Albums")]
            )
        );
    }

    #[test]
    fn power_on_before_commands() {
        let s = Snapshot {
            power: Power::Off,
            ..Snapshot::default()
        };
        let calls = plan(
            &s,
            &mut None,
            &[Action::Press(Key::Up), Action::Press(Key::Down)],
        );
        assert_eq!(
            vec![Call::TurnOn, Call::Press(Key::Up), Call::Press(Key::Down)],
            calls
        );
        assert_eq!(vec![Call::TurnOn], plan(&s, &mut None, &[Action::Toggle]));
        assert_eq!(
            vec![Call::TurnOn, Call::KeyDown(Key::Up)],
            plan(&s, &mut None, &[Action::KeyDown(Key::Up)])
        );
        assert_eq!(
            vec![Call::TurnOn, Call::Press(Key::Up)],
            plan(&s, &mut None, &[Action::On, Action::Press(Key::Up)])
        );
        assert_eq!(
            vec![Call::TurnOn, Call::TurnOff],
            plan(&s, &mut None, &[Action::Toggle, Action::Toggle])
        );
    }

    #[test]
    fn mute_toggle_sees_earlier_toggle() {
        let s = Snapshot {
            muted: Some(false),
            ..Snapshot::default()
        };
        assert_eq!(
            vec![Call::Mute(true), Call::Mute(false)],
            plan(&s, &mut None, &[Action::MuteToggle, Action::MuteToggle])
        );
    }

    /// With the Mute key rule, each mute toggle is one press of the Mute key, whatever the mute
    /// state is. Mute and unmute set mute.
    #[test]
    fn mute_toggle_presses_the_mute_key() {
        let mut s = Snapshot {
            mute_key: true,
            ..Snapshot::default()
        };
        let toggles = [Action::MuteToggle, Action::MuteToggle];
        for muted in [None, Some(false), Some(true)] {
            s.muted = muted;
            assert_eq!(
                vec![Call::Press(Key::Mute), Call::Press(Key::Mute)],
                plan(&s, &mut None, &toggles),
                "{muted:?}"
            );
        }
        assert_eq!(
            vec![Call::Mute(true), Call::Mute(false)],
            plan(&s, &mut None, &[Action::Mute(true), Action::Mute(false)])
        );
    }

    /// The Mute key rule follows the volume capabilities: on only when they are known and lack
    /// the mute flag.
    #[test]
    fn mute_toggle_follows_the_volume_capabilities() {
        use ratv::mrp::{Volume, VolumeCapabilities};
        let relative = VolumeCapabilities::RELATIVE;
        for (capabilities, call) in [
            (None, Call::Mute(true)),
            (Some(relative), Call::Press(Key::Mute)),
            (Some(VolumeCapabilities(0)), Call::Press(Key::Mute)),
            (Some(relative | VolumeCapabilities::MUTE), Call::Mute(true)),
        ] {
            let mut s = Snapshot::default();
            let mut volume = Volume::default();
            volume.muted = Some(false);
            volume.capabilities = capabilities;
            s.update_volume(&volume);
            assert_eq!(
                vec![call],
                plan(&s, &mut None, &[Action::MuteToggle]),
                "{capabilities:?}"
            );
        }
    }

    /// While the first volume capabilities can still come, a mute toggle without the Mute key
    /// rule is a call that waits for them. It has the value of set mute, and a later toggle
    /// sees it. With the Mute key rule there is no wait. Mute and unmute set mute.
    #[test]
    fn mute_toggle_waits_while_the_capabilities_are_due() {
        let mut s = Snapshot {
            muted: Some(true),
            ..Snapshot::default()
        };
        let plan = |s: &Snapshot, actions: &[Action]| {
            let mut p = Planner {
                s,
                seek: &mut None,
                power: s.power,
                muted: s.muted,
                volume_due: true,
                app_missing: false,
                music: play::Tokens::default(),
            };
            let mut out = Vec::new();
            for a in actions {
                p.plan(a, &mut out).expect("plan");
            }
            out
        };
        let toggles = [Action::MuteToggle, Action::MuteToggle];
        assert_eq!(
            vec![Call::MuteToggle(false), Call::MuteToggle(true)],
            plan(&s, &toggles)
        );
        assert_eq!(
            vec![Call::Mute(true), Call::Mute(false)],
            plan(&s, &[Action::Mute(true), Action::Mute(false)])
        );
        s.mute_key = true;
        assert_eq!(
            vec![Call::Press(Key::Mute), Call::Press(Key::Mute)],
            plan(&s, &toggles)
        );
    }

    /// The paused clock of a test moved by `expected`. The timer of tokio counts in steps of
    /// 1 ms.
    fn moved(start: Instant, expected: Duration) -> bool {
        let moved = start.elapsed();
        expected <= moved && moved < expected + Duration::from_millis(2)
    }

    /// Volume state with these capabilities.
    fn volume_with(capabilities: Option<VolumeCapabilities>) -> Volume {
        let mut volume = Volume::default();
        volume.capabilities = capabilities;
        volume
    }

    /// Known capabilities give the choice at once: the Mute key only when they lack the mute
    /// flag. Without a volume channel the choice is set mute, at once.
    #[tokio::test(start_paused = true)]
    async fn known_capabilities_need_no_wait() {
        let relative = VolumeCapabilities::RELATIVE;
        let start = Instant::now();
        for (capabilities, key) in [
            (relative, true),
            (VolumeCapabilities(0), true),
            (relative | VolumeCapabilities::MUTE, false),
        ] {
            let (_tx, rx) = watch::channel(volume_with(Some(capabilities)));
            for limit in [CAPABILITIES_WAIT, Duration::ZERO] {
                assert_eq!(
                    key,
                    mute_key_after_wait(Some(rx.clone()), limit).await,
                    "{capabilities:?}"
                );
            }
        }
        assert!(!mute_key_after_wait(None, CAPABILITIES_WAIT).await);
        assert!(moved(start, Duration::ZERO));
    }

    /// Capabilities that come in the wait end it and give the choice.
    #[tokio::test(start_paused = true)]
    async fn capabilities_in_the_wait_give_the_choice() {
        let delay = CAPABILITIES_WAIT / 4;
        for (capabilities, key) in [
            (VolumeCapabilities::RELATIVE, true),
            (VolumeCapabilities::MUTE, false),
        ] {
            let (tx, rx) = watch::channel(volume_with(None));
            let start = Instant::now();
            let report = async {
                // Part of the time check: the capabilities come in the wait.
                tokio::time::sleep(delay).await;
                // A report without capabilities does not end the wait.
                tx.send_modify(|v| v.muted = Some(false));
                // Part of the time check: the capabilities come in the wait.
                tokio::time::sleep(delay).await;
                tx.send_modify(|v| v.capabilities = Some(capabilities));
            };
            let (choice, ()) =
                tokio::join!(mute_key_after_wait(Some(rx), CAPABILITIES_WAIT), report);
            assert_eq!(key, choice, "{capabilities:?}");
            assert!(moved(start, delay * 2), "{capabilities:?}");
        }
    }

    /// Without capabilities the wait ends after its limit, or when MRP closes, and the choice
    /// is set mute.
    #[tokio::test(start_paused = true)]
    async fn no_capabilities_in_the_wait_set_mute() {
        let (tx, rx) = watch::channel(volume_with(None));
        let start = Instant::now();
        assert!(!mute_key_after_wait(Some(rx.clone()), CAPABILITIES_WAIT).await);
        assert!(moved(start, CAPABILITIES_WAIT));
        assert!(!mute_key_after_wait(Some(rx.clone()), Duration::ZERO).await);
        assert!(moved(start, CAPABILITIES_WAIT));
        // The channel of a closed MRP client.
        drop(tx);
        assert!(!mute_key_after_wait(Some(rx), CAPABILITIES_WAIT).await);
        assert!(moved(start, CAPABILITIES_WAIT));
    }

    #[test]
    fn seek_is_ended_before_playback() {
        let s = Snapshot::default();
        let mut seek = None;
        assert_eq!(
            vec![Call::BeginFastForward],
            plan(&s, &mut seek, &[Action::FastForwardBegin])
        );
        assert_eq!(Some(Seek::FastForward), seek);
        assert_eq!(
            vec![Call::EndFastForward, Call::BeginRewind],
            plan(&s, &mut seek, &[Action::RewindBegin])
        );
        assert_eq!(
            vec![Call::EndRewind, Call::Pause],
            plan(&s, &mut seek, &[Action::Pause])
        );
        assert_eq!(None, seek);
        assert_eq!(
            vec![Call::EndRewind],
            plan(&s, &mut seek, &[Action::RewindEnd])
        );
        // A held Play/Pause key ends the seek as its tap does. Another held key does not.
        plan(&s, &mut seek, &[Action::RewindBegin]);
        assert_eq!(
            vec![Call::KeyDown(Key::Select)],
            plan(&s, &mut seek, &[Action::KeyDown(Key::Select)])
        );
        assert_eq!(
            vec![Call::EndRewind, Call::KeyDown(Key::PlayPause)],
            plan(&s, &mut seek, &[Action::KeyDown(Key::PlayPause)])
        );
        assert_eq!(None, seek);
        // The wrong end button still ends the active seek.
        plan(&s, &mut seek, &[Action::FastForwardBegin]);
        assert_eq!(
            vec![Call::EndFastForward, Call::EndRewind],
            plan(&s, &mut seek, &[Action::RewindEnd])
        );
        assert_eq!(None, seek);
    }

    #[test]
    fn play_media_ids() {
        let mut item = ratv::mrp::QueueItem::default();
        item.id = Some("42".into());
        let s = Snapshot {
            up_next: vec![ratv::mrp::QueueItem::default(), item],
            apps: vec![AppInfo {
                bundle_id: "com.apple.TVMusic".into(),
                name: "Music".into(),
            }],
            ..Snapshot::default()
        };
        let mut missing = false;
        assert_eq!(
            Call::PlayQueueItem(1),
            play_media(&s, "queue:42", NO_MUSIC, &mut missing).expect("ok")
        );
        assert!(play_media(&s, "queue:7", NO_MUSIC, &mut missing).is_err());
        assert!(play_media(&s, "app:", NO_MUSIC, &mut missing).is_err());
        assert_eq!(
            Call::LaunchApp("com.apple.TVMusic".into()),
            play_media(&s, "app:com.apple.TVMusic", NO_MUSIC, &mut missing).expect("ok")
        );
        assert_eq!(
            Call::LaunchApp("com.apple.TVMusic".into()),
            play_media(&s, "com.apple.TVMusic", NO_MUSIC, &mut missing).expect("ok")
        );
        // Without an app list, the id is sent as given.
        assert_eq!(
            Call::LaunchApp("com.example.gone".into()),
            play_media(
                &Snapshot::default(),
                "com.example.gone",
                NO_MUSIC,
                &mut missing
            )
            .expect("ok")
        );
        assert!(!missing, "no app was refused");
        // An app that is not in the known list is not sent, and it is marked as missing.
        assert!(matches!(
            play_media(&s, "app:com.example.gone", NO_MUSIC, &mut missing),
            Err(ServiceError::NotFound(text)) if text == "App not installed: \"com.example.gone\""
        ));
        assert!(missing);
    }

    const NO_MUSIC: play::Tokens = play::Tokens {
        developer: false,
        user: false,
    };

    /// An Apple Music id is never opened as an app, also when an app of that name is in the
    /// list, and it is not marked as missing.
    #[test]
    fn apple_music_ids_are_not_apps() {
        let s = Snapshot {
            apps: vec![AppInfo {
                bundle_id: "am:song:1".into(),
                name: "Odd".into(),
            }],
            ..Snapshot::default()
        };
        let mut missing = false;
        assert_eq!(
            Call::PlayMusic(Box::new(Play::Song(1))),
            play_media(&s, "am:song:1", NO_MUSIC, &mut missing).expect("ok")
        );
        for id in ["am:", "am:signin", "am:lib/songs", "am:x"] {
            assert!(
                matches!(
                    play_media(&s, id, NO_MUSIC, &mut missing),
                    Err(ServiceError::NotFound(text)) if text.starts_with("Unknown media_id")
                ),
                "{id}"
            );
        }
        assert!(!missing);
        let calls = plan(&s, &mut None, &[Action::PlayMedia("am:song:7".into())]);
        assert_eq!(vec![Call::PlayMusic(Box::new(Play::Song(7)))], calls);
        assert!(!calls[0].one_message() && !calls[0].unsent_when_closed());
    }

    #[test]
    fn captions_toggle_is_one_call() {
        let s = Snapshot::default();
        assert_eq!(
            vec![Call::ToggleCaptions],
            plan(&s, &mut None, &[Action::ToggleCaptions])
        );
    }

    /// The clear of the remembered images has no call: it does not turn the Apple TV on and
    /// does not end a fast forward.
    #[test]
    fn clear_image_cache_plans_no_call() {
        let s = Snapshot {
            power: Power::Off,
            ..Default::default()
        };
        let mut seek = Some(Seek::FastForward);
        let calls = plan(&s, &mut seek, &[Action::ClearImageCache]);
        assert_eq!(Vec::<Call>::new(), calls);
        assert_eq!(Some(Seek::FastForward), seek);
    }

    #[test]
    fn unsupported_commands_fail_fast() {
        let mut s = Snapshot {
            supported_rates: vec![1.0, 2.0],
            ..Default::default()
        };
        let speed = Action::Select(SelectKind::PlaybackSpeed, SelectOp::Option("2x".into()));
        let mut p = Planner {
            s: &s,
            seek: &mut None,
            power: Power::Unknown,
            muted: None,
            volume_due: false,
            app_missing: false,
            music: play::Tokens::default(),
        };
        let mut out = Vec::new();
        assert_eq!(
            Err(ServiceError::NotSupported(
                "No command list from the Apple TV: playback speed is not available".into()
            )),
            p.plan(&speed, &mut out)
        );
        // With a command list, ratv checks the rate.
        s.commands = vec![Command::Play];
        assert_eq!(vec![Call::PlaybackRate(2.0)], plan(&s, &mut None, &[speed]));
        // No command list: shuffle and repeat are refused here.
        s.commands.clear();
        let mut p = Planner {
            s: &s,
            seek: &mut None,
            power: Power::Unknown,
            muted: None,
            volume_due: false,
            app_missing: false,
            music: play::Tokens::default(),
        };
        for (action, name) in [
            (Action::Repeat(RepeatMode::All), "repeat"),
            (Action::Shuffle(ShuffleMode::Songs), "shuffle"),
        ] {
            assert_eq!(
                Err(ServiceError::NotSupported(format!(
                    "No command list from the Apple TV: {name} is not available"
                ))),
                p.plan(&action, &mut out)
            );
        }
        // With a command list, ratv checks shuffle and repeat.
        s.commands = vec![Command::Play];
        assert_eq!(
            vec![
                Call::Repeat(RepeatMode::All),
                Call::Shuffle(ShuffleMode::Songs)
            ],
            plan(
                &s,
                &mut None,
                &[
                    Action::Repeat(RepeatMode::All),
                    Action::Shuffle(ShuffleMode::Songs)
                ]
            )
        );
    }

    #[test]
    fn cycle_subtitle_goes_to_next_entry() {
        let option = |tag: &str| LanguageOption {
            language_tag: Some(tag.into()),
            ..LanguageOption::default()
        };
        let en = option("en");
        let mut s = Snapshot {
            subtitle_languages: vec![option("__AUTO__"), en.clone()],
            // The current Auto option differs from its list entry.
            subtitle_language: Some(LanguageOption {
                display_name: Some("Auto".into()),
                ..option("__AUTO__")
            }),
            ..Snapshot::default()
        };
        assert_eq!(
            vec![Call::EnableLanguage(en.clone())],
            plan(&s, &mut None, &[Action::CycleSubtitle])
        );
        s.subtitle_language = Some(en.clone());
        assert_eq!(
            vec![Call::DisableSubtitles],
            plan(&s, &mut None, &[Action::CycleSubtitle])
        );
        // Shown as off: the first entry is next.
        s.captions_enabled = Some(false);
        assert_eq!(
            vec![Call::EnableLanguage(option("__AUTO__"))],
            plan(&s, &mut None, &[Action::CycleSubtitle])
        );
        // On, but the track is not in the list: the first entry is next.
        s.captions_enabled = Some(true);
        s.subtitle_language = Some(option("de"));
        assert_eq!(
            vec![Call::EnableLanguage(option("__AUTO__"))],
            plan(&s, &mut None, &[Action::CycleSubtitle])
        );
        // Auto with captions off is still Auto: the entry after it is next.
        s.captions_enabled = Some(false);
        s.subtitle_language = Some(option("__AUTO__"));
        assert_eq!(
            vec![Call::EnableLanguage(option("en"))],
            plan(&s, &mut None, &[Action::CycleSubtitle])
        );
        // Auto that the list does not have: the first entry is next.
        s.subtitle_languages = vec![en.clone()];
        assert_eq!(
            vec![Call::EnableLanguage(en.clone())],
            plan(&s, &mut None, &[Action::CycleSubtitle])
        );
        // Select next and previous start from "Off", as the cycle does.
        let select = |op| Action::Select(SelectKind::Subtitles, op);
        for op in [
            SelectOp::Next { cycle: false },
            SelectOp::Next { cycle: true },
            SelectOp::Previous { cycle: true },
        ] {
            assert_eq!(
                vec![Call::EnableLanguage(en.clone())],
                plan(&s, &mut None, &[select(op)])
            );
        }
        let mut p = Planner {
            s: &s,
            seek: &mut None,
            power: Power::Unknown,
            muted: None,
            volume_due: false,
            app_missing: false,
            music: play::Tokens::default(),
        };
        assert_eq!(
            Err(ServiceError::BadRequest("Invalid option".into())),
            p.plan(
                &select(SelectOp::Previous { cycle: false }),
                &mut Vec::new()
            )
        );
        s.subtitle_languages.clear();
        let mut p = Planner {
            s: &s,
            seek: &mut None,
            power: Power::Unknown,
            muted: None,
            volume_due: false,
            app_missing: false,
            music: play::Tokens::default(),
        };
        assert_eq!(
            Err(ServiceError::BadRequest("No subtitles".into())),
            p.plan(&Action::CycleSubtitle, &mut Vec::new())
        );
    }

    #[test]
    fn skip_uses_app_interval() {
        let mut s = Snapshot::default();
        assert_eq!(
            vec![Call::Skip(10.0), Call::Skip(-10.0)],
            plan(&s, &mut None, &[Action::Skip(true), Action::Skip(false)])
        );
        s.skip_forward_interval = Some(30.0);
        s.skip_backward_interval = Some(15.0);
        assert_eq!(
            vec![Call::Skip(30.0), Call::Skip(-15.0)],
            plan(&s, &mut None, &[Action::Skip(true), Action::Skip(false)])
        );
        // Intervals that are not above 0 give 10 s.
        s.skip_forward_interval = Some(0.0);
        s.skip_backward_interval = Some(-5.0);
        assert_eq!(
            vec![Call::Skip(10.0), Call::Skip(-10.0)],
            plan(&s, &mut None, &[Action::Skip(true), Action::Skip(false)])
        );
    }

    #[test]
    fn global_volume_sets_other_outputs() {
        let mut o = ratv::mrp::OutputDevice::default();
        o.uid = "K".into();
        let s = Snapshot {
            global_volume: true,
            own_output_uid: Some("ATV".into()),
            outputs: vec![o],
            ..Snapshot::default()
        };
        assert_eq!(
            vec![Call::Volume(0.5, vec!["K".into()])],
            plan(&s, &mut None, &[Action::Volume(50)])
        );
    }

    #[allow(
        unused_qualifications,
        reason = "the `#[proptest]` macro writes full paths that the lint finds not needed"
    )]
    mod props {
        use super::super::{Call, Planner};
        use crate::apple_music::play;
        use crate::device::state::{AccountInfo, AppInfo, Power, Snapshot};
        use crate::entities::SelectKind;
        use crate::entities::media_player::{Action, SelectOp};
        use proptest::prelude::*;
        use ratv::mrp::{Chapter, Command, LanguageOption, OutputDevice, QueueItem, Volume};
        use strum::VariantArray;
        use test_strategy::proptest;

        /// Names of list entries: equal names, a name that the unique step makes, and no name.
        const NAMES: &[&str] = &["A", "A", "B", "A (2)", ""];

        /// Option names: from the lists, made by the driver, and not known.
        const OPTIONS: &[&str] = &[
            "A",
            "A (2)",
            "A (3)",
            "B",
            "TV",
            "TV, A",
            "TV, A, B",
            "Off",
            "Auto",
            "Songs",
            "One",
            "1x",
            "2x",
            "Chapter 1",
            "Unknown",
            "x",
            "",
        ];

        /// Media ids: Up Next items and apps, in the list and not, and broken ids.
        const MEDIA_IDS: &[&str] = &["queue:0", "queue:2", "queue:", "app:a0", "app:", "a1", ""];

        const RATES: &[f32] = &[0.5, 1.0, 2.0];

        fn op() -> impl Strategy<Value = SelectOp> {
            prop_oneof![
                prop::sample::select(OPTIONS).prop_map(|n| SelectOp::Option(n.into())),
                Just(SelectOp::First),
                Just(SelectOp::Last),
                any::<bool>().prop_map(|cycle| SelectOp::Next { cycle }),
                any::<bool>().prop_map(|cycle| SelectOp::Previous { cycle }),
            ]
        }

        /// Actions that read lists of the snapshot, and some that do not.
        fn action() -> impl Strategy<Value = Action> {
            prop_oneof![
                (prop::sample::select(SelectKind::VARIANTS), op())
                    .prop_map(|(kind, op)| Action::Select(kind, op)),
                prop::sample::select(OPTIONS).prop_map(|n| Action::SelectSource(n.into())),
                prop::sample::select(OPTIONS).prop_map(|n| Action::SelectSoundMode(n.into())),
                prop::sample::select(MEDIA_IDS).prop_map(|id| Action::PlayMedia(id.into())),
                prop::sample::select(vec![
                    Action::CycleAudioTrack,
                    Action::CycleSubtitle,
                    Action::Toggle,
                    Action::MuteToggle,
                    Action::Volume(50),
                    Action::Skip(true),
                    Action::FastForwardBegin,
                    Action::RewindEnd,
                    Action::Pause,
                ]),
            ]
        }

        /// Indexes into [`NAMES`] for a list with up to `max` entries.
        fn names(max: usize) -> impl Strategy<Value = Vec<usize>> {
            prop::collection::vec(0..NAMES.len(), 0..=max)
        }

        /// Input of [`plan_uses_only_list_entries`]. A list of indexes points into [`NAMES`].
        #[derive(Debug, test_strategy::Arbitrary)]
        struct Lists {
            #[strategy(names(4))]
            apps: Vec<usize>,
            #[strategy(names(4))]
            devices: Vec<usize>,
            #[strategy(names(3))]
            accounts: Vec<usize>,
            #[strategy(names(3))]
            audio: Vec<usize>,
            #[strategy(names(3))]
            subtitles: Vec<usize>,
            // The device at each index is in the group. The last one is not on the network.
            grouped: [bool; 5],
            // Each chapter has a start.
            #[strategy(prop::collection::vec(any::<bool>(), 0..4))]
            chapters: Vec<bool>,
            // Each Up Next item has an id.
            #[strategy(prop::collection::vec(any::<bool>(), 0..4))]
            queue: Vec<bool>,
            #[strategy(prop::collection::vec(prop::sample::select(RATES), 0..3))]
            rates: Vec<f32>,
            // Own output uid known, off, something plays, a language is on.
            flags: [bool; 4],
            #[strategy(prop::collection::vec(action(), 0..6))]
            actions: Vec<Action>,
        }

        /// Any lists in the snapshot and any actions: no panic, and a call names only entries
        /// of the lists.
        #[proptest]
        fn plan_uses_only_list_entries(lists: Lists) {
            let Lists {
                apps,
                devices,
                accounts,
                audio,
                subtitles,
                grouped,
                chapters,
                queue,
                rates,
                flags,
                actions,
            } = lists;
            let [own, off, plays, language_on] = flags;
            let name = |i: &usize| NAMES[*i].to_owned();
            let language = |(n, i): (usize, &usize)| LanguageOption {
                display_name: Some(name(i)),
                identifier: Some(format!("l{n}")),
                ..LanguageOption::default()
            };
            let mut s = Snapshot {
                name: "TV".into(),
                power: if off { Power::Off } else { Power::On },
                global_volume: true,
                audio_languages: audio.iter().enumerate().map(language).collect(),
                subtitle_languages: subtitles.iter().enumerate().map(language).collect(),
                chapters: chapters
                    .iter()
                    .enumerate()
                    .map(|(n, start)| {
                        let mut c = Chapter::default();
                        c.start = start.then_some(n as f64 * 60.0);
                        c
                    })
                    .collect(),
                up_next: queue
                    .iter()
                    .enumerate()
                    .map(|(n, id)| {
                        let mut q = QueueItem::default();
                        q.id = id.then(|| n.to_string());
                        q
                    })
                    .collect(),
                supported_rates: rates,
                commands: if plays {
                    vec![Command::Play]
                } else {
                    Vec::new()
                },
                elapsed: Some(70.0),
                ..Snapshot::default()
            };
            if language_on {
                s.audio_language = s.audio_languages.last().cloned();
                s.subtitle_language = s.subtitle_languages.first().cloned();
            }
            s.set_own_output_uid(own.then_some("ATV"));
            s.set_apps(
                apps.iter()
                    .enumerate()
                    .map(|(n, i)| AppInfo {
                        bundle_id: format!("a{n}"),
                        name: name(i),
                    })
                    .collect(),
            );
            s.set_accounts(
                accounts
                    .iter()
                    .enumerate()
                    .map(|(n, i)| AccountInfo {
                        id: format!("c{n}"),
                        name: name(i),
                    })
                    .collect(),
            );
            s.set_airplay_devices(
                devices
                    .iter()
                    .enumerate()
                    .map(|(n, i)| (format!("U{n}"), name(i)))
                    .collect(),
            );
            let output = |uid: String| {
                let mut o = OutputDevice::default();
                o.uid = uid;
                o
            };
            let mut volume = Volume::default();
            volume.outputs = std::iter::once("ATV".to_owned())
                .chain(
                    (0..devices.len())
                        .filter(|n| grouped[*n])
                        .map(|n| format!("U{n}")),
                )
                .chain(grouped[4].then(|| "X".to_owned()))
                .map(output)
                .collect();
            s.update_volume(&volume);

            let mut seek = None;
            let mut planner = Planner {
                s: &s,
                seek: &mut seek,
                power: s.power,
                muted: s.muted,
                volume_due: false,
                app_missing: false,
                music: play::Tokens::default(),
            };
            let mut out = Vec::new();
            for action in &actions {
                let before = out.len();
                if planner.plan(action, &mut out).is_err() {
                    continue;
                }
                prop_assert!(out.len() > before, "{:?}", action);
                match out.last() {
                    // Without an app list, `PlayMedia` sends the id as given.
                    Some(Call::LaunchApp(id)) => {
                        prop_assert!(
                            s.apps.iter().any(|a| a.bundle_id == *id)
                                || (s.apps.is_empty() && matches!(action, Action::PlayMedia(_))),
                            "{}",
                            id
                        );
                    }
                    Some(Call::SetOutputs(uids)) => {
                        prop_assert!(own);
                        prop_assert_eq!(Some("ATV"), uids.first().map(String::as_str));
                        for (n, uid) in uids.iter().enumerate().skip(1) {
                            prop_assert!(!uids[..n].contains(uid), "{:?}", uids);
                            let known = s.airplay_devices.iter().any(|(u, _)| u == uid)
                                || s.outputs.iter().any(|o| o.uid == *uid);
                            prop_assert!(known, "{}", uid);
                        }
                    }
                    Some(Call::PlayQueueItem(i)) => {
                        prop_assert!(*i < s.up_next.len());
                    }
                    Some(Call::SwitchAccount(id)) => {
                        prop_assert!(s.accounts.iter().any(|a| a.id == *id), "{}", id);
                    }
                    Some(Call::PlaybackRate(rate)) => {
                        prop_assert!(s.supported_rates.contains(rate));
                    }
                    Some(Call::EnableLanguage(option)) => {
                        prop_assert!(
                            s.audio_languages.contains(option)
                                || s.subtitle_languages.contains(option)
                        );
                    }
                    Some(Call::Seek(position)) => {
                        prop_assert!(position.is_finite());
                    }
                    _ => {}
                }
            }
        }
    }
}
