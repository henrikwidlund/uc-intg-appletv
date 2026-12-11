// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Media player entity.

use crate::device::state::{Dirty, Power, Snapshot};
use crate::entities::{SelectKind, select};
use crate::errors::ServiceError;
use crate::logging::RemoteText;
use ratv::Key;
use ratv::mrp::{MediaSubType, MediaType, PlaybackState, RepeatMode, ShuffleMode};
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::fmt::Write as _;
use std::str::FromStr;
use std::time::Duration;
use uc_api::intg::AvailableIntgEntity;
use uc_api::{
    MediaContentType, MediaPlayerAttribute as Attr, MediaPlayerCommand as Cmd,
    MediaPlayerDeviceClass, MediaPlayerFeature as F, MediaPlayerOptionField, MediaPlayerRepeatMode,
};

/// Additional commands that are not covered by the media player features.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, strum::AsRefStr, strum::EnumString, strum::VariantArray,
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

const FEATURES: &[F] = &[
    F::OnOff,
    F::Toggle,
    F::PlayPause,
    F::Stop,
    F::Next,
    F::Previous,
    F::FastForward,
    F::Rewind,
    F::Seek,
    F::Repeat,
    F::Shuffle,
    F::MediaDuration,
    F::MediaPosition,
    F::MediaTitle,
    F::MediaArtist,
    F::MediaAlbum,
    F::MediaImageUrl,
    F::MediaType,
    F::Home,
    F::Menu,
    F::ContextMenu,
    F::Guide,
    F::DPad,
    F::ChannelSwitcher,
    F::SelectSource,
    F::SelectSoundMode,
    F::AudioTrack,
    F::Subtitle,
    F::PlayMedia,
    F::BrowseMedia,
];

const VOLUME_FEATURES: &[F] = &[
    F::Volume,
    F::VolumeUpDown,
    F::MuteToggle,
    F::Mute,
    F::Unmute,
];

/// Browse and play media ids are always stable: bit 0.
const STABLE_ID_SUPPORT: u8 = 1;

pub fn definition(mut entity: AvailableIntgEntity) -> AvailableIntgEntity {
    use strum::VariantArray;

    entity.device_class = Some(MediaPlayerDeviceClass::TV.as_ref().into());
    entity.features = Some(
        FEATURES
            .iter()
            .chain(VOLUME_FEATURES)
            .map(|f| f.as_ref().to_string())
            .collect(),
    );
    let simple: Vec<&str> = SimpleCommand::VARIANTS.iter().map(AsRef::as_ref).collect();
    let mut options = Map::new();
    options.insert(
        MediaPlayerOptionField::SimpleCommands.as_ref().into(),
        json!(simple),
    );
    options.insert(
        MediaPlayerOptionField::StableIdSupport.as_ref().into(),
        json!(STABLE_ID_SUPPORT),
    );
    entity.options = Some(options);
    entity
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
    // Without a time, the controller sets the time of now when it sends the position, see
    // [`position_timestamp`].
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
pub fn position_timestamp() -> String {
    position_text(jiff::Timestamp::now())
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

/// Map a media player command to an action.
pub fn command(cmd_id: &str, params: Option<&Map<String, Value>>) -> Result<Action, ServiceError> {
    if let Ok(simple) = SimpleCommand::from_str(cmd_id) {
        return Ok(simple_command(simple));
    }
    let cmd = Cmd::from_str(cmd_id).map_err(|_| {
        ServiceError::BadRequest(format!("Unknown command: {}", RemoteText(cmd_id)))
    })?;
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
        Cmd::Seek => {
            let position = param_f64(params, "media_position")?;
            if position < 0.0 {
                return Err(invalid_param("media_position"));
            }
            Action::Seek(position)
        }
        Cmd::Volume => {
            let v = param_f64(params, "volume")?;
            if !(0.0..=100.0).contains(&v) {
                return Err(invalid_param("volume"));
            }
            Action::Volume(v.round() as u8)
        }
        Cmd::VolumeUp => Action::VolumeUp,
        Cmd::VolumeDown => Action::VolumeDown,
        Cmd::MuteToggle => Action::MuteToggle,
        Cmd::Mute => Action::Mute(true),
        Cmd::Unmute => Action::Mute(false),
        Cmd::Repeat => {
            let mode = MediaPlayerRepeatMode::from_str(param_str(params, "repeat")?)
                .map_err(|_| invalid_param("repeat"))?;
            Action::Repeat(match mode {
                MediaPlayerRepeatMode::Off => RepeatMode::Off,
                MediaPlayerRepeatMode::All => RepeatMode::All,
                MediaPlayerRepeatMode::One => RepeatMode::One,
            })
        }
        Cmd::Shuffle => {
            let on = param(params, "shuffle")?
                .as_bool()
                .ok_or_else(|| invalid_param("shuffle"))?;
            Action::Shuffle(if on {
                ShuffleMode::Songs
            } else {
                ShuffleMode::Off
            })
        }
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
        Cmd::SelectSource => Action::SelectSource(param_str(params, "source")?.into()),
        Cmd::SelectSoundMode => Action::SelectSoundMode(param_str(params, "mode")?.into()),
        Cmd::AudioTrack => Action::CycleAudioTrack,
        Cmd::Subtitle => Action::CycleSubtitle,
        Cmd::PlayMedia => Action::PlayMedia(param_str(params, "media_id")?.into()),
        _ => return Err(ServiceError::NotSupported(cmd_id.into())),
    };
    Ok(action)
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

/// Value of a required parameter. The rule for all required command parameters: a parameter that
/// is absent gives "Missing parameter: {name}". A parameter that is present with a wrong type or
/// a bad value gives [`invalid_param`]. JSON `null` is present. An optional parameter with a bad
/// value uses its default.
pub fn param<'a>(
    params: Option<&'a Map<String, Value>>,
    name: &str,
) -> Result<&'a Value, ServiceError> {
    params
        .and_then(|p| p.get(name))
        .ok_or_else(|| ServiceError::BadRequest(format!("Missing parameter: {name}")))
}

