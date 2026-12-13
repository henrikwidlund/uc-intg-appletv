// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Media player entity.

use crate::config_store::DeviceConfig;
use crate::device::state::{Dirty, Power, Snapshot};
use crate::entities::{EntityKind, SelectKind, entity_name, not_supported, select};
use crate::errors::ServiceError;
use crate::logging::RemoteText;
use ratv::Key;
use ratv::mrp::{MediaSubType, MediaType, PlaybackState, RepeatMode, ShuffleMode};
use std::borrow::Cow;
use std::fmt::Write as _;
use std::str::FromStr;
use std::time::Duration;
use uc_api::{MediaContentType, MediaPlayerCommand as Cmd};
use ucr_integration::entity as lib;

/// Additional commands that are not covered by the media player features.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    strum::AsRefStr,
    strum::EnumString,
    strum::IntoStaticStr,
    strum::VariantArray,
)]
#[strum(serialize_all = "SCREAMING_SNAKE_CASE")]
pub enum SimpleCommand {
    AppSwitcher,
    Screensaver,
    ControlCenter,
    SkipForward,
    SkipBackward,
    FastForwardBegin,
    FastForwardEnd,
    RewindBegin,
    RewindEnd,
    SwipeLeft,
    SwipeRight,
    SwipeUp,
    SwipeDown,
    Play,
    Pause,
    PlayPauseKey,
    /// Hold the Play/Pause key for 1 s. Some apps open a menu for the focused item.
    PlayPauseHold,
    Like,
    Dislike,
    NextChapter,
    PreviousChapter,
}

/// The features of the media player, the volume features last.
const FEATURES: &[lib::MediaPlayerFeature] = {
    use lib::MediaPlayerFeature as T;
    &[
        T::OnOff,
        T::Toggle,
        T::PlayPause,
        T::Stop,
        T::Next,
        T::Previous,
        T::FastForward,
        T::Rewind,
        T::Seek,
        T::Repeat,
        T::Shuffle,
        T::MediaDuration,
        T::MediaPosition,
        T::MediaTitle,
        T::MediaArtist,
        T::MediaAlbum,
        T::MediaImageUrl,
        T::MediaType,
        T::Home,
        T::Menu,
        T::ContextMenu,
        T::Guide,
        T::DPad,
        T::ChannelSwitcher,
        T::SelectSource,
        T::SelectSoundMode,
        T::AudioTrack,
        T::Subtitle,
        T::PlayMedia,
        T::BrowseMedia,
        T::Volume,
        T::VolumeUpDown,
        T::MuteToggle,
        T::Mute,
        T::Unmute,
    ]
};

/// The media player entity of a device.
pub fn entity(cfg: &DeviceConfig) -> lib::Entity<lib::MediaPlayer> {
    use strum::VariantArray;

    let kind = EntityKind::MediaPlayer;
    lib::MediaPlayer::entity(kind.entity_id(&cfg.key), entity_name(&cfg.name, kind))
        .with_device_class(lib::MediaPlayerDeviceClass::Tv)
        .with_features(FEATURES.iter().copied())
        .with_simple_commands(SimpleCommand::VARIANTS.iter().map(AsRef::as_ref))
        // Browse and play media ids are always stable. Search is not offered.
        .with_stable_ids(lib::StableIds::Always, lib::StableIds::Never)
}

/// Entity state of the media player.
pub fn state(s: &Snapshot) -> lib::MediaPlayerState {
    use lib::MediaPlayerState as S;
    if !s.connected {
        return S::Unavailable;
    }
    if s.power == Power::Off {
        return S::Off;
    }
    match s.state {
        Some(PlaybackState::Playing) => S::Playing,
        Some(PlaybackState::Paused | PlaybackState::Interrupted) => S::Paused,
        Some(PlaybackState::Seeking) => S::Buffering,
        _ => S::Standby,
    }
}

/// A position pair: the position in whole seconds, and the time at which the Apple TV was at
/// that position.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Position {
    pub seconds: u32,
    /// In whole microseconds, as in [`position_text`]. `None` without a time: the position
    /// pre-filter of the link then uses the time of now.
    pub at: Option<jiff::Timestamp>,
}

/// Changed attributes of the media player. The position pre-filter of the link adds the state,
/// the length and the position to [`Self::update`], see `driver::position`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlayerChange {
    /// The other attributes. `None` if none of them changed. It must not hold the state, the
    /// length or the position: the pre-filter would not see them.
    pub update: Option<lib::MediaPlayerUpdate>,
    pub state: Option<lib::MediaPlayerState>,
    /// Length in whole seconds. 0 for no length.
    pub duration: Option<u32>,
    pub position: Option<Position>,
}

impl PlayerChange {
    /// Add attributes to [`Self::update`] with `add`.
    fn set(&mut self, add: impl FnOnce(lib::MediaPlayerUpdate) -> lib::MediaPlayerUpdate) {
        self.update = Some(add(self.update.take().unwrap_or_default()));
    }

    const fn is_empty(&self) -> bool {
        self.update.is_none()
            && self.state.is_none()
            && self.duration.is_none()
            && self.position.is_none()
    }

    /// The whole change as one update, without the position pre-filter. A position without a
    /// time is sent without a time.
    #[cfg(test)]
    pub fn into_update(self) -> lib::MediaPlayerUpdate {
        let mut update = self.update.unwrap_or_default();
        if let Some(state) = self.state {
            update = update.state(state);
        }
        if let Some(duration) = self.duration {
            update = update.duration(duration);
        }
        if let Some(Position { seconds, at }) = self.position {
            update = update.position(seconds);
            if let Some(at) = at {
                update = update.position_updated_at(position_text(at));
            }
        }
        update
    }
}

