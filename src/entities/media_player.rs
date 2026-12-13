// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Media player entity.

use crate::config_store::DeviceConfig;
use crate::device::state::{Dirty, Power, Snapshot};
use crate::entities::{EntityKind, SelectKind, entity_name, select, texts};
use crate::errors::ServiceError;
use crate::logging::RemoteText;
use ratv::Key;
use ratv::mrp::{MediaSubType, MediaType, PlaybackState, RepeatMode, ShuffleMode};
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::fmt::Write as _;
use std::str::FromStr;
use std::time::Duration;
use uc_api::{
    MediaContentType, MediaPlayerAttribute as Attr, MediaPlayerCommand as Cmd,
    MediaPlayerRepeatMode,
};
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
pub fn state(s: &Snapshot) -> &'static str {
    if !s.connected {
        return "UNAVAILABLE";
    }
    if s.power == Power::Off {
        return "OFF";
    }
    match s.state {
        Some(PlaybackState::Playing) => "PLAYING",
        Some(PlaybackState::Paused | PlaybackState::Interrupted) => "PAUSED",
        Some(PlaybackState::Seeking) => "BUFFERING",
        _ => "STANDBY",
    }
}

/// Insert the attributes of the dirty groups.
pub fn attributes(s: &Snapshot, dirty: Dirty, now: f64, out: &mut Map<String, Value>) {
    if dirty.any(Dirty::CONNECTION | Dirty::POWER | Dirty::PLAYBACK) {
        set(out, Attr::State, state(s).into());
    }
    // Media attributes are empty while off. They are kept while disconnected.
    let off = s.power == Power::Off;

    // Unknown values are sent as null, so the Remote does not keep an old value.
    if dirty.any(Dirty::VOLUME | Dirty::CONNECTION) {
        set(
            out,
            Attr::Volume,
            s.volume_percent().map_or(Value::Null, Value::from),
        );
        set(out, Attr::Muted, s.muted.map_or(Value::Null, Value::from));
    }
    if dirty.any(Dirty::METADATA | Dirty::POWER | Dirty::CONNECTION) {
        metadata_attributes(s, off, out);
    }
    // With PLAYBACK, so a resume sends a new timestamp.
    if dirty
        .any(Dirty::POSITION | Dirty::DURATION | Dirty::PLAYBACK | Dirty::POWER | Dirty::CONNECTION)
    {
        position_attributes(s, off, now, dirty, out);
    }
    if dirty.any(Dirty::ARTWORK | Dirty::POWER | Dirty::CONNECTION) {
        let url = if off || s.state.is_none() {
            None
        } else {
            s.artwork_url.as_deref()
        };
        set(out, Attr::MediaImageUrl, url.unwrap_or("").into());
    }
    if dirty.any(Dirty::APPS | Dirty::CONNECTION) {
        set(out, Attr::SourceList, json!(select::app_names(s)));
    }
    if dirty.any(Dirty::APPS | Dirty::APP | Dirty::CONNECTION) {
        set(out, Attr::Source, current_app(s).unwrap_or_default().into());
    }
    if dirty.any(Dirty::OUTPUTS | Dirty::CONNECTION) {
        set(out, Attr::SoundModeList, json!(select::output_names(s)));
        let current = select::current_output(s).unwrap_or_default();
        set(out, Attr::SoundMode, current.into());
    }
    if dirty.any(Dirty::SHUFFLE_REPEAT | Dirty::CONNECTION) {
        shuffle_repeat_attributes(s, out);
    }
}

fn set(out: &mut Map<String, Value>, a: Attr, v: Value) {
    out.insert(a.as_ref().into(), v);
}

fn metadata_attributes(s: &Snapshot, off: bool, out: &mut Map<String, Value>) {
    let text =
        |v: &Option<String>| -> Value { if off { "" } else { v.as_deref().unwrap_or("") }.into() };
    let title = if off { "" } else { title(s).unwrap_or("") };
    set(out, Attr::MediaTitle, title.into());
    // TV shows have the series name as artist.
    let artist = if s.artist.is_some() {
        &s.artist
    } else {
        &s.series_name
    };
    set(out, Attr::MediaArtist, text(artist));
    set(out, Attr::MediaAlbum, text(&s.album));
    let media_type = if off { None } else { media_type(s) };
    set(
        out,
        Attr::MediaType,
        media_type
            .as_ref()
            .map_or("", MediaContentType::as_str)
            .into(),
    );
}