/// Error "Invalid parameter: {name}", see [`param`].
pub fn invalid_param(name: &str) -> ServiceError {
    ServiceError::BadRequest(format!("Invalid parameter: {name}"))
}

/// Text parameter, see [`param`].
pub fn param_str<'a>(
    params: Option<&'a Map<String, Value>>,
    name: &str,
) -> Result<&'a str, ServiceError> {
    param(params, name)?
        .as_str()
        .ok_or_else(|| invalid_param(name))
}

/// Number parameter, see [`param`]. `NaN` and infinite values are rejected.
fn param_f64(params: Option<&Map<String, Value>>, name: &str) -> Result<f64, ServiceError> {
    let value = param(params, name)?;
    value
        .as_f64()
        .or_else(|| value.as_str().and_then(|s| s.trim().parse().ok()))
        .filter(|v: &f64| v.is_finite())
        .ok_or_else(|| invalid_param(name))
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

    #[test]
    fn map_commands() {
        assert_eq!(
            Action::Press(Key::Up),
            command("cursor_up", None).expect("ok")
        );
        assert_eq!(Action::Press(Key::Menu), command("back", None).expect("ok"));
        assert_eq!(Action::ControlCenter, command("menu", None).expect("ok"));
        assert_eq!(
            Action::ContextMenu,
            command("context_menu", None).expect("ok")
        );
        assert_eq!(
            Action::Hold(Key::PlayPause, Duration::from_secs(1)),
            command("PLAY_PAUSE_HOLD", None).expect("ok")
        );
        assert!(command("TOP_MENU", None).is_err());
        assert_eq!(
            Action::FastForwardBegin,
            command("fast_forward", None).expect("ok")
        );
        assert_eq!(
            Action::Skip(false),
            command("SKIP_BACKWARD", None).expect("ok")
        );
    }

    #[test]
    fn map_commands_with_params() {
        let p = params(json!({ "volume": 42.4 }));
        assert_eq!(Action::Volume(42), command("volume", Some(&p)).expect("ok"));
        let p = params(json!({ "volume": "100" }));
        assert_eq!(
            Action::Volume(100),
            command("volume", Some(&p)).expect("ok")
        );
        let p = params(json!({ "media_position": 61 }));
        assert_eq!(Action::Seek(61.0), command("seek", Some(&p)).expect("ok"));
        let p = params(json!({ "repeat": "ONE" }));
        assert_eq!(
            Action::Repeat(RepeatMode::One),
            command("repeat", Some(&p)).expect("ok")
        );
        let p = params(json!({ "shuffle": true }));
        assert_eq!(
            Action::Shuffle(ShuffleMode::Songs),
            command("shuffle", Some(&p)).expect("ok")
        );
        let p = params(json!({ "source": "Music" }));
        assert_eq!(
            Action::SelectSource("Music".into()),
            command("select_source", Some(&p)).expect("ok")
        );
    }

    #[test]
    fn invalid_commands() {
        assert!(matches!(
            command("foo", None),
            Err(ServiceError::BadRequest(_))
        ));
        assert!(matches!(
            command("volume", None),
            Err(ServiceError::BadRequest(_))
        ));
        assert!(matches!(
            command("eject", None),
            Err(ServiceError::NotSupported(_))
        ));
    }

    #[test]
    fn parameter_error_texts() {
        let bad = |text: &str| Err(ServiceError::BadRequest(text.into()));
        // An absent parameter is missing, with and without other parameters.
        for (cmd, name) in [
            ("seek", "media_position"),
            ("volume", "volume"),
            ("repeat", "repeat"),
            ("shuffle", "shuffle"),
            ("select_source", "source"),
            ("select_sound_mode", "mode"),
            ("play_media", "media_id"),
        ] {
            let missing = bad(&format!("Missing parameter: {name}"));
            assert_eq!(missing, command(cmd, None), "{cmd}");
            let p = params(json!({ "other": 1 }));
            assert_eq!(missing, command(cmd, Some(&p)), "{cmd}");
            // JSON `null` is present, so it is invalid.
            let p = params(json!({ name: null }));
            assert_eq!(
                bad(&format!("Invalid parameter: {name}")),
                command(cmd, Some(&p)),
                "{cmd}"
            );
        }
        // A wrong type or a bad value is invalid.
        for (cmd, name, value) in [
            ("seek", "media_position", json!(true)),
            ("seek", "media_position", json!(-1)),
            ("volume", "volume", json!("loud")),
            ("volume", "volume", json!(101)),
            ("repeat", "repeat", json!(1)),
            ("repeat", "repeat", json!("SOME")),
            ("shuffle", "shuffle", json!("true")),
            ("select_source", "source", json!(1)),
            ("select_sound_mode", "mode", json!(["a"])),
            ("play_media", "media_id", json!({})),
        ] {
            let p = params(json!({ name: value }));
            assert_eq!(
                bad(&format!("Invalid parameter: {name}")),
                command(cmd, Some(&p)),
                "{cmd} {value}"
            );
        }
    }

    #[test]
    fn invalid_numbers() {
        for (cmd, p) in [
            ("volume", json!({ "volume": 150 })),
            ("volume", json!({ "volume": -1 })),
            ("volume", json!({ "volume": "NaN" })),
            ("volume", json!({ "volume": "inf" })),
            ("seek", json!({ "media_position": -5 })),
            ("seek", json!({ "media_position": "NaN" })),
            ("seek", json!({ "media_position": "-inf" })),
        ] {
            assert!(
                matches!(
                    command(cmd, Some(&params(p.clone()))),
                    Err(ServiceError::BadRequest(_))
                ),
                "{cmd} {p}"
            );
        }
        let p = params(json!({ "media_position": 0 }));
        assert_eq!(Action::Seek(0.0), command("seek", Some(&p)).expect("ok"));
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

        s.volume_level = None;
        s.muted = None;
        attrs.clear();
        attributes(&s, Dirty::VOLUME, 0.0, &mut attrs);
        assert_eq!(Some(&Value::Null), attrs.get("volume"));
        assert_eq!(Some(&Value::Null), attrs.get("muted"));
    }
}
