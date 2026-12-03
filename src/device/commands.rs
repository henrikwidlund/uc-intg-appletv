// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Turn entity actions into Apple TV calls.

use crate::device::browse::{APP_PREFIX, QUEUE_PREFIX};
use crate::device::state::{Power, Snapshot};
use crate::entities::media_player::{Action, SelectOp, Swipe};
use crate::entities::{SelectKind, select};
use crate::errors::ServiceError;
use ratv::mrp::{
    Command, LanguageOption, NowPlaying, RepeatMode, ShuffleMode, SubtitleState, language_index,
    listed, skip_interval, subtitle_state,
};
use ratv::{AppleTv, Key, Protocol};
use std::ops::Deref;
use std::time::Duration;

/// Time for a swipe.
const SWIPE_TIME: Duration = Duration::from_millis(200);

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
    Repeat(RepeatMode),
    Shuffle(ShuffleMode),
    Swipe(Swipe),
    LaunchApp(String),
    /// All output uids of the new group, with the Apple TV.
    SetOutputs(Vec<String>),
    PlayQueueItem(usize),
    EnableLanguage(LanguageOption),
    DisableSubtitles,
    NextChapter,
    PreviousChapter,
    Like,
    Dislike,
    /// Account id.
    SwitchAccount(String),
    PlaybackRate(f32),
    Sleep(Duration),
}

/// State that changes how actions are run.
pub struct Planner<'a> {
    pub s: &'a Snapshot,
    /// Changed by the plan. Use it only if the plan succeeds.
    pub seek: &'a mut Option<Seek>,
    /// Power and mute for toggles: the last set values until the device reports them.
    pub power: Power,
    pub muted: Option<bool>,
}

impl Planner<'_> {
    /// Add the calls of an action.
    #[allow(clippy::too_many_lines)]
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
                // ratv seeks instead if the app has no skip command.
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
                    .ok_or_else(|| ServiceError::BadRequest(format!("Unknown source: {name}")))?;
                Call::LaunchApp(s.apps[i].bundle_id.clone())
            }
            Action::SelectSoundMode(name) => {
                let i = select::output_names(s)
                    .iter()
                    .position(|n| *n == *name)
                    .ok_or_else(|| {
                        ServiceError::BadRequest(format!("Unknown sound mode: {name}"))
                    })?;
                self.outputs(i)?
            }
            Action::PlayMedia(id) => play_media(s, id)?,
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
            Call::Mute(m) => self.muted = Some(m),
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
        let now = super::now();
        let options = select::options(s, kind);
        let current = select::current(s, kind, now);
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
            SelectKind::Shuffle => Call::Shuffle(match i {
                1 => ShuffleMode::Songs,
                2 => ShuffleMode::Albums,
                _ => ShuffleMode::Off,
            }),
            SelectKind::Repeat => Call::Repeat(match i {
                1 => RepeatMode::All,
                2 => RepeatMode::One,
                _ => RepeatMode::Off,
            }),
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

/// Refuse shuffle and repeat that the app does not list. The driver answers the Remote before
/// the run starts, so this runs before the answer. `live` gives the now playing value that the
/// run will see, or `None` if that is not known. It is read only when an action needs the list.
/// Passes without a value or with an empty list.
pub fn check_listed<N: Deref<Target = NowPlaying>>(
    actions: &[Action],
    live: impl FnOnce() -> Option<N>,
) -> Result<(), ServiceError> {
    let mut needed = actions.iter().filter_map(listed_command).peekable();
    if needed.peek().is_none() {
        return Ok(());
    }
    let Some(np) = live() else {
        return Ok(());
    };
    // The text comes from `ServiceError::from`.
    needed
        .find(|c| listed(&np.commands, *c) == Some(false))
        .map_or(
            Ok(()),
            |command| Err(ratv::Error::NotListed(command).into()),
        )
}