/// The attributes of the dirty groups. `None` if none of them changed.
pub fn change(s: &Snapshot, dirty: Dirty, now: f64) -> Option<PlayerChange> {
    let mut change = PlayerChange::default();
    if dirty.any(Dirty::CONNECTION | Dirty::POWER | Dirty::PLAYBACK) {
        change.state = Some(state(s));
    }
    // Media attributes are empty while off. They are kept while disconnected.
    let off = s.power == Power::Off;

    // Unknown volume and mute are left out, so the Remote keeps the last value: the library has
    // no `null` for them.
    if dirty.any(Dirty::VOLUME | Dirty::CONNECTION) {
        if let Some(volume) = s.volume_percent() {
            change.set(|u| u.volume(volume));
        }
        if let Some(muted) = s.muted {
            change.set(|u| u.muted(muted));
        }
    }
    if dirty.any(Dirty::METADATA | Dirty::POWER | Dirty::CONNECTION) {
        change.set(|u| metadata(s, off, u));
    }
    // With PLAYBACK, so a resume sends a new timestamp.
    if dirty
        .any(Dirty::POSITION | Dirty::DURATION | Dirty::PLAYBACK | Dirty::POWER | Dirty::CONNECTION)
    {
        let (seconds, at) = if off {
            (0, None)
        } else {
            position_pair(s, now)
        };
        // Without a time, the position pre-filter of the link uses the time of now.
        let at = at.and_then(cocoa_timestamp);
        change.position = Some(Position { seconds, at });
        // Not for a position change only: the duration stays the same.
        if dirty.any(Dirty::DURATION | Dirty::PLAYBACK | Dirty::POWER | Dirty::CONNECTION) {
            let duration = if off { None } else { s.duration };
            // `as` gives 0 for a negative length and `u32::MAX` for a longer one.
            change.duration = Some(duration.map_or(0, |d| d.round() as u32));
        }
    }
    if dirty.any(Dirty::ARTWORK | Dirty::POWER | Dirty::CONNECTION) {
        let url = if off || s.state.is_none() {
            None
        } else {
            s.artwork_url.as_deref()
        };
        change.set(|u| u.image_url(url.unwrap_or("")));
    }
    if dirty.any(Dirty::APPS | Dirty::CONNECTION) {
        change.set(|u| u.source_list(select::app_names(s)));
    }
    if dirty.any(Dirty::APPS | Dirty::APP | Dirty::CONNECTION) {
        change.set(|u| u.source(current_app(s).unwrap_or_default()));
    }
    if dirty.any(Dirty::OUTPUTS | Dirty::CONNECTION) {
        let current = select::current_output(s).unwrap_or_default();
        change.set(|u| {
            u.sound_mode_list(select::output_names(s))
                .sound_mode(current)
        });
    }
    if dirty.any(Dirty::SHUFFLE_REPEAT | Dirty::CONNECTION) {
        change.set(|u| shuffle_repeat(s, u));
    }
    (!change.is_empty()).then_some(change)
}

fn metadata(s: &Snapshot, off: bool, update: lib::MediaPlayerUpdate) -> lib::MediaPlayerUpdate {
    /// `text`, or empty while off.
    fn shown(off: bool, text: Option<&str>) -> &str {
        if off { "" } else { text.unwrap_or("") }
    }
    // TV shows have the series name as artist.
    let artist = if s.artist.is_some() {
        &s.artist
    } else {
        &s.series_name
    };
    let media_type = if off { None } else { media_type(s) };
    update
        .title(shown(off, title(s)))
        .artist(shown(off, artist.as_deref()))
        .album(shown(off, s.album.as_deref()))
        .media_type(media_type.as_ref().map_or("", MediaContentType::as_str))
}

/// Unix time of the MRP epoch (2001-01-01), see [`ratv::mrp::cocoa_time`].
const COCOA_EPOCH_SECS: f64 = 978_307_200.0;

/// Position in whole seconds, rounded down, at `now` (MRP time), and the MRP time at which the
/// Apple TV was at that position. The Remote counts on from this pair while playing with a length
/// (`media_duration` above 0). Calls with the same snapshot give the same pair while the position
/// stays in the same whole second.
///
/// A timestamp after `now` counts as `now`, as in [`ratv::mrp::position`].
///
/// - Rate above 0, with a timestamp: the time at which the position reached the whole second,
///   at most `now`. At a duration, the time at which it reached the duration in whole seconds.
/// - Rate 0 or below, or no rate, with a timestamp: the timestamp.
/// - Without a timestamp: no time.
///
/// Without a position, the position is 0 with no time.
fn position_pair(s: &Snapshot, now: f64) -> (u32, Option<f64>) {
    let Some(pos) = s.position(now) else {
        return (0, None);
    };
    let secs = pos.floor();
    let at = match (s.elapsed, s.elapsed_timestamp.map(|ts| ts.min(now)), s.rate) {
        (Some(elapsed), Some(ts), Some(rate)) if rate > 0.0 => {
            Some(ts + (secs - elapsed) / f64::from(rate))
        }
        (_, Some(ts), _) => Some(ts),
        _ => None,
    };
    let at = at.filter(|at| at.is_finite()).map(|at| at.min(now));
    // `position` is finite and never below 0. `as` gives `u32::MAX` for a larger one.
    (secs as u32, at)
}

/// The time of `at` (MRP time) in whole microseconds, or `None` if it is out of range.
fn cocoa_timestamp(at: f64) -> Option<jiff::Timestamp> {
    let since_epoch = jiff::SignedDuration::try_from_secs_f64(at + COCOA_EPOCH_SECS).ok()?;
    let time = jiff::Timestamp::from_duration(since_epoch).ok()?;
    jiff::Timestamp::from_microsecond(time.as_microsecond()).ok()
}

/// Time for `media_position_updated_at`, like `2026-11-04T15:37:27.106292+00:00`.
pub fn position_text(time: jiff::Timestamp) -> String {
    let mut text = String::with_capacity(32);
    // Writing to a `String` does not fail.
    let _ = write!(text, "{}", time.strftime("%Y-%m-%dT%H:%M:%S%.6f+00:00"));
    text
}

fn shuffle_repeat(s: &Snapshot, update: lib::MediaPlayerUpdate) -> lib::MediaPlayerUpdate {
    let repeat = match s.repeat {
        Some(RepeatMode::All) => lib::RepeatMode::All,
        Some(RepeatMode::One) => lib::RepeatMode::One,
        _ => lib::RepeatMode::Off,
    };
    let shuffle = matches!(s.shuffle, Some(ShuffleMode::Songs | ShuffleMode::Albums));
    update.repeat(repeat).shuffle(shuffle)
}

/// Media title. For a TV episode it is the episode title, and the show is the artist.
fn title(s: &Snapshot) -> Option<&str> {
    s.subtitle
        .as_deref()
        .filter(|_| s.episode.is_some())
        .or(s.title.as_deref())
}