fn position_attributes(
    s: &Snapshot,
    off: bool,
    now: f64,
    dirty: Dirty,
    out: &mut Map<String, Value>,
) {
    let (pos, at) = if off {
        (0, None)
    } else {
        position_pair(s, now)
    };
    set(out, Attr::MediaPosition, pos.into());
    // Not for a position change only: the duration stays the same.
    if dirty.any(Dirty::DURATION | Dirty::PLAYBACK | Dirty::POWER | Dirty::CONNECTION) {
        let duration = if off { None } else { s.duration };
        set(
            out,
            Attr::MediaDuration,
            duration.map_or(0, |d| d.round() as u64).into(),
        );
    }
    // Without a time, the position pre-filter of the link sets the time of now when it sends
    // the position, see [`position_text`].
    let at = at.and_then(cocoa_timestamp).map(position_text);
    set(
        out,
        Attr::MediaPositionUpdatedAt,
        at.map_or(Value::Null, Value::from),
    );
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
fn position_pair(s: &Snapshot, now: f64) -> (u64, Option<f64>) {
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
    // `position` is finite and never below 0.
    (secs as u64, at)
}

/// The time of `at` (MRP time), or `None` if it is out of range.
fn cocoa_timestamp(at: f64) -> Option<jiff::Timestamp> {
    let since_epoch = jiff::SignedDuration::try_from_secs_f64(at + COCOA_EPOCH_SECS).ok()?;
    jiff::Timestamp::from_duration(since_epoch).ok()
}

/// Time for `media_position_updated_at`, like `2026-11-04T15:37:27.106292+00:00`.
pub fn position_text(time: jiff::Timestamp) -> String {
    let mut text = String::with_capacity(32);
    // Writing to a `String` does not fail.
    let _ = write!(text, "{}", time.strftime("%Y-%m-%dT%H:%M:%S%.6f+00:00"));
    text
}

/// [`position_text`] of now.
#[cfg(test)]
pub fn position_timestamp() -> String {
    position_text(jiff::Timestamp::now())
}

/// Typed update from the attributes of [`attributes`]. Unknown attributes and values that do not
/// fit are left out, also a `null` volume, mute or position time: the library has no `null`
/// for them. `None` if nothing is left.
pub fn update(attrs: Map<String, Value>) -> Option<lib::MediaPlayerUpdate> {
    let mut update = lib::MediaPlayerUpdate::new();
    let mut any = false;
    for (key, value) in attrs {
        let Ok(attr) = Attr::from_str(&key) else {
            continue;
        };
        update = match (attr, value) {
            (Attr::State, Value::String(state)) => match typed_state(&state) {
                Some(state) => update.state(state),
                None => continue,
            },
            (Attr::Volume, Value::Number(n)) => match n.as_u64() {
                Some(volume) => update.volume(volume.min(100) as u8),
                None => continue,
            },
            (Attr::Muted, Value::Bool(muted)) => update.muted(muted),
            (Attr::MediaPosition, Value::Number(n)) => match seconds(&n) {
                Some(position) => update.position(position),
                None => continue,
            },
            (Attr::MediaDuration, Value::Number(n)) => match seconds(&n) {
                Some(duration) => update.duration(duration),
                None => continue,
            },
            (Attr::MediaPositionUpdatedAt, Value::String(at)) => update.position_updated_at(at),
            (Attr::MediaTitle, Value::String(title)) => update.title(title),
            (Attr::MediaArtist, Value::String(artist)) => update.artist(artist),
            (Attr::MediaAlbum, Value::String(album)) => update.album(album),
            (Attr::MediaType, Value::String(media_type)) => update.media_type(media_type),
            (Attr::MediaImageUrl, Value::String(url)) => update.image_url(url),
            (Attr::Source, Value::String(source)) => update.source(source),
            (Attr::SourceList, Value::Array(items)) => update.source_list(texts(items)),
            (Attr::SoundMode, Value::String(mode)) => update.sound_mode(mode),
            (Attr::SoundModeList, Value::Array(items)) => update.sound_mode_list(texts(items)),
            (Attr::Repeat, Value::String(mode)) => match typed_repeat(&mode) {
                Some(mode) => update.repeat(mode),
                None => continue,
            },
            (Attr::Shuffle, Value::Bool(shuffle)) => update.shuffle(shuffle),
            _ => continue,
        };
        any = true;
    }
    any.then_some(update)
}

/// Whole seconds of a position or a duration. A value above `u32::MAX` is `u32::MAX`. `None`
/// for a negative number or a float.
fn seconds(n: &serde_json::Number) -> Option<u32> {
    n.as_u64()
        .map(|secs| u32::try_from(secs).unwrap_or(u32::MAX))
}

/// The library state of a [`state`] text.
fn typed_state(state: &str) -> Option<lib::MediaPlayerState> {
    use lib::MediaPlayerState as S;
    Some(match state {
        "ON" => S::On,
        "OFF" => S::Off,
        "PLAYING" => S::Playing,
        "PAUSED" => S::Paused,
        "STANDBY" => S::Standby,
        "BUFFERING" => S::Buffering,
        "UNAVAILABLE" => S::Unavailable,
        "UNKNOWN" => S::Unknown,
        _ => return None,
    })
}

/// The library repeat mode of a repeat text.
fn typed_repeat(mode: &str) -> Option<lib::RepeatMode> {
    Some(match MediaPlayerRepeatMode::from_str(mode).ok()? {
        MediaPlayerRepeatMode::Off => lib::RepeatMode::Off,
        MediaPlayerRepeatMode::All => lib::RepeatMode::All,
        MediaPlayerRepeatMode::One => lib::RepeatMode::One,
    })
}

fn shuffle_repeat_attributes(s: &Snapshot, out: &mut Map<String, Value>) {
    let repeat = match s.repeat {
        Some(RepeatMode::All) => MediaPlayerRepeatMode::All,
        Some(RepeatMode::One) => MediaPlayerRepeatMode::One,
        _ => MediaPlayerRepeatMode::Off,
    };
    set(out, Attr::Repeat, repeat.as_ref().into());
    let shuffle = matches!(s.shuffle, Some(ShuffleMode::Songs | ShuffleMode::Albums));
    set(out, Attr::Shuffle, shuffle.into());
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

/// Map the name of a media player command without parameters to an action: a simple command,
/// or a command id of the Integration API. A command that needs a parameter gives "Missing
/// parameter: {name}". The remote entity sends its commands by name.
pub fn named(cmd_id: &str) -> Result<Action, ServiceError> {
    if let Ok(simple) = SimpleCommand::from_str(cmd_id) {
        return Ok(simple_command(simple));
    }
    let cmd = Cmd::from_str(cmd_id).map_err(|_| {
        ServiceError::BadRequest(format!("Unknown command: {}", RemoteText(cmd_id)))
    })?;
    let missing = |name: &str| {
        Err(ServiceError::BadRequest(format!(
            "Missing parameter: {name}"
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

/// Map a media player command of the library to an action. The library has checked the
/// parameters. A simple command that this driver does not have is not supported (501), as the
/// library answers an unknown command id.
pub fn action(cmd: lib::MediaPlayerCommand) -> Result<Action, ServiceError> {
    use lib::MediaPlayerCommand as C;
    Ok(match cmd {
        C::On => Action::On,
        C::Off => Action::Off,
        C::Toggle => Action::Toggle,
        C::PlayPause => Action::PlayPause,
        C::Stop => Action::Stop,
        C::Previous => Action::Previous,
        C::Next => Action::Next,
        C::FastForward => Action::FastForwardBegin,
        C::Rewind => Action::RewindBegin,
        C::Seek { position, .. } => Action::Seek(f64::from(position)),
        C::Volume(volume) => Action::Volume(volume),
        C::VolumeUp => Action::VolumeUp,
        C::VolumeDown => Action::VolumeDown,
        C::MuteToggle => Action::MuteToggle,
        C::Mute => Action::Mute(true),
        C::Unmute => Action::Mute(false),
        C::Repeat(lib::RepeatMode::Off) => Action::Repeat(RepeatMode::Off),
        C::Repeat(lib::RepeatMode::All) => Action::Repeat(RepeatMode::All),
        C::Repeat(lib::RepeatMode::One) => Action::Repeat(RepeatMode::One),
        C::Shuffle(on) => Action::Shuffle(if on {
            ShuffleMode::Songs
        } else {
            ShuffleMode::Off
        }),
        C::ChannelUp => Action::Press(Key::ChannelUp),
        C::ChannelDown => Action::Press(Key::ChannelDown),
        C::CursorUp => Action::Press(Key::Up),
        C::CursorDown => Action::Press(Key::Down),
        C::CursorLeft => Action::Press(Key::Left),
        C::CursorRight => Action::Press(Key::Right),
        C::CursorEnter => Action::Press(Key::Select),
        C::Home => Action::Press(Key::Home),
        // The Menu key opens Control Center.
        C::Menu => Action::ControlCenter,
        C::ContextMenu => Action::ContextMenu,
        C::Guide => Action::Press(Key::Guide),
        C::Back => Action::Press(Key::Menu),
        C::SelectSource(source) => Action::SelectSource(source),
        C::SelectSoundMode(mode) => Action::SelectSoundMode(mode),
        C::AudioTrack => Action::CycleAudioTrack,
        C::Subtitle => Action::CycleSubtitle,
        C::PlayMedia { media_id, .. } => Action::PlayMedia(media_id),
        C::Simple(name) => match SimpleCommand::from_str(&name) {
            Ok(simple) => simple_command(simple),
            Err(_) => {
                return Err(ServiceError::NotSupported(format!(
                    "Unknown command: {}",
                    RemoteText(&name)
                )));
            }
        },
        other => return Err(ServiceError::NotSupported(command_name(&other).into())),
    })
}

/// Name of a media player command of the library, for the log: the command id, or the name of
/// a simple command. `"simple"` for a simple command that this driver does not have, `"digit"`
/// for a digit above 9, and `"unknown"` for a command that this driver does not know.
pub fn command_name(cmd: &lib::MediaPlayerCommand) -> &'static str {
    use lib::MediaPlayerCommand as C;
    let wire: &'static Cmd = match cmd {
        C::On => &Cmd::On,
        C::Off => &Cmd::Off,
        C::Toggle => &Cmd::Toggle,
        C::PlayPause => &Cmd::PlayPause,
        C::Stop => &Cmd::Stop,
        C::Previous => &Cmd::Previous,
        C::Next => &Cmd::Next,
        C::FastForward => &Cmd::FastForward,
        C::Rewind => &Cmd::Rewind,
        C::Seek { .. } => &Cmd::Seek,
        C::Volume(_) => &Cmd::Volume,
        C::VolumeUp => &Cmd::VolumeUp,
        C::VolumeDown => &Cmd::VolumeDown,
        C::MuteToggle => &Cmd::MuteToggle,
        C::Mute => &Cmd::Mute,
        C::Unmute => &Cmd::Unmute,
        C::Repeat(_) => &Cmd::Repeat,
        C::Shuffle(_) => &Cmd::Shuffle,
        C::ChannelUp => &Cmd::ChannelUp,
        C::ChannelDown => &Cmd::ChannelDown,
        C::CursorUp => &Cmd::CursorUp,
        C::CursorDown => &Cmd::CursorDown,
        C::CursorLeft => &Cmd::CursorLeft,
        C::CursorRight => &Cmd::CursorRight,
        C::CursorEnter => &Cmd::CursorEnter,
        C::Digit(0) => &Cmd::Digit_0,
        C::Digit(1) => &Cmd::Digit_1,
        C::Digit(2) => &Cmd::Digit_2,
        C::Digit(3) => &Cmd::Digit_3,
        C::Digit(4) => &Cmd::Digit_4,
        C::Digit(5) => &Cmd::Digit_5,
        C::Digit(6) => &Cmd::Digit_6,
        C::Digit(7) => &Cmd::Digit_7,
        C::Digit(8) => &Cmd::Digit_8,
        C::Digit(9) => &Cmd::Digit_9,
        C::Digit(_) => return "digit",
        C::FunctionRed => &Cmd::FunctionRed,
        C::FunctionGreen => &Cmd::FunctionGreen,
        C::FunctionYellow => &Cmd::FunctionYellow,
        C::FunctionBlue => &Cmd::FunctionBlue,
        C::Home => &Cmd::Home,
        C::Menu => &Cmd::Menu,
        C::ContextMenu => &Cmd::ContextMenu,
        C::Guide => &Cmd::Guide,
        C::Info => &Cmd::Info,
        C::Back => &Cmd::Back,
        C::SelectSource(_) => &Cmd::SelectSource,
        C::SelectSoundMode(_) => &Cmd::SelectSoundMode,
        C::Record => &Cmd::Record,
        C::MyRecordings => &Cmd::MyRecordings,
        C::Live => &Cmd::Live,
        C::Eject => &Cmd::Eject,
        C::OpenClose => &Cmd::OpenClose,
        C::AudioTrack => &Cmd::AudioTrack,
        C::Subtitle => &Cmd::Subtitle,
        C::Settings => &Cmd::Settings,
        C::PlayMedia { .. } => &Cmd::PlayMedia,
        C::ClearPlaylist => &Cmd::ClearPlaylist,
        C::Simple(name) => {
            return SimpleCommand::from_str(name).map_or("simple", <&'static str>::from);
        }
        _ => return "unknown",
    };
    wire.as_ref()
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

    #[test]
    fn duration_and_live_sensor_only_when_the_duration_changes() {
        use crate::entities::{EntityKind, SensorKind, attributes};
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
        let build = |s: &Snapshot, dirty, kind| {
            let mut out = Map::new();
            attributes(s, kind, dirty, 0.0, &mut out);
            out
        };
        let live = EntityKind::Sensor(SensorKind::IsLive);

        np.elapsed = Some(20.0);
        let dirty = s.update_now_playing(&np);
        assert!(!dirty.any(Dirty::DURATION));
        let mp = build(&s, dirty, EntityKind::MediaPlayer);
        assert!(mp.contains_key("media_position"));
        assert!(!mp.contains_key("media_duration"));
        assert!(build(&s, dirty, live).is_empty());

        np.duration = Some(300.0);
        let dirty = s.update_now_playing(&np);
        assert!(dirty.any(Dirty::DURATION) && dirty.any(Dirty::POSITION));
        let mp = build(&s, dirty, EntityKind::MediaPlayer);
        assert_eq!(Some(&Value::from(300)), mp.get("media_duration"));
        assert!(!build(&s, dirty, live).is_empty());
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

    fn params(v: Value) -> Map<String, Value> {
        v.as_object().cloned().expect("object")
    }

    /// The command of the library for `cmd_id` and `params`, as the library parses it.
    fn library(cmd_id: &str, params: Value) -> Result<lib::MediaPlayerCommand, lib::CommandError> {
        use lib::EntityKind as _;
        lib::MediaPlayer::parse_command(cmd_id, params.as_object().cloned().unwrap_or_default())
    }

    /// The action of a command that the library takes.
    fn typed(cmd_id: &str, params: Value) -> Result<Action, ServiceError> {
        action(library(cmd_id, params).expect("the library takes the command"))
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
            assert_eq!(*name, command_name(&cmd));
        }
        for simple in SimpleCommand::VARIANTS {
            let cmd = library(simple.as_ref(), json!({})).expect("a simple command");
            assert_eq!(simple.as_ref(), command_name(&cmd));
        }
        let unknown = library("NOT_OURS", json!({})).expect("a simple command");
        assert_eq!("simple", command_name(&unknown));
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
    /// needs a parameter is missing it, an unknown name is a bad request.
    #[test]
    fn named_commands() {
        use strum::{VariantArray, VariantNames};
        assert_eq!(Ok(Action::Press(Key::Up)), named("cursor_up"));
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
        assert_eq!(
            Err(ServiceError::BadRequest(
                "Unknown command: \"TOP_MENU\"".into()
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
        let mut s = Snapshot::default();
        assert_eq!("UNAVAILABLE", state(&s));
        s.connected = true;
        assert_eq!("STANDBY", state(&s));
        s.state = Some(PlaybackState::Playing);
        assert_eq!("PLAYING", state(&s));
        s.state = Some(PlaybackState::Interrupted);
        assert_eq!("PAUSED", state(&s));
        s.state = Some(PlaybackState::Seeking);
        assert_eq!("BUFFERING", state(&s));
        s.power = Power::Off;
        assert_eq!("OFF", state(&s));
    }

    #[test]
    fn position_timestamp_has_microseconds_and_offset() {
        let ts = position_timestamp();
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
        let mut attrs = Map::new();
        attributes(&s, Dirty::ALL, 0.0, &mut attrs);
        assert_eq!(Some(&json!("")), attrs.get("media_title"));
        assert_eq!(Some(&json!("OFF")), attrs.get("state"));
    }

    /// Unknown volume and mute are `null` in the attributes and left out of the typed update.
    #[test]
    fn unknown_volume_is_null() {
        let mut s = Snapshot {
            connected: true,
            volume_level: Some(0.5),
            muted: Some(true),
            ..Snapshot::default()
        };
        let mut attrs = Map::new();
        attributes(&s, Dirty::VOLUME, 0.0, &mut attrs);
        assert_eq!(Some(&json!(50)), attrs.get("volume"));
        assert_eq!(Some(&json!(true)), attrs.get("muted"));
        assert_eq!(
            Some(lib::MediaPlayerUpdate::new().volume(50).muted(true)),
            update(attrs.clone())
        );

        s.volume_level = None;
        s.muted = None;
        attrs.clear();
        attributes(&s, Dirty::VOLUME, 0.0, &mut attrs);
        assert_eq!(Some(&Value::Null), attrs.get("volume"));
        assert_eq!(Some(&Value::Null), attrs.get("muted"));
        assert_eq!(None, update(attrs.clone()));
        attrs.insert("state".into(), "ON".into());
        assert_eq!(
            Some(lib::MediaPlayerUpdate::new().state(lib::MediaPlayerState::On)),
            update(attrs)
        );
    }

    /// Each state and repeat text keeps its text in the typed update.
    #[test]
    fn states_and_repeat_modes_in_the_typed_update() {
        use lib::EntityKind as _;
        let states = [
            "ON",
            "OFF",
            "PLAYING",
            "PAUSED",
            "STANDBY",
            "BUFFERING",
            "UNAVAILABLE",
            "UNKNOWN",
        ];
        for state in states {
            let attrs = params(json!({ "state": state }));
            let typed = update(attrs.clone()).map(lib::MediaPlayer::attributes);
            assert_eq!(Some(attrs), typed, "{state}");
        }
        for mode in ["OFF", "ALL", "ONE"] {
            let attrs = params(json!({ "repeat": mode }));
            let typed = update(attrs.clone()).map(lib::MediaPlayer::attributes);
            assert_eq!(Some(attrs), typed, "{mode}");
        }
    }

    /// Empty texts clear the attribute in the Remote, so they are kept.
    #[test]
    fn empty_texts_are_kept_in_the_typed_update() {
        let s = Snapshot {
            connected: true,
            power: Power::Off,
            title: Some("Song".into()),
            ..Snapshot::default()
        };
        let mut attrs = Map::new();
        attributes(&s, Dirty::METADATA | Dirty::ARTWORK, 0.0, &mut attrs);
        let expected = lib::MediaPlayerUpdate::new()
            .title("")
            .artist("")
            .album("")
            .media_type("")
            .image_url("");
        assert_eq!(Some(expected), update(attrs));
    }

    /// The position pair, the duration, and positions out of the range of the library.
    #[test]
    fn positions_in_the_typed_update() {
        let at = "2026-11-04T15:37:27.106292+00:00";
        let attrs = params(json!({
            "media_position": 20,
            "media_duration": 300,
            "media_position_updated_at": at,
        }));
        let expected = lib::MediaPlayerUpdate::new()
            .position(20)
            .duration(300)
            .position_updated_at(at);
        assert_eq!(Some(expected), update(attrs));

        // A position without a time: the time is left out.
        let attrs = params(json!({ "media_position": 0, "media_position_updated_at": null }));
        assert_eq!(
            Some(lib::MediaPlayerUpdate::new().position(0)),
            update(attrs)
        );

        // Above `u32::MAX` is `u32::MAX`; a negative or fractional value is left out.
        let attrs = params(json!({ "media_position": u64::MAX, "media_duration": 1u64 << 32 }));
        let expected = lib::MediaPlayerUpdate::new()
            .position(u32::MAX)
            .duration(u32::MAX);
        assert_eq!(Some(expected), update(attrs));
        let attrs = params(json!({ "media_position": -1, "media_duration": 1.5 }));
        assert_eq!(None, update(attrs));

        // A volume above 100 is 100.
        let attrs = params(json!({ "volume": 250 }));
        assert_eq!(
            Some(lib::MediaPlayerUpdate::new().volume(100)),
            update(attrs)
        );
    }

    /// A position pair is the most frequent change. The library copies the attribute names
    /// into its own map (`MediaPlayerUpdate::set`): 2 names and the node of the map. The text
    /// of the time is moved, not copied.
    #[test]
    fn alloc_typed_position_update() {
        let attrs = params(json!({
            "media_position": 20,
            "media_position_updated_at": "2026-11-04T15:37:27.106292+00:00",
        }));
        // One map for each run of `measure`, built before it.
        let runs = usize::try_from(crate::util::alloc_count::RUNS).expect("runs") + 1;
        let mut inputs = vec![attrs; runs];
        let (typed, allocs) =
            crate::util::alloc_count::measure(|| update(inputs.pop().expect("an input")));
        assert!(typed.is_some());
        // 2 names and 1 node of the map. The bytes limit is about 5 % above the measured value,
        // because other targets and Rust versions can allocate a little more.
        assert!(allocs.blocks == 3 && allocs.bytes <= 705, "{allocs:?}");
    }
}