/// Command that the app must list for the action, as ratv checks it.
const fn listed_command(action: &Action) -> Option<Command> {
    match action {
        Action::Shuffle(_) | Action::Select(SelectKind::Shuffle, _) => {
            Some(Command::ChangeShuffleMode)
        }
        Action::Repeat(_) | Action::Select(SelectKind::Repeat, _) => {
            Some(Command::ChangeRepeatMode)
        }
        _ => None,
    }
}

/// Fail fast when nothing plays, with a text that says why. Runs when the call is planned,
/// after the answer to the Remote, so its error is only logged. The snapshot list can lag the
/// live list for a short time.
///
/// ratv sends shuffle and repeat without a command list, and refuses a rate without one with
/// the same error as an app that does not list it. With a list, ratv checks all three, see
/// `ServiceError::from`. [`check_listed`] refuses unlisted shuffle and repeat before the answer
/// while the list is live.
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
        "Nothing is playing: {name} is not available"
    )))
}

/// Play an app or an Up Next item.
fn play_media(s: &Snapshot, id: &str) -> Result<Call, ServiceError> {
    if let Some(queue_id) = id.strip_prefix(QUEUE_PREFIX) {
        // Only the index works: the device rejects content ids.
        let index = s
            .up_next
            .iter()
            .position(|q| q.id.as_deref() == Some(queue_id))
            .ok_or_else(|| ServiceError::NotFound(format!("Item not in Up Next: {queue_id}")))?;
        return Ok(Call::PlayQueueItem(index));
    }
    let bundle_id = id.strip_prefix(APP_PREFIX).unwrap_or(id);
    if bundle_id.is_empty() {
        return Err(ServiceError::BadRequest("Empty media_id".into()));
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
    pub const fn one_message(&self) -> bool {
        match self {
            Self::Seek(_)
            | Self::Mute(_)
            | Self::Repeat(_)
            | Self::Shuffle(_)
            | Self::LaunchApp(_)
            | Self::SetOutputs(_)
            | Self::PlayQueueItem(_)
            | Self::EnableLanguage(_)
            | Self::DisableSubtitles
            | Self::Like
            | Self::Dislike
            | Self::SwitchAccount(_)
            | Self::PlaybackRate(_) => true,
            Self::Volume(_, others) => others.is_empty(),
            _ => false,
        }
    }
}

/// Error of a run of calls.
#[derive(Debug)]
pub struct RunError {
    pub error: ratv::Error,
    /// Nothing of the run was sent, so it can be sent again.
    pub unsent: bool,
}

/// Run the calls in order. Stops at the first error. On error, `unsent` is `true` only if
/// the first call failed and sent nothing (see [`not_sent`]).
pub async fn exec_all(tv: &AppleTv, calls: Vec<Call>) -> Result<(), RunError> {
    for (i, call) in calls.into_iter().enumerate() {
        let one_message = call.one_message();
        if let Err(error) = exec(tv, call).await {
            let unsent = i == 0 && not_sent(&error, one_message);
            return Err(RunError { error, unsent });
        }
    }
    Ok(())
}

/// Nothing of a call was sent and a new connection can help: it had no connection, or the
/// connection was closed before its only message was sent.
const fn not_sent(e: &ratv::Error, one_message: bool) -> bool {
    match e {
        ratv::Error::NotConnected(_) => true,
        ratv::Error::Closed => one_message,
        _ => false,
    }
}

/// Run one call.
pub async fn exec(tv: &AppleTv, call: Call) -> Result<(), ratv::Error> {
    match call {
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
        Call::Repeat(m) => tv.set_repeat(m).await,
        Call::Shuffle(m) => tv.set_shuffle(m).await,
        Call::Swipe(d) => {
            let (from, to) = match d {
                Swipe::Left => ((0.8, 0.5), (0.2, 0.5)),
                Swipe::Right => ((0.2, 0.5), (0.8, 0.5)),
                Swipe::Up => ((0.5, 0.8), (0.5, 0.2)),
                Swipe::Down => ((0.5, 0.2), (0.5, 0.8)),
            };
            tv.swipe(from, to, SWIPE_TIME).await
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::state::AppInfo;

    fn plan(s: &Snapshot, seek: &mut Option<Seek>, actions: &[Action]) -> Vec<Call> {
        let mut p = Planner {
            s,
            seek,
            power: s.power,
            muted: s.muted,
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
            "a press can have sent its key down"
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
        assert_eq!(
            Call::PlayQueueItem(1),
            play_media(&s, "queue:42").expect("ok")
        );
        assert!(play_media(&s, "queue:7").is_err());
        assert_eq!(
            Call::LaunchApp("com.apple.TVMusic".into()),
            play_media(&s, "app:com.apple.TVMusic").expect("ok")
        );
        assert_eq!(
            Call::LaunchApp("com.apple.TVMusic".into()),
            play_media(&s, "com.apple.TVMusic").expect("ok")
        );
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
        };
        let mut out = Vec::new();
        assert_eq!(
            Err(ServiceError::NotSupported(
                "Nothing is playing: playback speed is not available".into()
            )),
            p.plan(&speed, &mut out)
        );
        // With a command list, ratv checks the rate.
        s.commands = vec![Command::Play];
        assert_eq!(vec![Call::PlaybackRate(2.0)], plan(&s, &mut None, &[speed]));
        // Nothing plays: shuffle and repeat are refused here.
        s.commands.clear();
        let mut p = Planner {
            s: &s,
            seek: &mut None,
            power: Power::Unknown,
            muted: None,
        };
        for (action, name) in [
            (Action::Repeat(RepeatMode::All), "repeat"),
            (Action::Shuffle(ShuffleMode::Songs), "shuffle"),
        ] {
            assert_eq!(
                Err(ServiceError::NotSupported(format!(
                    "Nothing is playing: {name} is not available"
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
    fn check_listed_refuses_unlisted_shuffle_and_repeat() {
        let shuffle = Action::Select(SelectKind::Shuffle, SelectOp::Option("Songs".into()));
        let repeat = Action::Select(SelectKind::Repeat, SelectOp::Option("All".into()));
        let actions = [
            Action::Shuffle(ShuffleMode::Songs),
            shuffle.clone(),
            Action::Repeat(RepeatMode::All),
            repeat.clone(),
        ];
        let mut np = NowPlaying::default();
        // Without a list, the plan and ratv decide.
        assert_eq!(Ok(()), check_listed(&actions, || Some(&np)));
        np.commands = vec![Command::Play, Command::ChangeRepeatMode];
        let refused = |what: &str| {
            Err(ServiceError::NotSupported(format!(
                "The app does not support {what}"
            )))
        };
        for action in [Action::Shuffle(ShuffleMode::Songs), shuffle] {
            let run = [Action::Play, action];
            assert_eq!(refused("shuffle"), check_listed(&run, || Some(&np)));
            // Without the value the run will see, nothing is refused.
            assert_eq!(Ok(()), check_listed(&run, || None::<&NowPlaying>));
        }
        for action in [Action::Repeat(RepeatMode::All), repeat] {
            assert_eq!(Ok(()), check_listed(&[action], || Some(&np)));
        }
        np.commands = vec![Command::ChangeShuffleMode];
        assert_eq!(refused("repeat"), check_listed(&actions, || Some(&np)));
        np.commands.push(Command::ChangeRepeatMode);
        assert_eq!(Ok(()), check_listed(&actions, || Some(&np)));
        // Other actions do not read `live`.
        assert_eq!(
            Ok(()),
            check_listed(&[Action::Play], || -> Option<&NowPlaying> {
                panic!("live read")
            })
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
        s.subtitle_language = Some(en);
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
        s.subtitle_languages.clear();
        let mut p = Planner {
            s: &s,
            seek: &mut None,
            power: Power::Unknown,
            muted: None,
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
}