/// Name of the app in the foreground. For an app in the app list it is the name in
/// [`select::app_names`], so apps with equal names differ.
pub fn current_app(s: &Snapshot) -> Option<Cow<'_, str>> {
    let listed = |bundle_id: &str, name: Option<&str>| {
        let i = s
            .apps
            .iter()
            .position(|a| a.bundle_id == bundle_id && name.is_none_or(|n| a.name == n))?;
        select::app_name(s, i)
    };
    if let Some(launched) = s.launched_app.as_deref() {
        return listed(launched, None);
    }
    let app = s.app.as_deref();
    let Some(name) = s.app_name.as_deref() else {
        return listed(app?, None);
    };
    // The name that the device sent, unless the list has the app with this name.
    app.and_then(|id| listed(id, Some(name)))
        .or(Some(Cow::Borrowed(name)))
}

fn media_type(s: &Snapshot) -> Option<MediaContentType> {
    match s.media_type? {
        MediaType::Audio => Some(match s.media_sub_type {
            Some(MediaSubType::Podcast) => MediaContentType::Podcast,
            _ => MediaContentType::Music,
        }),
        MediaType::Video if s.series_name.is_some() || s.episode.is_some() => {
            Some(MediaContentType::TvShow)
        }
        MediaType::Video => Some(MediaContentType::Video),
        MediaType::UnknownMediaType => None,
    }
}

/// Swipe direction on the touch surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Swipe {
    Left,
    Right,
    Up,
    Down,
}

/// Operation on a select entity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectOp {
    Option(String),
    First,
    Last,
    Next { cycle: bool },
    Previous { cycle: bool },
}

/// Action to run on the Apple TV.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    On,
    Off,
    Toggle,
    Press(Key),
    Hold(Key, Duration),
    PlayPause,
    PlayPauseKey,
    Play,
    Pause,
    Stop,
    Next,
    Previous,
    FastForwardBegin,
    FastForwardEnd,
    RewindBegin,
    RewindEnd,
    Seek(f64),
    /// Skip forward, or backward if `false`, by the interval of the app.
    Skip(bool),
    /// Volume in percent.
    Volume(u8),
    VolumeUp,
    VolumeDown,
    MuteToggle,
    Mute(bool),
    Repeat(RepeatMode),
    Shuffle(ShuffleMode),
    Swipe(Swipe),
    AppSwitcher,
    ContextMenu,
    ControlCenter,
    SelectSource(String),
    SelectSoundMode(String),
    PlayMedia(String),
    CycleAudioTrack,
    CycleSubtitle,
    NextChapter,
    PreviousChapter,
    Like,
    Dislike,
    Select(SelectKind, SelectOp),
}

impl Action {
    /// Returns `true` for actions that need the Apple TV to be on.
    pub const fn needs_power(&self) -> bool {
        !matches!(self, Self::On | Self::Off | Self::Toggle)
    }

    /// Returns `true` for playback actions that end an active fast forward or rewind.
    pub const fn ends_seek(&self) -> bool {
        matches!(
            self,
            Self::PlayPause
                | Self::PlayPauseKey
                | Self::Play
                | Self::Pause
                | Self::Stop
                | Self::Next
                | Self::Previous
                | Self::Skip(_)
                | Self::Seek(_)
                | Self::FastForwardEnd
                | Self::RewindEnd
        )
    }

    /// Key of a key action. Used for the `hold` parameter of the remote entity. The volume keys
    /// and [`Action::PlayPauseKey`] give `None`: `hold` does not apply to them.
    pub const fn key(&self) -> Option<Key> {
        match self {
            Self::Press(k) | Self::Hold(k, _) => Some(*k),
            _ => None,
        }
    }
}

/// Longest command name that is made lowercase. All media player command ids fit.
const MAX_COMMAND_LEN: usize = 32;

/// Map the name of a media player command without parameters to an action: a simple command,
/// or a command id of the Integration API in any case. A command that needs a parameter gives
/// "Missing parameter: " with the name of the parameter, an unknown name is not supported (501).
/// The remote entity sends its commands by name.
pub fn named(name: &str) -> Result<Action, ServiceError> {
    if let Ok(simple) = SimpleCommand::from_str(name) {
        return Ok(simple_command(simple));
    }
    // Lowercase on the stack. A longer name is not a known command.
    let mut buf = [0u8; MAX_COMMAND_LEN];
    let cmd_id = buf.get_mut(..name.len()).map_or(name, |lower| {
        lower.copy_from_slice(name.as_bytes());
        lower.make_ascii_lowercase();
        // Only ASCII letters changed, so the bytes are still UTF-8.
        std::str::from_utf8(lower).unwrap_or(name)
    });
    let cmd = Cmd::from_str(cmd_id).map_err(|_| {
        ServiceError::NotSupported(format!("Unknown command: {}", RemoteText(cmd_id)))
    })?;
    let missing = |param: &str| {
        Err(ServiceError::BadRequest(format!(
            "Missing parameter: {param}"
        )))
    };
    let action = match cmd {
        Cmd::On => Action::On,
        Cmd::Off => Action::Off,
        Cmd::Toggle => Action::Toggle,
        Cmd::PlayPause => Action::PlayPause,
        Cmd::Stop => Action::Stop,
        Cmd::Previous => Action::Previous,
        Cmd::Next => Action::Next,
        Cmd::FastForward => Action::FastForwardBegin,
        Cmd::Rewind => Action::RewindBegin,
        Cmd::Seek => return missing("media_position"),
        Cmd::Volume => return missing("volume"),
        Cmd::VolumeUp => Action::VolumeUp,
        Cmd::VolumeDown => Action::VolumeDown,
        Cmd::MuteToggle => Action::MuteToggle,
        Cmd::Mute => Action::Mute(true),
        Cmd::Unmute => Action::Mute(false),
        Cmd::Repeat => return missing("repeat"),
        Cmd::Shuffle => return missing("shuffle"),
        Cmd::ChannelUp => Action::Press(Key::ChannelUp),
        Cmd::ChannelDown => Action::Press(Key::ChannelDown),
        Cmd::CursorUp => Action::Press(Key::Up),
        Cmd::CursorDown => Action::Press(Key::Down),
        Cmd::CursorLeft => Action::Press(Key::Left),
        Cmd::CursorRight => Action::Press(Key::Right),
        Cmd::CursorEnter => Action::Press(Key::Select),
        Cmd::Home => Action::Press(Key::Home),
        // The Menu key opens Control Center.
        Cmd::Menu => Action::ControlCenter,
        Cmd::ContextMenu => Action::ContextMenu,
        Cmd::Guide => Action::Press(Key::Guide),
        Cmd::Back => Action::Press(Key::Menu),
        Cmd::SelectSource => return missing("source"),
        Cmd::SelectSoundMode => return missing("mode"),
        Cmd::AudioTrack => Action::CycleAudioTrack,
        Cmd::Subtitle => Action::CycleSubtitle,
        Cmd::PlayMedia => return missing("media_id"),
        _ => return Err(ServiceError::NotSupported(cmd_id.into())),
    };
    Ok(action)
}

/// Map a media player command of the library to its name for the log and its action. The
/// library has checked the parameters.
///
/// The name is the command id, or the name of a simple command: `"simple"` for a simple command
/// that this driver does not have, `"digit"` for a digit above 9, and `"unknown"` for a command
/// that this driver does not know. A command without an action here is not supported (501), as
/// the library answers an unknown command id.
pub(super) fn parse(cmd: lib::MediaPlayerCommand) -> (&'static str, Result<Action, ServiceError>) {
    use lib::MediaPlayerCommand as C;
    let (wire, action): (&'static Cmd, Option<Action>) = match cmd {
        C::On => (&Cmd::On, Some(Action::On)),
        C::Off => (&Cmd::Off, Some(Action::Off)),
        C::Toggle => (&Cmd::Toggle, Some(Action::Toggle)),
        C::PlayPause => (&Cmd::PlayPause, Some(Action::PlayPause)),
        C::Stop => (&Cmd::Stop, Some(Action::Stop)),
        C::Previous => (&Cmd::Previous, Some(Action::Previous)),
        C::Next => (&Cmd::Next, Some(Action::Next)),
        C::FastForward => (&Cmd::FastForward, Some(Action::FastForwardBegin)),
        C::Rewind => (&Cmd::Rewind, Some(Action::RewindBegin)),
        C::Seek { position, .. } => (&Cmd::Seek, Some(Action::Seek(f64::from(position)))),
        C::Volume(volume) => (&Cmd::Volume, Some(Action::Volume(volume))),
        C::VolumeUp => (&Cmd::VolumeUp, Some(Action::VolumeUp)),
        C::VolumeDown => (&Cmd::VolumeDown, Some(Action::VolumeDown)),
        C::MuteToggle => (&Cmd::MuteToggle, Some(Action::MuteToggle)),
        C::Mute => (&Cmd::Mute, Some(Action::Mute(true))),
        C::Unmute => (&Cmd::Unmute, Some(Action::Mute(false))),
        C::Repeat(mode) => {
            let mode = match mode {
                lib::RepeatMode::Off => Some(RepeatMode::Off),
                lib::RepeatMode::All => Some(RepeatMode::All),
                lib::RepeatMode::One => Some(RepeatMode::One),
                _ => None,
            };
            (&Cmd::Repeat, mode.map(Action::Repeat))
        }
        C::Shuffle(on) => {
            let mode = if on {
                ShuffleMode::Songs
            } else {
                ShuffleMode::Off
            };
            (&Cmd::Shuffle, Some(Action::Shuffle(mode)))
        }
        C::ChannelUp => (&Cmd::ChannelUp, Some(Action::Press(Key::ChannelUp))),
        C::ChannelDown => (&Cmd::ChannelDown, Some(Action::Press(Key::ChannelDown))),
        C::CursorUp => (&Cmd::CursorUp, Some(Action::Press(Key::Up))),
        C::CursorDown => (&Cmd::CursorDown, Some(Action::Press(Key::Down))),
        C::CursorLeft => (&Cmd::CursorLeft, Some(Action::Press(Key::Left))),
        C::CursorRight => (&Cmd::CursorRight, Some(Action::Press(Key::Right))),
        C::CursorEnter => (&Cmd::CursorEnter, Some(Action::Press(Key::Select))),
        C::Digit(0) => (&Cmd::Digit_0, None),
        C::Digit(1) => (&Cmd::Digit_1, None),
        C::Digit(2) => (&Cmd::Digit_2, None),
        C::Digit(3) => (&Cmd::Digit_3, None),
        C::Digit(4) => (&Cmd::Digit_4, None),
        C::Digit(5) => (&Cmd::Digit_5, None),
        C::Digit(6) => (&Cmd::Digit_6, None),
        C::Digit(7) => (&Cmd::Digit_7, None),
        C::Digit(8) => (&Cmd::Digit_8, None),
        C::Digit(9) => (&Cmd::Digit_9, None),
        C::Digit(_) => return not_supported("digit"),
        C::FunctionRed => (&Cmd::FunctionRed, None),
        C::FunctionGreen => (&Cmd::FunctionGreen, None),
        C::FunctionYellow => (&Cmd::FunctionYellow, None),
        C::FunctionBlue => (&Cmd::FunctionBlue, None),
        C::Home => (&Cmd::Home, Some(Action::Press(Key::Home))),
        // The Menu key opens Control Center.
        C::Menu => (&Cmd::Menu, Some(Action::ControlCenter)),
        C::ContextMenu => (&Cmd::ContextMenu, Some(Action::ContextMenu)),
        C::Guide => (&Cmd::Guide, Some(Action::Press(Key::Guide))),
        C::Info => (&Cmd::Info, None),
        C::Back => (&Cmd::Back, Some(Action::Press(Key::Menu))),
        C::SelectSource(source) => (&Cmd::SelectSource, Some(Action::SelectSource(source))),
        C::SelectSoundMode(mode) => (&Cmd::SelectSoundMode, Some(Action::SelectSoundMode(mode))),
        C::Record => (&Cmd::Record, None),
        C::MyRecordings => (&Cmd::MyRecordings, None),
        C::Live => (&Cmd::Live, None),
        C::Eject => (&Cmd::Eject, None),
        C::OpenClose => (&Cmd::OpenClose, None),
        C::AudioTrack => (&Cmd::AudioTrack, Some(Action::CycleAudioTrack)),
        C::Subtitle => (&Cmd::Subtitle, Some(Action::CycleSubtitle)),
        C::Settings => (&Cmd::Settings, None),
        C::PlayMedia { media_id, .. } => (&Cmd::PlayMedia, Some(Action::PlayMedia(media_id))),
        C::ClearPlaylist => (&Cmd::ClearPlaylist, None),
        C::Simple(name) => {
            return SimpleCommand::from_str(&name).map_or_else(
                |_| {
                    let text = format!("Unknown command: {}", RemoteText(&name));
                    ("simple", Err(ServiceError::NotSupported(text)))
                },
                |simple| (simple.into(), Ok(simple_command(simple))),
            );
        }
        _ => return not_supported("unknown"),
    };
    let name = wire.as_ref();
    (
        name,
        action.ok_or_else(|| ServiceError::NotSupported(name.into())),
    )
}

const fn simple_command(cmd: SimpleCommand) -> Action {
    match cmd {
        SimpleCommand::AppSwitcher => Action::AppSwitcher,
        SimpleCommand::Screensaver => Action::Press(Key::Screensaver),
        SimpleCommand::ControlCenter => Action::ControlCenter,
        SimpleCommand::SkipForward => Action::Skip(true),
        SimpleCommand::SkipBackward => Action::Skip(false),
        SimpleCommand::FastForwardBegin => Action::FastForwardBegin,
        SimpleCommand::FastForwardEnd => Action::FastForwardEnd,
        SimpleCommand::RewindBegin => Action::RewindBegin,
        SimpleCommand::RewindEnd => Action::RewindEnd,
        SimpleCommand::SwipeLeft => Action::Swipe(Swipe::Left),
        SimpleCommand::SwipeRight => Action::Swipe(Swipe::Right),
        SimpleCommand::SwipeUp => Action::Swipe(Swipe::Up),
        SimpleCommand::SwipeDown => Action::Swipe(Swipe::Down),
        SimpleCommand::Play => Action::Play,
        SimpleCommand::Pause => Action::Pause,
        SimpleCommand::PlayPauseKey => Action::PlayPauseKey,
        SimpleCommand::PlayPauseHold => Action::Hold(Key::PlayPause, Duration::from_secs(1)),
        SimpleCommand::Like => Action::Like,
        SimpleCommand::Dislike => Action::Dislike,
        SimpleCommand::NextChapter => Action::NextChapter,
        SimpleCommand::PreviousChapter => Action::PreviousChapter,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lib::EntityKind as _;
    use serde_json::{Map, Value, json};

    /// The attributes that the library sends for the change of the dirty groups, without the
    /// position pre-filter. Empty without a change.
    fn wire(s: &Snapshot, dirty: Dirty, now: f64) -> Map<String, Value> {
        change(s, dirty, now).map_or_default(|c| lib::MediaPlayer::attributes(c.into_update()))
    }

    /// Position 10.25 s at MRP time 1000, duration 20 s.
    fn at_10(rate: f32) -> Snapshot {
        Snapshot {
            elapsed: Some(10.25),
            elapsed_timestamp: Some(1000.0),
            rate: Some(rate),
            duration: Some(20.0),
            ..Snapshot::default()
        }
    }

    #[test]
    fn position_pair_has_the_time_of_the_whole_second() {
        let s = at_10(1.0);
        // At 10.75 and 10.95 s: 10 s, reached at 999.75.
        assert_eq!((10, Some(999.75)), position_pair(&s, 1000.5));
        assert_eq!((10, Some(999.75)), position_pair(&s, 1000.7));
        assert_eq!((11, Some(1000.75)), position_pair(&s, 1000.8));
        // At the duration: reached at 1009.75.
        assert_eq!((20, Some(1009.75)), position_pair(&s, 1100.0));
        // A timestamp after now counts as now: 10 s reached 0.25 s before.
        assert_eq!((10, Some(989.75)), position_pair(&s, 990.0));
        // 10.25 + 2 * 0.5 = 11.25 s, 11 s reached at 1000.375.
        let fast = at_10(2.0);
        assert_eq!((11, Some(1000.375)), position_pair(&fast, 1000.5));
        let paused = at_10(0.0);
        assert_eq!((10, Some(1000.0)), position_pair(&paused, 1050.0));
        assert_eq!((10, Some(990.0)), position_pair(&paused, 990.0));
        let no_time = Snapshot {
            elapsed_timestamp: None,
            ..at_10(1.0)
        };
        assert_eq!((10, None), position_pair(&no_time, 1050.0));
        let nothing = Snapshot {
            elapsed: None,
            ..at_10(1.0)
        };
        assert_eq!((0, None), position_pair(&nothing, 1050.0));
    }

    #[test]
    fn position_time_is_utc_text() {
        let at = cocoa_timestamp(0.5).expect("time");
        assert_eq!("2001-01-01T00:00:00.500000+00:00", position_text(at));
        assert_eq!(None, cocoa_timestamp(f64::NAN));
        assert_eq!(None, cocoa_timestamp(1e300));
    }

    /// The time has whole microseconds, as its text: a time that is sent again compares equal.
    #[test]
    fn position_time_has_whole_microseconds() {
        let at = cocoa_timestamp(818_000_000.987_654_3).expect("time");
        assert_eq!(0, at.subsec_nanosecond() % 1000);
        let text = position_text(at);
        assert_eq!(Ok(at), text.parse::<jiff::Timestamp>().map_err(drop));
    }

    #[test]
    fn duration_and_live_sensor_only_when_the_duration_changes() {
        use crate::entities::{EntityKind, SensorKind, change};
        let mut s = Snapshot {
            power: Power::On,
            state: Some(PlaybackState::Playing),
            ..Snapshot::default()
        };
        let mut np = ratv::mrp::NowPlaying::default();
        np.state = Some(PlaybackState::Playing);
        np.duration = Some(200.0);
        np.elapsed = Some(10.0);
        s.update_now_playing(&np);
        let live = EntityKind::Sensor(SensorKind::IsLive);

        np.elapsed = Some(20.0);
        let dirty = s.update_now_playing(&np);
        assert!(!dirty.any(Dirty::DURATION));
        let mp = wire(&s, dirty, 0.0);
        assert!(mp.contains_key("media_position"));
        assert!(!mp.contains_key("media_duration"));
        assert_eq!(None, change(&s, live, dirty, 0.0));

        np.duration = Some(300.0);
        let dirty = s.update_now_playing(&np);
        assert!(dirty.any(Dirty::DURATION) && dirty.any(Dirty::POSITION));
        let mp = wire(&s, dirty, 0.0);
        assert_eq!(Some(&Value::from(300)), mp.get("media_duration"));
        assert!(change(&s, live, dirty, 0.0).is_some());
    }

    #[test]
    fn launched_app_is_shown_until_another_app_plays() {
        let app = |id: &str, name: &str| crate::device::state::AppInfo {
            bundle_id: id.into(),
            name: name.into(),
        };
        let mut s = Snapshot {
            apps: vec![app("music", "Music"), app("nrk", "NRK TV")],
            app: Some("music".into()),
            launched_app: Some("nrk".into()),
            ..Snapshot::default()
        };
        assert_eq!(Some("NRK TV"), current_app(&s).as_deref());

        // Pause in the same app: the launched app stays.
        let mut np = ratv::mrp::NowPlaying::default();
        np.app = Some("music".into());
        s.update_now_playing(&np);
        assert_eq!(Some("NRK TV"), current_app(&s).as_deref());

        np.app = Some("nrk".into());
        s.update_now_playing(&np);
        assert_eq!(None, s.launched_app);
        assert_eq!(Some("NRK TV"), current_app(&s).as_deref());
    }

    #[test]
    fn episode_title_is_media_title() {
        let mut s = Snapshot {
            title: Some("Slow Horses".into()),
            subtitle: Some("Failure's Contagious".into()),
            ..Snapshot::default()
        };
        assert_eq!(Some("Slow Horses"), title(&s));
        s.episode = Some(1);
        assert_eq!(Some("Failure's Contagious"), title(&s));
    }

    /// The command of the library for `cmd_id` and `params`, as the library parses it.
    fn library(cmd_id: &str, params: Value) -> Result<lib::MediaPlayerCommand, lib::CommandError> {
        use lib::EntityKind as _;
        lib::MediaPlayer::parse_command(cmd_id, params.as_object().cloned().unwrap_or_default())
    }

    /// The action of a command that the library takes.
    fn typed(cmd_id: &str, params: Value) -> Result<Action, ServiceError> {
        parse(library(cmd_id, params).expect("the library takes the command")).1
    }

    /// The error of the library for a command that it refuses.
    fn refused(cmd_id: &str, params: Value) -> lib::CommandError {
        library(cmd_id, params).expect_err("the library refuses the command")
    }

    /// Parameters for each media player command that takes one.
    fn all_params() -> Value {
        json!({
            "media_position": 61,
            "volume": 42,
            "repeat": "ONE",
            "shuffle": true,
            "source": "Music",
            "mode": "Den",
            "media_id": "id",
        })
    }

    #[test]
    fn map_commands() {
        assert_eq!(Ok(Action::Press(Key::Up)), typed("cursor_up", json!({})));
        assert_eq!(Ok(Action::Press(Key::Menu)), typed("back", json!({})));
        assert_eq!(Ok(Action::ControlCenter), typed("menu", json!({})));
        assert_eq!(Ok(Action::ContextMenu), typed("context_menu", json!({})));
        assert_eq!(
            Ok(Action::Hold(Key::PlayPause, Duration::from_secs(1))),
            typed("PLAY_PAUSE_HOLD", json!({}))
        );
        assert!(typed("TOP_MENU", json!({})).is_err());
        assert_eq!(
            Ok(Action::FastForwardBegin),
            typed("fast_forward", json!({}))
        );
        assert_eq!(Ok(Action::Skip(false)), typed("SKIP_BACKWARD", json!({})));
    }

    #[test]
    fn map_commands_with_params() {
        assert_eq!(
            Ok(Action::Volume(42)),
            typed("volume", json!({ "volume": 42 }))
        );
        assert_eq!(
            Ok(Action::Volume(100)),
            typed("volume", json!({ "volume": 100.0 }))
        );
        assert_eq!(
            Ok(Action::Seek(61.0)),
            typed("seek", json!({ "media_position": 61 }))
        );
        assert_eq!(
            Ok(Action::Repeat(RepeatMode::One)),
            typed("repeat", json!({ "repeat": "ONE" }))
        );
        assert_eq!(
            Ok(Action::Shuffle(ShuffleMode::Songs)),
            typed("shuffle", json!({ "shuffle": true }))
        );
        assert_eq!(
            Ok(Action::Shuffle(ShuffleMode::Off)),
            typed("shuffle", json!({ "shuffle": false }))
        );
        assert_eq!(
            Ok(Action::SelectSource("Music".into())),
            typed("select_source", json!({ "source": "Music" }))
        );
        assert_eq!(
            Ok(Action::PlayMedia("id".into())),
            typed("play_media", json!({ "media_id": "id", "media_type": "x" }))
        );
    }

    #[test]
    fn invalid_commands() {
        // The library gives an unknown command id as a simple command.
        assert_eq!(
            Err(ServiceError::NotSupported(
                "Unknown command: \"foo\"".into()
            )),
            typed("foo", json!({}))
        );
        assert_eq!(
            Err(ServiceError::NotSupported("eject".into())),
            typed("eject", json!({}))
        );
        assert_eq!(
            lib::CommandError::BadRequest("missing parameter: volume".into()),
            refused("volume", json!({}))
        );
    }

    /// The name of each command of the library is its command id, or the name of the simple
    /// command.
    #[test]
    fn command_names_are_the_command_ids() {
        use strum::{VariantArray, VariantNames};
        for name in Cmd::VARIANTS {
            let cmd = library(name, all_params()).expect("the library takes the command");
            assert_eq!(*name, parse(cmd).0);
        }
        for simple in SimpleCommand::VARIANTS {
            let cmd = library(simple.as_ref(), json!({})).expect("a simple command");
            assert_eq!(simple.as_ref(), parse(cmd).0);
        }
        let unknown = library("NOT_OURS", json!({})).expect("a simple command");
        assert_eq!("simple", parse(unknown).0);
    }

    /// The library checks the parameters: an absent or `null` parameter is missing, a wrong type
    /// or a value out of its range is invalid.
    #[test]
    fn parameter_errors() {
        let missing =
            |name: &str| lib::CommandError::BadRequest(format!("missing parameter: {name}"));
        let invalid =
            |name: &str| lib::CommandError::BadRequest(format!("invalid parameter: {name}"));
        for (cmd, name) in [
            ("seek", "media_position"),
            ("volume", "volume"),
            ("repeat", "repeat"),
            ("shuffle", "shuffle"),
            ("select_source", "source"),
            ("select_sound_mode", "mode"),
            ("play_media", "media_id"),
        ] {
            assert_eq!(missing(name), refused(cmd, json!({})), "{cmd}");
            assert_eq!(missing(name), refused(cmd, json!({ "other": 1 })), "{cmd}");
            assert_eq!(missing(name), refused(cmd, json!({ name: null })), "{cmd}");
        }
        for (cmd, name, value) in [
            ("seek", "media_position", json!(true)),
            ("seek", "media_position", json!(-1)),
            ("seek", "media_position", json!(1.5)),
            ("seek", "media_position", json!("61")),
            ("volume", "volume", json!("loud")),
            ("volume", "volume", json!("100")),
            ("volume", "volume", json!(101)),
            ("volume", "volume", json!(-1)),
            ("volume", "volume", json!(42.4)),
            ("repeat", "repeat", json!(1)),
            ("repeat", "repeat", json!("SOME")),
            ("shuffle", "shuffle", json!("true")),
            ("select_source", "source", json!(1)),
            ("select_sound_mode", "mode", json!(["a"])),
            ("play_media", "media_id", json!({})),
        ] {
            assert_eq!(
                invalid(name),
                refused(cmd, json!({ name: value })),
                "{cmd} {value}"
            );
        }
        assert_eq!(
            Ok(Action::Seek(0.0)),
            typed("seek", json!({ "media_position": 0 }))
        );
    }

    /// A command name maps to the same action as the command of the library. A command that
    /// needs a parameter is missing it, an unknown name is not supported. A command id may come
    /// in any case.
    #[test]
    fn named_commands() {
        use strum::{VariantArray, VariantNames};
        assert_eq!(Ok(Action::Press(Key::Up)), named("cursor_up"));
        assert_eq!(Ok(Action::Press(Key::Up)), named("CURSOR_UP"));
        assert_eq!(Ok(Action::Press(Key::Up)), named("Cursor_Up"));
        assert_eq!(Ok(Action::Press(Key::Menu)), named("back"));
        assert_eq!(Ok(Action::ControlCenter), named("menu"));
        assert_eq!(Ok(Action::ContextMenu), named("context_menu"));
        assert_eq!(
            Ok(Action::Hold(Key::PlayPause, Duration::from_secs(1))),
            named("PLAY_PAUSE_HOLD")
        );
        assert_eq!(Ok(Action::FastForwardBegin), named("fast_forward"));
        assert_eq!(Ok(Action::Skip(false)), named("SKIP_BACKWARD"));
        for (cmd, name) in [
            ("seek", "media_position"),
            ("volume", "volume"),
            ("repeat", "repeat"),
            ("shuffle", "shuffle"),
            ("select_source", "source"),
            ("select_sound_mode", "mode"),
            ("play_media", "media_id"),
        ] {
            assert_eq!(
                Err(ServiceError::BadRequest(format!(
                    "Missing parameter: {name}"
                ))),
                named(cmd),
                "{cmd}"
            );
        }
        // The text has the name in lowercase.
        assert_eq!(
            Err(ServiceError::NotSupported(
                "Unknown command: \"top_menu\"".into()
            )),
            named("TOP_MENU")
        );
        assert_eq!(
            Err(ServiceError::NotSupported("eject".into())),
            named("eject")
        );
        // Each command without parameters gives the action of the library command.
        let names = Cmd::VARIANTS
            .iter()
            .copied()
            .chain(SimpleCommand::VARIANTS.iter().map(AsRef::as_ref));
        for name in names {
            let Ok(action) = named(name) else { continue };
            assert_eq!(Ok(action), typed(name, json!({})), "{name}");
        }
    }

    #[test]
    fn command_names_fit_the_lowercase_buffer() {
        use strum::VariantNames;
        let longest = Cmd::VARIANTS.iter().map(|n| n.len()).max();
        assert!(longest.is_some_and(|n| n <= MAX_COMMAND_LEN), "{longest:?}");
        assert!(named(&"A".repeat(MAX_COMMAND_LEN + 1)).is_err());
        assert!(named("CURSOR_ÜP").is_err());
    }

    #[test]
    fn simple_command_names_are_valid() {
        use strum::VariantArray;
        for c in SimpleCommand::VARIANTS {
            let name = c.as_ref();
            assert!(name.len() <= 20, "{name}");
            assert!(
                name.chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'),
                "{name}"
            );
        }
    }

    #[test]
    fn state_mapping() {
        use lib::MediaPlayerState as S;
        let mut s = Snapshot::default();
        assert_eq!(S::Unavailable, state(&s));
        s.connected = true;
        assert_eq!(S::Standby, state(&s));
        s.state = Some(PlaybackState::Playing);
        assert_eq!(S::Playing, state(&s));
        s.state = Some(PlaybackState::Paused);
        assert_eq!(S::Paused, state(&s));
        s.state = Some(PlaybackState::Interrupted);
        assert_eq!(S::Paused, state(&s));
        s.state = Some(PlaybackState::Seeking);
        assert_eq!(S::Buffering, state(&s));
        s.power = Power::Off;
        assert_eq!(S::Off, state(&s));
    }

    #[test]
    fn position_text_has_microseconds_and_offset() {
        let ts = position_text(jiff::Timestamp::now());
        let ts = ts.as_str();
        // Same shape as `2026-11-04T15:37:27.106292+00:00`.
        assert_eq!(32, ts.len(), "{ts}");
        assert!(ts.ends_with("+00:00"), "{ts}");
        assert_eq!(Some('.'), ts.chars().nth(19), "{ts}");
        assert!(ts.parse::<jiff::Timestamp>().is_ok(), "{ts}");
    }

    #[test]
    fn media_cleared_when_off() {
        let s = Snapshot {
            connected: true,
            power: Power::Off,
            title: Some("Song".into()),
            ..Snapshot::default()
        };
        let attrs = wire(&s, Dirty::ALL, 0.0);
        assert_eq!(Some(&json!("")), attrs.get("media_title"));
        assert_eq!(Some(&json!("OFF")), attrs.get("state"));
    }

    /// Unknown volume and mute are left out: the library has no `null` for them.
    #[test]
    fn unknown_volume_is_left_out() {
        let mut s = Snapshot {
            connected: true,
            volume_level: Some(0.5),
            muted: Some(true),
            ..Snapshot::default()
        };
        let expected = PlayerChange {
            update: Some(lib::MediaPlayerUpdate::new().volume(50).muted(true)),
            ..PlayerChange::default()
        };
        assert_eq!(Some(expected), change(&s, Dirty::VOLUME, 0.0));

        s.muted = None;
        let expected = PlayerChange {
            update: Some(lib::MediaPlayerUpdate::new().volume(50)),
            ..PlayerChange::default()
        };
        assert_eq!(Some(expected), change(&s, Dirty::VOLUME, 0.0));

        s.volume_level = None;
        assert_eq!(None, change(&s, Dirty::VOLUME, 0.0));
        let attrs = wire(&s, Dirty::CONNECTION, 0.0);
        assert_eq!(Some(&json!("STANDBY")), attrs.get("state"));
        assert!(!attrs.contains_key("volume") && !attrs.contains_key("muted"));
    }

    /// Each repeat mode and shuffle mode of the device.
    #[test]
    fn repeat_and_shuffle_modes() {
        let cases = [
            (None, None, "OFF", false),
            (Some(RepeatMode::Off), Some(ShuffleMode::Off), "OFF", false),
            (Some(RepeatMode::All), Some(ShuffleMode::Songs), "ALL", true),
            (
                Some(RepeatMode::One),
                Some(ShuffleMode::Albums),
                "ONE",
                true,
            ),
            (
                Some(RepeatMode::Unknown),
                Some(ShuffleMode::Unknown),
                "OFF",
                false,
            ),
        ];
        for (repeat, shuffle, wire_repeat, wire_shuffle) in cases {
            let s = Snapshot {
                shuffle,
                repeat,
                ..Snapshot::default()
            };
            let expected = json!({ "repeat": wire_repeat, "shuffle": wire_shuffle });
            let attrs = wire(&s, Dirty::SHUFFLE_REPEAT, 0.0);
            assert_eq!(expected, Value::Object(attrs), "{repeat:?} {shuffle:?}");
        }
    }

    /// Empty texts clear the attribute in the Remote, so they are kept.
    #[test]
    fn empty_texts_are_kept() {
        let s = Snapshot {
            connected: true,
            power: Power::Off,
            title: Some("Song".into()),
            ..Snapshot::default()
        };
        let expected = lib::MediaPlayerUpdate::new()
            .title("")
            .artist("")
            .album("")
            .media_type("")
            .image_url("");
        let change = change(&s, Dirty::METADATA | Dirty::ARTWORK, 0.0);
        assert_eq!(Some(Some(expected)), change.map(|c| c.update));
    }

    /// The position pair and the length in whole seconds. A length or a position out of the
    /// range of the library is `u32::MAX`.
    #[test]
    fn position_and_length() {
        let s = Snapshot {
            connected: true,
            state: Some(PlaybackState::Paused),
            ..at_10(0.0)
        };
        let expected = PlayerChange {
            state: Some(lib::MediaPlayerState::Paused),
            duration: Some(20),
            position: Some(Position {
                seconds: 10,
                at: cocoa_timestamp(1000.0),
            }),
            ..PlayerChange::default()
        };
        assert_eq!(Some(expected), change(&s, Dirty::PLAYBACK, 1050.0));
        let only_position = change(&s, Dirty::POSITION, 1050.0).expect("a change");
        assert_eq!(None, only_position.duration);
        assert!(only_position.position.is_some());

        let long = Snapshot {
            duration: Some(1e12),
            connected: true,
            state: Some(PlaybackState::Paused),
            ..at_10(0.0)
        };
        let duration = change(&long, Dirty::DURATION, 1050.0).and_then(|c| c.duration);
        assert_eq!(Some(u32::MAX), duration);
        // A negative or not a number length is 0.
        for length in [-5.0, f64::NAN] {
            let bad = Snapshot {
                duration: Some(length),
                connected: true,
                state: Some(PlaybackState::Paused),
                ..at_10(0.0)
            };
            let duration = change(&bad, Dirty::DURATION, 1050.0).and_then(|c| c.duration);
            assert_eq!(Some(0), duration, "{length}");
        }

        // A position out of the range of the library is `u32::MAX`.
        let far = Snapshot {
            elapsed: Some(1e12),
            duration: None,
            ..s
        };
        let position = change(&far, Dirty::POSITION, 1050.0).and_then(|c| c.position);
        assert_eq!(Some(u32::MAX), position.map(|p| p.seconds));
    }

    /// A position change is the most frequent change. It allocates nothing: the update of the
    /// library is built in the link, and only when the pair is sent.
    #[test]
    fn alloc_position_change() {
        let s = Snapshot {
            connected: true,
            state: Some(PlaybackState::Playing),
            ..at_10(1.0)
        };
        let (change, allocs) =
            crate::util::alloc_count::measure(|| change(&s, Dirty::POSITION, 1000.5));
        assert!(change.is_some_and(|c| c.position.is_some() && c.update.is_none()));
        assert_eq!(0, allocs.blocks, "{allocs:?}");
    }

    // The `#[proptest]` macro writes paths that the lint finds too long.
    #[allow(unused_qualifications)]
    mod props {
        use super::super::*;
        use proptest::prelude::*;
        use test_strategy::proptest;

        /// Each time in range has whole microseconds and keeps its value as text, so the
        /// position pre-filter can compare times for equality.
        #[proptest]
        fn position_time_keeps_its_value_as_text(#[strategy(-9.0e8..4.0e9)] at: f64) {
            let time = cocoa_timestamp(at).expect("a time in range");
            prop_assert_eq!(0, time.subsec_nanosecond() % 1000);
            let text = position_text(time);
            prop_assert_eq!(Some(time), text.parse::<jiff::Timestamp>().ok());
        }

        /// Any position values give the position of the snapshot rounded down to whole seconds,
        /// or 0 without a time when there is no position. A time comes only from a timestamp
        /// and is never after now.
        #[proptest]
        fn any_position_values_give_a_pair(
            elapsed: Option<f64>,
            elapsed_timestamp: Option<f64>,
            rate: Option<f32>,
            duration: Option<f64>,
            #[strategy(0.0..1.0e9)] now: f64,
        ) {
            let s = Snapshot {
                connected: true,
                power: Power::On,
                state: Some(PlaybackState::Playing),
                elapsed,
                elapsed_timestamp,
                rate,
                duration,
                ..Snapshot::default()
            };
            let change = change(&s, Dirty::POSITION | Dirty::DURATION, now).expect("a change");
            let position = change.position.expect("a position");
            match s.position(now) {
                Some(p) if p < f64::from(u32::MAX) => {
                    let seconds = f64::from(position.seconds);
                    prop_assert!(seconds <= p && p < seconds + 1.0, "{p} {seconds}");
                }
                Some(_) => prop_assert_eq!(u32::MAX, position.seconds),
                None => {
                    prop_assert_eq!(0, position.seconds);
                    prop_assert_eq!(None, position.at);
                }
            }
            if elapsed_timestamp.is_none() {
                prop_assert_eq!(None, position.at);
            }
            if let (Some(at), Some(limit)) = (position.at, cocoa_timestamp(now)) {
                prop_assert!(at <= limit, "{at} > {limit}");
            }
        }
    }
}
