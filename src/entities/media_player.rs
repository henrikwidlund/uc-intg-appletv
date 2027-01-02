// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Media player entity.

use crate::config_store::DeviceConfig;
use crate::device::state::{Dirty, Power, ShownArtwork, Snapshot};
use crate::entities::remote::PressAndHold;
use crate::entities::{
    EntityKind, Parsed, Refusal, SelectKind, entity_name, no_command, not_supported, select,
};
use crate::errors::ServiceError;
use crate::logging::RemoteText;
use ratv::Key;
use ratv::mrp::{
    Command, MediaSubType, MediaType, PlaybackState, RepeatMode, ShuffleMode, VolumeCapabilities,
};
use std::borrow::Cow;
use std::str::FromStr;
use std::time::Duration;
use ucr_integration::entity as lib;
use ucr_integration::media;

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
    /// Turn the captions of the playing item on or off.
    CaptionsToggle,
    /// Forget the images that the driver remembers for items.
    ClearImageCache,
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
        T::SearchMedia,
        T::SearchMediaClasses,
        T::Volume,
        T::VolumeUpDown,
        T::MuteToggle,
        T::Mute,
        T::Unmute,
    ]
};

/// The media classes that a search can be limited to. `directory` searches the library of a
/// signed-in Apple TV, else the catalog.
const SEARCH_CLASSES: [&str; 5] = ["album", "playlist", "artist", "track", "directory"];

/// The features of the media player that can change: those that follow what the Apple TV reports
/// (ADR 0035), and the search features, which follow the Apple Music developer token (ADR 0039).
/// Each switch is on while the media player lists its features.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "each bool is a fact of its own"
)]
pub struct MediaFeatures {
    /// `volume`: the volume can be changed, with the `ABSOLUTE` capability.
    pub slider: bool,
    /// `volume_up_down` and `mute_toggle`: the volume can be changed.
    pub keys: bool,
    /// `mute` and `unmute`: the volume can be changed, with the `MUTE` capability.
    pub mute: bool,
    /// `shuffle`: the app lists [`Command::ChangeShuffleMode`].
    pub shuffle: bool,
    /// `repeat`: the app lists [`Command::ChangeRepeatMode`].
    pub repeat: bool,
    /// `search_media` and `search_media_classes`: an Apple Music developer token is stored.
    pub search: bool,
}

impl MediaFeatures {
    /// All features that follow the Apple TV, as the media player has them when the driver adds
    /// the Apple TV without an Apple Music developer token. [`Self::with_search`] sets the
    /// search features.
    pub const ALL: Self = Self {
        slider: true,
        keys: true,
        mute: true,
        shuffle: true,
        repeat: true,
        search: false,
    };

    /// `self` with the search features on or off.
    #[must_use]
    pub const fn with_search(self, search: bool) -> Self {
        Self { search, ..self }
    }

    /// The features after the snapshot `s`, from the features `self` that the media player has.
    /// A switch changes only when the value it depends on is known: the volume switches keep
    /// while the volume control is unknown, `slider` and `mute` also while the capabilities are
    /// unknown, and `shuffle` and `repeat` keep while the command list is empty. `search` does
    /// not depend on the Apple TV and keeps.
    #[must_use]
    pub fn next(self, s: &Snapshot) -> Self {
        let mut f = self;
        match s.volume_available {
            Some(false) => {
                f.slider = false;
                f.keys = false;
                f.mute = false;
            }
            Some(true) => {
                f.keys = true;
                if let Some(c) = s.volume_capabilities {
                    f.slider = c.contains(VolumeCapabilities::ABSOLUTE);
                    f.mute = c.contains(VolumeCapabilities::MUTE);
                }
            }
            None => {}
        }
        if !s.commands.is_empty() {
            f.shuffle = s.commands.contains(&Command::ChangeShuffleMode);
            f.repeat = s.commands.contains(&Command::ChangeRepeatMode);
        }
        f
    }

    /// The media player lists `feature`.
    const fn lists(self, feature: lib::MediaPlayerFeature) -> bool {
        use lib::MediaPlayerFeature as T;
        match feature {
            T::Volume => self.slider,
            T::VolumeUpDown | T::MuteToggle => self.keys,
            T::Mute | T::Unmute => self.mute,
            T::Shuffle => self.shuffle,
            T::Repeat => self.repeat,
            T::SearchMedia | T::SearchMediaClasses => self.search,
            _ => true,
        }
    }
}

/// The media player entity of a device, with the `features` that can change. With
/// `press_and_hold`, it has the press-and-hold feature of the library as its last feature: a held
/// button comes as one hold and one release, see [`parse_held`]. The attribute
/// `search_media_classes` is set also without the search features: the library applies the
/// attributes of a definition only when it adds the entity, and keeps them when it redefines it.
pub fn entity(
    cfg: &DeviceConfig,
    press_and_hold: bool,
    features: MediaFeatures,
) -> lib::Entity<lib::MediaPlayer> {
    use strum::VariantArray;

    let kind = EntityKind::MediaPlayer;
    let entity = lib::MediaPlayer::entity(kind.entity_id(&cfg.key), entity_name(&cfg.name, kind))
        .with_device_class(lib::MediaPlayerDeviceClass::Tv)
        .with_features(FEATURES.iter().copied().filter(|f| features.lists(*f)))
        .with_simple_commands(SimpleCommand::VARIANTS.iter().map(AsRef::as_ref))
        // The media ids of browse and search are always stable.
        .with_stable_ids(lib::StableIds::Always, lib::StableIds::Always)
        .with_attributes(lib::MediaPlayerUpdate::default().search_media_classes(SEARCH_CLASSES));
    if press_and_hold {
        entity.with_press_and_hold()
    } else {
        entity
    }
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
    /// In whole microseconds. `None` without a time: the position pre-filter of the link then
    /// uses the time of now.
    pub at: Option<jiff::Timestamp>,
}

/// Changed attributes of the media player. The position pre-filter of the link adds the state,
/// the length and the position to [`Self::update`], see `driver::position`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlayerChange {
    /// The other attributes. `None` if none of them changed. It must not hold the state, the
    /// length or the position: the pre-filter would not see them.
    pub update: Option<lib::MediaPlayerUpdate>,
    /// Clear the attributes that describe the media with [`lib::MediaPlayerUpdate::clear_media`]:
    /// the Remote shows no value for them. Media attributes in [`Self::update`] are cleared as
    /// well. The state, the length and the position of this change are set after the clear.
    pub clear_media: bool,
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
            && !self.clear_media
            && self.state.is_none()
            && self.duration.is_none()
            && self.position.is_none()
    }

    /// The whole change as one update, without the position pre-filter. A position without a
    /// time is sent without a time.
    #[cfg(test)]
    pub fn into_update(self) -> lib::MediaPlayerUpdate {
        let mut update = self.update.unwrap_or_default();
        if self.clear_media {
            update = update.clear_media();
        }
        if let Some(state) = self.state {
            update = update.state(state);
        }
        if let Some(duration) = self.duration {
            update = update.duration(duration);
        }
        if let Some(Position { seconds, at }) = self.position {
            update = match at {
                Some(at) => with_position(update, seconds, at),
                None => update.position(seconds),
            };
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
    // Media attributes are cleared while off. They are kept while disconnected.
    let off = s.power == Power::Off;
    change.clear_media = off && dirty.any(MEDIA_GROUPS);

    // Unknown volume and mute are left out, so the Remote keeps the last value. With the Mute
    // key rule, the Apple TV does not report the mute: it is left out too.
    if dirty.any(Dirty::VOLUME | Dirty::CONNECTION) {
        if let Some(volume) = s.volume_percent() {
            change.set(|u| u.volume(volume));
        }
        if !s.mute_key
            && let Some(muted) = s.muted
        {
            change.set(|u| u.muted(muted));
        }
    }
    if !off && dirty.any(METADATA_GROUPS) {
        change.set(|u| metadata(s, u));
    } else if !off && dirty.any(APP_GROUPS) && title(s).is_none() {
        // The title shows the name of the app.
        change.set(|u| u.title(shown_title(s)));
    }
    // With PLAYBACK, so a resume sends a new timestamp.
    if !off && dirty.any(POSITION_GROUPS) {
        let (seconds, at) = position_pair(s, now);
        // Without a time, the position pre-filter of the link uses the time of now.
        let at = at.and_then(cocoa_timestamp);
        change.position = Some(Position { seconds, at });
        // Not for a position change only: the duration stays the same.
        if dirty.any(Dirty::DURATION | Dirty::PLAYBACK | Dirty::POWER | Dirty::CONNECTION) {
            // `as` gives 0 for a negative length and `u32::MAX` for a longer one.
            change.duration = Some(s.duration.map_or(0, |d| d.round() as u32));
        }
    }
    if !off && dirty.any(IMAGE_GROUPS) {
        // A URL of the Apple TV goes out as it is. The library sends the URL of an image in its
        // artwork store.
        match s.image() {
            Some(ShownArtwork::Url(url)) => change.set(|u| u.image_url(url)),
            Some(ShownArtwork::Image(image)) => change.set(|u| u.artwork(image)),
            None => change.set(|u| u.image_url("")),
        }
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

/// The groups of the title, artist, album and media type.
const METADATA_GROUPS: Dirty = Dirty::METADATA.or(Dirty::POWER).or(Dirty::CONNECTION);

/// The groups of the app name that the title shows without a media title, see [`shown_title`].
/// Used only when no group of [`METADATA_GROUPS`] changed.
const APP_GROUPS: Dirty = Dirty::APP.or(Dirty::APPS);

/// The groups of the position and the length.
const POSITION_GROUPS: Dirty = Dirty::POSITION
    .or(Dirty::DURATION)
    .or(Dirty::PLAYBACK)
    .or(Dirty::POWER)
    .or(Dirty::CONNECTION);

/// The groups of the image.
const ARTWORK_GROUPS: Dirty = Dirty::ARTWORK.or(Dirty::POWER).or(Dirty::CONNECTION);

/// The groups that send the image. With APP: an item without an image shows the icon of its
/// app.
pub(crate) const IMAGE_GROUPS: Dirty = ARTWORK_GROUPS.or(Dirty::APP);

/// The groups of the attributes that describe the media.
const MEDIA_GROUPS: Dirty = METADATA_GROUPS.or(POSITION_GROUPS).or(ARTWORK_GROUPS);

/// A missing text is sent empty: the library cannot clear a single text attribute. The title
/// is [`shown_title`].
fn metadata(s: &Snapshot, update: lib::MediaPlayerUpdate) -> lib::MediaPlayerUpdate {
    // TV shows have the series name as artist.
    let artist = if s.artist.is_some() {
        &s.artist
    } else {
        &s.series_name
    };
    update
        .title(shown_title(s))
        .artist(artist.as_deref().unwrap_or(""))
        .album(s.album.as_deref().unwrap_or(""))
        .media_type(media_type(s).map_or("", media::MediaType::as_str))
}

/// Position in whole seconds, rounded down, at `now` (MRP time), and the MRP time at which the
/// Apple TV was at that position. The Remote keeps counting from this pair while playing with a
/// length (`media_duration` above 0). Calls with the same snapshot give the same pair while the
/// position stays in the same whole second.
///
/// A timestamp after `now` counts as `now`, as in [`ratv::mrp::position`].
///
/// - Rate above 0, with a timestamp: the time at which the position reached the whole second, at
///   most `now`. At a duration, the time at which it reached the duration in whole seconds.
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

/// The time of `at` (MRP time) in whole microseconds, or `None` if it is not finite or out of
/// range.
fn cocoa_timestamp(at: f64) -> Option<jiff::Timestamp> {
    let time = jiff::Timestamp::try_from(ratv::mrp::system_time(at)?).ok()?;
    jiff::Timestamp::from_microsecond(time.as_microsecond()).ok()
}

/// `update` with the position `seconds` at the time `at`. A time that the system clock cannot
/// hold is left out; the library then adds the time of now only if the position or the state
/// changed. This does not happen on Unix.
pub fn with_position(
    update: lib::MediaPlayerUpdate,
    seconds: u32,
    at: jiff::Timestamp,
) -> lib::MediaPlayerUpdate {
    match std::time::SystemTime::try_from(at) {
        Ok(at) => update.position_at(seconds, at),
        Err(_) => update.position(seconds),
    }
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

/// Media title. For a TV episode it is the episode title, and the show is the artist. An empty
/// text counts as no title.
fn title(s: &Snapshot) -> Option<&str> {
    fn text(t: Option<&str>) -> Option<&str> {
        t.filter(|t| !t.is_empty())
    }
    text(s.subtitle.as_deref())
        .filter(|_| s.episode.is_some())
        .or_else(|| text(s.title.as_deref()))
}

/// The title on the Remote: the media title, else the name of the app as in [`current_app`].
/// Empty without both.
fn shown_title(s: &Snapshot) -> Cow<'_, str> {
    title(s)
        .map(Cow::Borrowed)
        .or_else(|| current_app(s))
        .unwrap_or_default()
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

fn media_type(s: &Snapshot) -> Option<media::MediaType> {
    match s.media_type? {
        MediaType::Audio => Some(match s.media_sub_type {
            Some(MediaSubType::Podcast) => media::MediaType::Podcast,
            _ => media::MediaType::Music,
        }),
        MediaType::Video if s.series_name.is_some() || s.episode.is_some() => {
            Some(media::MediaType::TvShow)
        }
        MediaType::Video => Some(media::MediaType::Video),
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
    /// Press a key and keep it down. The run of the action releases the key at its end, see
    /// [`HoldKind::Key`](crate::entities::remote::HoldKind::Key).
    KeyDown(Key),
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
    ToggleCaptions,
    NextChapter,
    PreviousChapter,
    Like,
    Dislike,
    Select(SelectKind, SelectOp),
    /// Forget the images seen before for items. The device actor runs it when the command
    /// comes; no command is sent to the Apple TV.
    ClearImageCache,
}

impl Action {
    /// Returns `true` for actions that need the Apple TV to be on.
    pub const fn needs_power(&self) -> bool {
        !matches!(
            self,
            Self::On | Self::Off | Self::Toggle | Self::ClearImageCache
        )
    }

    /// Returns `true` for playback actions that end an active fast forward or rewind.
    pub const fn ends_seek(&self) -> bool {
        matches!(
            self,
            Self::PlayPause
                | Self::PlayPauseKey
                | Self::KeyDown(Key::PlayPause)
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

/// The command id of a release. The library refuses it as a media player command.
const STOP_SEND: &str = "stop_send";

/// The command ids of the remote entity. As names of a media player command, the Apple TV has
/// no command for them.
const REMOTE_COMMANDS: [&str; 3] = [STOP_SEND, "send_cmd", "send_cmd_sequence"];

/// The command ids of the Integration API that need a parameter and that the Apple TV has no
/// command for. The library refuses them as names, because a name has no parameter.
const NO_COMMAND_WITH_PARAMETER: [&str; 3] = ["join", "set_group", "group_volume"];

/// Longest command name that is made lowercase. All media player command ids fit.
const MAX_COMMAND_LEN: usize = 32;

/// Map the name of a media player command without parameters to an action: a simple command,
/// or a command id of the Integration API in any case. The library parses the command id, then
/// [`parse`] maps it, so both entities share one mapping. A command that needs a parameter is a
/// bad request (400) with the text of the library, an unknown name is not supported (501). A
/// command id that the Apple TV has no command for is a [`Refusal::NoCommand`], also one that
/// needs a parameter, and so are the names `stop_send`, `send_cmd` and `send_cmd_sequence`. The
/// remote entity sends its commands by name.
pub fn named(name: &str) -> Result<Action, Refusal> {
    if let Ok(simple) = SimpleCommand::from_str(name) {
        return Ok(simple_command(simple));
    }
    // Lowercase on the stack: the library matches command ids case sensitive. A longer name is
    // not a known command.
    let mut buf = [0u8; MAX_COMMAND_LEN];
    let cmd_id = buf.get_mut(..name.len()).map_or(name, |lower| {
        lower.copy_from_slice(name.as_bytes());
        lower.make_ascii_lowercase();
        // Only ASCII letters changed, so the bytes are still UTF-8.
        std::str::from_utf8(lower).unwrap_or(name)
    });
    // The engine of the library answers `stop_send`, only for a player with press-and-hold.
    // `send_cmd` and `send_cmd_sequence` are commands of the remote entity. As names, the Apple
    // TV has no command for them. The library refuses the names of
    // `NO_COMMAND_WITH_PARAMETER` for their missing parameter.
    let mut no_command = REMOTE_COMMANDS.iter().chain(&NO_COMMAND_WITH_PARAMETER);
    if let Some(&id) = no_command.find(|&&id| id == cmd_id) {
        return Err(Refusal::NoCommand(id));
    }
    match lib::MediaPlayerCommand::from_name(cmd_id, serde_json::Map::new()) {
        Ok(cmd) => match parse(cmd) {
            Ok((_, action)) => Ok(action),
            Err((_, e)) => Err(e),
        },
        // A command without its parameter.
        Err(lib::CommandError::BadRequest(text)) => Err(ServiceError::BadRequest(text).into()),
        Err(lib::CommandError::NotImplemented(_)) => Err(unknown(cmd_id.to_owned()).1),
        Err(e) => Err(ServiceError::BadRequest(e.to_string()).into()),
    }
}

/// Map a hold or a release of the library to its name for the log and its [`PressAndHold`].
/// Another command is given back in `Err`: [`parse`] maps it.
///
/// The held command is mapped with [`parse`], with the same name and the same refusal as its
/// tap. The release does not use its command: the device actor knows what runs.
pub fn parse_held(
    cmd: lib::MediaPlayerCommand,
) -> Result<Parsed<PressAndHold>, lib::MediaPlayerCommand> {
    use lib::MediaPlayerCommand as C;
    match cmd {
        C::Hold { command, .. } => {
            Ok(parse(*command).map(|(name, action)| (name, PressAndHold::Hold(action))))
        }
        C::Release { .. } => Ok(Ok((STOP_SEND, PressAndHold::Release))),
        cmd => Err(cmd),
    }
}

/// Map a media player command of the library to its name for the log and its action. The
/// library has checked the parameters.
///
/// The name is the command id, or the name of a simple command. A simple command that this
/// driver does not have is refused with its text from the Remote as the name (501). A command id
/// that the Apple TV has no command for, and a repeat mode that this driver does not know, is a
/// [`Refusal::NoCommand`]. A hold and its release are not supported here (501): [`parse_held`]
/// maps them for an entity with press-and-hold.
pub(super) fn parse(cmd: lib::MediaPlayerCommand) -> Parsed<Action> {
    use lib::MediaPlayerCommand as C;
    let cmd = match cmd {
        C::Simple(name) => {
            return SimpleCommand::from_str(&name).map_or_else(
                |_| Err(unknown(name)),
                |simple| Ok((simple.into(), simple_command(simple))),
            );
        }
        cmd => cmd,
    };
    let name = match cmd.name() {
        Cow::Borrowed(id) => id,
        // Only a simple command, also a held one, has a name that is not a command id.
        Cow::Owned(name) => return Err(unknown(name)),
    };
    let action = match cmd {
        // The library sends a hold and its release only to a player with press-and-hold, and its
        // handler maps them with `parse_held`.
        C::Hold { .. } | C::Release { .. } => return Err(not_supported(name)),
        C::On => Some(Action::On),
        C::Off => Some(Action::Off),
        C::Toggle => Some(Action::Toggle),
        C::PlayPause => Some(Action::PlayPause),
        C::Stop => Some(Action::Stop),
        C::Previous => Some(Action::Previous),
        C::Next => Some(Action::Next),
        C::FastForward => Some(Action::FastForwardBegin),
        C::Rewind => Some(Action::RewindBegin),
        C::Seek { position, .. } => Some(Action::Seek(f64::from(position))),
        C::Volume(volume) => Some(Action::Volume(volume)),
        C::VolumeUp => Some(Action::VolumeUp),
        C::VolumeDown => Some(Action::VolumeDown),
        C::MuteToggle => Some(Action::MuteToggle),
        C::Mute => Some(Action::Mute(true)),
        C::Unmute => Some(Action::Mute(false)),
        C::Repeat(mode) => {
            let mode = match mode {
                lib::RepeatMode::Off => RepeatMode::Off,
                lib::RepeatMode::All => RepeatMode::All,
                lib::RepeatMode::One => RepeatMode::One,
                _ => return Err((Cow::Borrowed(name), Refusal::NoCommand("this repeat mode"))),
            };
            Some(Action::Repeat(mode))
        }
        C::Shuffle(on) => {
            let mode = if on {
                ShuffleMode::Songs
            } else {
                ShuffleMode::Off
            };
            Some(Action::Shuffle(mode))
        }
        C::ChannelUp => Some(Action::Press(Key::PageUp)),
        C::ChannelDown => Some(Action::Press(Key::PageDown)),
        C::CursorUp => Some(Action::Press(Key::Up)),
        C::CursorDown => Some(Action::Press(Key::Down)),
        C::CursorLeft => Some(Action::Press(Key::Left)),
        C::CursorRight => Some(Action::Press(Key::Right)),
        C::CursorEnter => Some(Action::Press(Key::Select)),
        C::Home => Some(Action::Press(Key::Home)),
        // The Menu key opens Control Center.
        C::Menu => Some(Action::ControlCenter),
        C::ContextMenu => Some(Action::ContextMenu),
        C::Guide => Some(Action::Press(Key::Guide)),
        C::Back => Some(Action::Press(Key::Menu)),
        C::SelectSource(source) => Some(Action::SelectSource(source)),
        C::SelectSoundMode(mode) => Some(Action::SelectSoundMode(mode)),
        C::AudioTrack => Some(Action::CycleAudioTrack),
        C::Subtitle => Some(Action::CycleSubtitle),
        C::PlayMedia { media_id, .. } => Some(Action::PlayMedia(media_id)),
        // The digits, the color keys, `info`, `record`, `my_recordings`, `live`, `eject`,
        // `open_close`, `settings`, `clear_playlist`, the speaker group commands,
        // `transfer_playback`, and a command that this driver does not know.
        _ => None,
    };
    action
        .map(|action| (name, action))
        .ok_or_else(|| no_command(name))
}

/// The log name and the error of a simple command that this driver does not have (501). `name`
/// is its text from the Remote.
fn unknown(name: String) -> (Cow<'static, str>, Refusal) {
    let text = format!("Unknown command: {}", RemoteText(&name));
    (Cow::Owned(name), ServiceError::NotSupported(text).into())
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
        SimpleCommand::CaptionsToggle => Action::ToggleCaptions,
        SimpleCommand::ClearImageCache => Action::ClearImageCache,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::state::Cover;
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
    fn position_time_is_mrp_time() {
        let at = cocoa_timestamp(0.5).expect("time");
        assert_eq!(Some(at), "2001-01-01T00:00:00.5Z".parse().ok());
        // A time before 2001.
        let before = cocoa_timestamp(-0.5).expect("time");
        assert_eq!(Some(before), "2000-12-31T23:59:59.5Z".parse().ok());
        for at in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 1e300, -1e300] {
            assert_eq!(None, cocoa_timestamp(at), "{at}");
        }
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

    /// An empty text counts as no title.
    #[test]
    fn empty_texts_are_no_title() {
        let mut s = Snapshot {
            title: Some(String::new()),
            subtitle: Some(String::new()),
            episode: Some(1),
            ..Snapshot::default()
        };
        assert_eq!(None, title(&s));
        s.title = Some("Slow Horses".into());
        assert_eq!(Some("Slow Horses"), title(&s));
    }

    /// Without a media title, the title is the name of the app, as in the source. Each path that
    /// sends the title uses it: all groups, the metadata, the end of an item and a change of the
    /// app or of the app list. A media title is not sent again for a change of the app.
    #[test]
    fn title_falls_back_to_the_app_name() {
        let app = |id: &str, name: &str| crate::device::state::AppInfo {
            bundle_id: id.into(),
            name: name.into(),
        };
        let shown = |s: &Snapshot, dirty| wire(s, dirty, 0.0).get("media_title").cloned();
        let mut s = Snapshot {
            connected: true,
            power: Power::On,
            apps: vec![app("music", "Music"), app("nrk", "NRK TV")],
            ..Snapshot::default()
        };
        // No app and no media title: empty.
        assert_eq!(Some(json!("")), shown(&s, Dirty::ALL));

        let mut np = ratv::mrp::NowPlaying::default();
        np.app = Some("music".into());
        np.app_name = Some("Music".into());
        np.title = Some("Song".into());
        np.state = Some(PlaybackState::Playing);
        let dirty = s.update_now_playing(&np);
        assert_eq!(Some(json!("Song")), shown(&s, dirty));
        assert_eq!(Some(json!("Song")), shown(&s, Dirty::ALL));
        // A media title is not sent for a change of the app or of the list.
        assert_eq!(None, shown(&s, Dirty::APP | Dirty::APPS));

        // The item ends, the app stays.
        np.title = None;
        np.state = None;
        let dirty = s.update_now_playing(&np);
        assert!(!dirty.any(Dirty::APP));
        assert_eq!(Some(json!("Music")), shown(&s, dirty));
        assert_eq!(Some(json!("Music")), shown(&s, Dirty::ALL));

        // Another app without a media title.
        np.app = Some("nrk".into());
        np.app_name = Some("NRK TV".into());
        let dirty = s.update_now_playing(&np);
        assert!(dirty.any(Dirty::APP) && !dirty.any(Dirty::METADATA));
        assert_eq!(Some(json!("NRK TV")), shown(&s, dirty));

        // An app with the same name comes first: the title has the unique name of the source.
        let dirty = s.set_apps(vec![
            app("a.nrk", "NRK TV"),
            app("music", "Music"),
            app("nrk", "NRK TV"),
        ]);
        let attrs = wire(&s, dirty, 0.0);
        assert_eq!(Some(&json!("NRK TV (2)")), attrs.get("media_title"));
        assert_eq!(attrs.get("source"), attrs.get("media_title"));

        // A launched app shows until another app plays.
        s.launched_app = Some("music".into());
        assert_eq!(Some(json!("Music")), shown(&s, Dirty::APP));

        // Off: the title is cleared and not sent for a change of the app.
        s.power = Power::Off;
        assert_eq!(None, shown(&s, Dirty::APP | Dirty::APPS));
        assert_eq!(Some(Value::Null), shown(&s, Dirty::ALL));
    }

    /// Companion data with a new app and no title: the title is the name in the app list.
    #[test]
    fn companion_app_change_shows_the_listed_name() {
        let mut s = Snapshot {
            connected: true,
            power: Power::On,
            apps: vec![crate::device::state::AppInfo {
                bundle_id: "nrk".into(),
                name: "NRK TV".into(),
            }],
            ..Snapshot::default()
        };
        let mut np = ratv::mrp::NowPlaying::default();
        np.app = Some("nrk".into());
        np.state = Some(PlaybackState::Paused);
        let dirty = s.update_companion_now_playing(&np);
        assert!(dirty.any(Dirty::APP));
        assert_eq!(None, s.app_name);
        let attrs = wire(&s, dirty, 0.0);
        assert_eq!(Some(&json!("NRK TV")), attrs.get("media_title"));
    }

    /// The Home Screen clear removes the app: the title is empty.
    #[test]
    fn home_clear_gives_an_empty_title() {
        let mut s = Snapshot {
            connected: true,
            power: Power::On,
            ..Snapshot::default()
        };
        let mut np = ratv::mrp::NowPlaying::default();
        np.app = Some("music".into());
        np.app_name = Some("Music".into());
        s.update_now_playing(&np);
        assert_eq!("Music", shown_title(&s));
        let dirty = s.update_now_playing(&ratv::mrp::NowPlaying::default());
        let attrs = wire(&s, dirty, 0.0);
        assert_eq!(Some(&json!("")), attrs.get("media_title"));
        assert_eq!(Some(&json!("")), attrs.get("source"));
    }

    /// The command of the library for `cmd_id` and `params`, as the library parses it.
    fn library(cmd_id: &str, params: Value) -> Result<lib::MediaPlayerCommand, lib::CommandError> {
        use lib::EntityKind as _;
        lib::MediaPlayer::parse_command(cmd_id, params.as_object().cloned().unwrap_or_default())
    }

    /// The action of a command that the library takes.
    fn typed(cmd_id: &str, params: Value) -> Result<Action, Refusal> {
        parse(library(cmd_id, params).expect("the library takes the command"))
            .map(|(_, action)| action)
            .map_err(|(_, e)| e)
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
            "group_members": ["media_player.other"],
        })
    }

    #[test]
    fn map_commands_with_params() {
        assert_eq!(
            Ok(Action::Volume(42)),
            typed("volume", json!({ "volume": 42 }))
        );
        assert_eq!(
            Ok(Action::Seek(61.0)),
            typed("seek", json!({ "media_position": 61 }))
        );
        assert_eq!(
            Ok(Action::Seek(0.0)),
            typed("seek", json!({ "media_position": 0 }))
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
            Err(ServiceError::NotSupported("Unknown command: \"foo\"".into()).into()),
            typed("foo", json!({}))
        );
    }

    /// A command id of the Integration API that the Apple TV has no command for is refused as
    /// such, with the command id as the log name.
    #[test]
    fn commands_without_an_apple_tv_command() {
        for name in NO_COMMAND {
            let cmd = library(name, all_params()).expect("the library takes the command");
            assert_eq!(Err(no_command(name)), parse(cmd), "{name}");
        }
        // `unjoin` without players is a command of its own in the library.
        let unjoin = library("unjoin", json!({})).expect("the library takes the command");
        assert_eq!(Err(no_command("unjoin")), parse(unjoin));
        // The library gives the digits 0 to 9 only, and names a digit above 9 `digit_9`.
        assert_eq!(
            Err(no_command("digit_9")),
            parse(lib::MediaPlayerCommand::Digit(10))
        );
        assert_eq!(
            "The Apple TV has no command for eject",
            Refusal::NoCommand("eject").to_string()
        );
    }

    /// A command id of the Integration API has no Apple TV command if and only if it is in
    /// [`NO_COMMAND`]. Each other one has an action. `stop_send` is not a command that [`parse`]
    /// gets: as a name it has no Apple TV command, see `named_commands`.
    #[test]
    fn only_the_listed_commands_have_no_apple_tv_command() {
        for name in lib::MediaPlayerCommand::NAMES {
            // The library refuses `stop_send` here, see `command_names_are_the_command_ids`.
            if *name == "stop_send" {
                continue;
            }
            let cmd = library(name, all_params()).expect("the library takes the command");
            if NO_COMMAND.contains(name) {
                assert_eq!(Err(no_command(name)), parse(cmd), "{name}");
            } else {
                assert!(parse(cmd).is_ok(), "{name}");
            }
        }
        for name in NO_COMMAND {
            assert!(lib::MediaPlayerCommand::NAMES.contains(&name), "{name}");
        }
    }

    /// The command ids of the Integration API that the Apple TV has no command for.
    const NO_COMMAND: [&str; 32] = [
        "digit_0",
        "digit_1",
        "digit_2",
        "digit_3",
        "digit_4",
        "digit_5",
        "digit_6",
        "digit_7",
        "digit_8",
        "digit_9",
        "function_red",
        "function_green",
        "function_yellow",
        "function_blue",
        "info",
        "record",
        "my_recordings",
        "live",
        "eject",
        "open_close",
        "settings",
        "clear_playlist",
        "join",
        "unjoin",
        "set_group",
        "group_volume",
        "group_volume_up",
        "group_volume_down",
        "group_mute",
        "group_unmute",
        "group_mute_toggle",
        "transfer_playback",
    ];

    /// The name of each command of the library is its command id, or the name of the simple
    /// command. A refused name that is text from the Remote is owned, a command id is not.
    #[test]
    fn command_names_are_the_command_ids() {
        use strum::VariantArray;
        for name in lib::MediaPlayerCommand::NAMES {
            // The library refuses `stop_send` here. Its engine answers it, only for a player
            // with press-and-hold.
            if *name == "stop_send" {
                assert!(matches!(
                    library(name, all_params()),
                    Err(lib::CommandError::NotImplemented(_))
                ));
                continue;
            }
            let cmd = library(name, all_params()).expect("the library takes the command");
            match parse(cmd) {
                Ok((cmd_name, _)) => assert_eq!(*name, cmd_name),
                Err((cmd_name, _)) => {
                    assert!(
                        matches!(cmd_name, Cow::Borrowed(id) if id == *name),
                        "{name}"
                    );
                }
            }
        }
        for simple in SimpleCommand::VARIANTS {
            let cmd = library(simple.as_ref(), json!({})).expect("a simple command");
            assert_eq!(simple.as_ref(), parse(cmd).expect("a simple command").0);
        }
        let unknown = library("NOT_OURS", json!({})).expect("a simple command");
        let (name, error) = parse(unknown).expect_err("not a command of this driver");
        assert!(
            matches!(&name, Cow::Owned(text) if text == "NOT_OURS"),
            "{name}"
        );
        assert_eq!(
            Refusal::Error(ServiceError::NotSupported(
                r#"Unknown command: "NOT_OURS""#.into()
            )),
            error
        );
    }

    /// The entity has the press-and-hold feature only when it is asked for, as the last feature,
    /// after `unmute`. The rest of the definition is the same.
    #[test]
    fn press_and_hold_feature_follows_the_switch() {
        let cfg = crate::config_store::tests::device();
        let all = MediaFeatures::ALL.with_search(true);
        let mut off = entity(&cfg, false, all).definition();
        let mut on = entity(&cfg, true, all).definition();
        let mut features = off["features"].as_array().cloned().expect("features");
        assert_eq!(FEATURES.len(), features.len());
        assert_eq!(Some(&json!("unmute")), features.last());
        features.push(json!("press_and_hold"));
        assert_eq!(Value::from(features), on["features"]);
        off["features"].take();
        on["features"].take();
        assert_eq!(off, on);
    }

    /// The volume features off, the other switches on.
    const NO_VOLUME: MediaFeatures = MediaFeatures {
        slider: false,
        keys: false,
        mute: false,
        ..MediaFeatures::ALL
    };

    /// The feature names in the definition of the media player.
    fn feature_names(press_and_hold: bool, features: MediaFeatures) -> Vec<Value> {
        let cfg = crate::config_store::tests::device();
        let definition = entity(&cfg, press_and_hold, features).definition();
        definition["features"]
            .as_array()
            .cloned()
            .expect("features")
    }

    /// Each switch removes exactly its features, and the order stays. With press-and-hold on,
    /// `press_and_hold` stays the last feature, also without the volume features.
    #[test]
    fn features_filter_the_list_in_order() {
        let all = feature_names(false, MediaFeatures::ALL.with_search(true));
        assert_eq!(FEATURES.len(), all.len());
        let without = |names: &[&str]| -> Vec<Value> {
            all.iter()
                .filter(|f| !names.iter().any(|n| *f == n))
                .cloned()
                .collect()
        };
        let one_off = |f: fn(&mut MediaFeatures)| {
            let mut features = MediaFeatures::ALL.with_search(true);
            f(&mut features);
            features
        };
        for (features, removed) in [
            (one_off(|f| f.slider = false), &["volume"][..]),
            (
                one_off(|f| f.keys = false),
                &["volume_up_down", "mute_toggle"],
            ),
            (one_off(|f| f.mute = false), &["mute", "unmute"]),
            (one_off(|f| f.shuffle = false), &["shuffle"]),
            (one_off(|f| f.repeat = false), &["repeat"]),
            (
                one_off(|f| f.search = false),
                &["search_media", "search_media_classes"],
            ),
        ] {
            let names = feature_names(false, features);
            assert_eq!(all.len() - removed.len(), names.len(), "{features:?}");
            assert_eq!(without(removed), names, "{features:?}");
        }

        let volume = ["volume", "volume_up_down", "mute_toggle", "mute", "unmute"];
        let mut expected = without(&volume);
        expected.push(json!("press_and_hold"));
        assert_eq!(expected, feature_names(true, NO_VOLUME.with_search(true)));
    }

    /// Without a developer token the media player has 35 features, with one 37, and
    /// press-and-hold adds one more as the last feature.
    #[test]
    fn feature_counts_with_and_without_a_token() {
        for (search, count) in [(false, 35), (true, 37)] {
            let features = MediaFeatures::ALL.with_search(search);
            let names = feature_names(false, features);
            assert_eq!(count, names.len(), "{search}");
            assert_eq!(Some(&json!("unmute")), names.last(), "{search}");
            let held = feature_names(true, features);
            assert_eq!(count + 1, held.len(), "{search}");
            assert_eq!(Some(&json!("press_and_hold")), held.last(), "{search}");
        }
        assert_eq!(FEATURES.len(), 37);
    }

    /// The search features come right after `browse_media`.
    #[test]
    fn search_features_follow_browse_media() {
        let names = feature_names(false, MediaFeatures::ALL.with_search(true));
        let browse = names
            .iter()
            .position(|f| f == "browse_media")
            .expect("browse_media");
        assert_eq!(
            [json!("search_media"), json!("search_media_classes")],
            names[browse + 1..browse + 3]
        );
    }

    /// `next` keeps the search features: they do not depend on the Apple TV.
    #[test]
    fn next_keeps_the_search_features() {
        for search in [false, true] {
            let features = MediaFeatures::ALL.with_search(search);
            let next = features.next(&volume(Some(false), None));
            assert_eq!(search, next.search);
        }
    }

    /// A snapshot with this volume control and these capabilities.
    fn volume(available: Option<bool>, capabilities: Option<VolumeCapabilities>) -> Snapshot {
        Snapshot {
            volume_available: available,
            volume_capabilities: capabilities,
            ..Snapshot::default()
        }
    }

    /// The rows of ADR 0035: no volume control, HDMI-CEC without a level, and a level that can be
    /// set. `mute` and `unmute` follow `MUTE`, the slider follows `ABSOLUTE`. The result does not
    /// depend on the features before.
    #[test]
    fn volume_features_follow_the_volume_control() {
        use VolumeCapabilities as C;
        let features = |slider, keys, mute| MediaFeatures {
            slider,
            keys,
            mute,
            ..MediaFeatures::ALL
        };
        for (available, capabilities, expected) in [
            (false, Some(C::ABSOLUTE | C::MUTE), NO_VOLUME),
            (false, None, NO_VOLUME),
            (true, Some(C::RELATIVE), features(false, true, false)),
            (true, Some(C(0)), features(false, true, false)),
            (true, Some(C::ABSOLUTE | C::MUTE), MediaFeatures::ALL),
            (
                true,
                Some(C::RELATIVE | C::MUTE),
                features(false, true, true),
            ),
            (true, Some(C::ABSOLUTE), features(true, true, false)),
        ] {
            let s = volume(Some(available), capabilities);
            for before in [MediaFeatures::ALL, NO_VOLUME] {
                assert_eq!(
                    expected,
                    before.next(&s),
                    "{available} {capabilities:?} {before:?}"
                );
            }
        }
    }

    /// An unknown volume control keeps the three volume switches, and unknown capabilities keep
    /// the slider and the mute switch.
    #[test]
    fn unknown_volume_values_keep_the_features() {
        use VolumeCapabilities as C;
        for before in [MediaFeatures::ALL, NO_VOLUME] {
            for capabilities in [None, Some(C::RELATIVE), Some(C::ABSOLUTE | C::MUTE)] {
                let s = volume(None, capabilities);
                assert_eq!(before, before.next(&s), "{before:?} {capabilities:?}");
            }
            let after = before.next(&volume(Some(true), None));
            assert_eq!(
                MediaFeatures {
                    keys: true,
                    ..before
                },
                after,
                "{before:?}"
            );
        }
    }

    /// A snapshot of an item whose app lists `commands`.
    fn playing(commands: &[Command]) -> Snapshot {
        Snapshot {
            state: Some(PlaybackState::Playing),
            title: Some("Item".into()),
            commands: commands.to_vec(),
            ..Snapshot::default()
        }
    }

    const STATION: &[Command] = &[Command::Play, Command::Pause, Command::NextTrack];
    const ALBUM: &[Command] = &[
        Command::Play,
        Command::Pause,
        Command::NextTrack,
        Command::ChangeShuffleMode,
        Command::ChangeRepeatMode,
    ];

    /// `shuffle` follows `ChangeShuffleMode` and `repeat` follows `ChangeRepeatMode`, each on its
    /// own. The advance commands do not count.
    #[test]
    fn shuffle_and_repeat_follow_the_commands() {
        let features = |shuffle, repeat| MediaFeatures {
            shuffle,
            repeat,
            ..MediaFeatures::ALL
        };
        for (commands, expected) in [
            (STATION, features(false, false)),
            (ALBUM, features(true, true)),
            (
                &[Command::AdvanceShuffleMode, Command::AdvanceRepeatMode][..],
                features(false, false),
            ),
            (&[Command::ChangeShuffleMode], features(true, false)),
            (&[Command::ChangeRepeatMode], features(false, true)),
        ] {
            let s = playing(commands);
            for before in [features(true, true), features(false, false)] {
                assert_eq!(expected, before.next(&s), "{commands:?} {before:?}");
            }
        }
    }

    /// An empty command list keeps `shuffle` and `repeat`, after a station and after an album,
    /// with and without a playing item.
    #[test]
    fn an_empty_command_list_keeps_shuffle_and_repeat() {
        for item in [STATION, ALBUM] {
            let before = MediaFeatures::ALL.next(&playing(item));
            for s in [playing(&[]), Snapshot::default()] {
                assert_eq!(before, before.next(&s), "{item:?} {:?}", s.state);
            }
        }
    }

    /// The feature check runs at each update of the actor. It allocates nothing.
    #[test]
    fn alloc_features_next() {
        let mut s = playing(ALBUM);
        s.volume_available = Some(true);
        s.volume_capabilities = Some(VolumeCapabilities::RELATIVE);
        let (features, allocs) = crate::util::alloc_count::measure(|| MediaFeatures::ALL.next(&s));
        assert_eq!(
            MediaFeatures {
                slider: false,
                mute: false,
                ..MediaFeatures::ALL
            },
            features
        );
        assert_eq!(0, allocs.blocks, "{allocs:?}");
    }

    /// The hold or the release of `name`, as the library gives it to the handler.
    fn held(name: &str, release: Option<lib::ReleaseReason>) -> lib::MediaPlayerCommand {
        lib::MediaPlayer::held(name.into(), release).expect("a held command")
    }

    /// A hold maps to the name and the action of its tap: a key, a seek, a volume step, a skip
    /// and a command that runs once. A release maps to a release, for each reason and command.
    #[test]
    fn parse_held_maps_hold_and_release() {
        for (name, action) in [
            ("cursor_down", Action::Press(Key::Down)),
            ("PLAY_PAUSE_KEY", Action::PlayPauseKey),
            ("fast_forward", Action::FastForwardBegin),
            ("REWIND_BEGIN", Action::RewindBegin),
            ("volume_up", Action::VolumeUp),
            ("SKIP_FORWARD", Action::Skip(true)),
            ("next", Action::Next),
        ] {
            assert_eq!(
                Ok(Ok((name, PressAndHold::Hold(action)))),
                parse_held(held(name, None)),
                "{name}"
            );
        }
        for (name, reason) in [
            ("cursor_down", lib::ReleaseReason::Released),
            ("NOT_OURS", lib::ReleaseReason::Replaced),
            ("info", lib::ReleaseReason::KeepAliveTimeout),
        ] {
            assert_eq!(
                Ok(Ok(("stop_send", PressAndHold::Release))),
                parse_held(held(name, Some(reason))),
                "{name}"
            );
        }
    }

    /// A held command is refused as its tap: a simple command that this driver does not have
    /// with 501, a command without an Apple TV command as a [`Refusal::NoCommand`].
    #[test]
    fn parse_held_refuses_a_hold_as_its_tap() {
        for name in ["NOT_OURS", "info", "digit_1"] {
            let tap = parse(library(name, json!({})).expect("a command"));
            let hold = parse_held(held(name, None)).expect("a hold");
            assert_eq!(
                tap.map(|(name, action)| (name, PressAndHold::Hold(action))),
                hold,
                "{name}"
            );
        }
        assert_eq!(
            Ok(Err((
                Cow::Owned("NOT_OURS".to_owned()),
                Refusal::Error(ServiceError::NotSupported(
                    r#"Unknown command: "NOT_OURS""#.into()
                ))
            ))),
            parse_held(held("NOT_OURS", None))
        );
        assert_eq!(Ok(Err(no_command("info"))), parse_held(held("info", None)));
    }

    /// A command that is not a hold or a release is given back.
    #[test]
    fn parse_held_gives_other_commands_back() {
        for (cmd_id, params) in [
            ("play_pause", json!({})),
            ("on", json!({})),
            ("NOT_OURS", json!({})),
            ("seek", json!({ "media_position": 5 })),
        ] {
            let cmd = library(cmd_id, params).expect("a command");
            assert_eq!(Err(cmd.clone()), parse_held(cmd), "{cmd_id}");
        }
    }

    /// Plain [`parse`] does not support a held command and its release: the handler of an
    /// entity with press-and-hold maps them with [`parse_held`]. The text is `Unknown command: `
    /// and the name.
    #[test]
    fn held_commands_are_not_supported() {
        let held = |name: &str, release| parse(held(name, release));
        assert_eq!(Err(not_supported("cursor_up")), held("cursor_up", None));
        assert_eq!(
            Err(not_supported("stop_send")),
            held("cursor_up", Some(lib::ReleaseReason::Released))
        );
        assert_eq!(
            Refusal::Error(ServiceError::NotSupported(
                "Unknown command: stop_send".into()
            )),
            not_supported("stop_send").1
        );
        assert_eq!(
            Err(Refusal::Error(ServiceError::NotSupported(
                r#"Unknown command: "NOT_OURS""#.into()
            ))),
            held("NOT_OURS", None).map_err(|(_, error)| error)
        );
    }

    /// A command name maps to the same action as the command of the library. A command that
    /// needs a parameter and that the Apple TV has a command for is missing it, an unknown name
    /// is not supported. A command id may come in any case. The names without an Apple TV command
    /// are [`NO_COMMAND`] and `stop_send`.
    #[test]
    fn named_commands() {
        use strum::VariantArray;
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
        assert_eq!(Ok(Action::ToggleCaptions), named("CAPTIONS_TOGGLE"));
        assert_eq!(Ok(Action::ClearImageCache), named("CLEAR_IMAGE_CACHE"));
        assert_eq!(Ok(Action::Press(Key::PageUp)), named("CHANNEL_UP"));
        assert_eq!(Ok(Action::Press(Key::PageDown)), named("CHANNEL_DOWN"));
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
                Err(ServiceError::BadRequest(format!("missing parameter: {name}")).into()),
                named(cmd),
                "{cmd}"
            );
        }
        // The text has the name in lowercase.
        assert_eq!(
            Err(ServiceError::NotSupported("Unknown command: \"top_menu\"".into()).into()),
            named("TOP_MENU")
        );
        // A command id without an Apple TV command, in any case.
        assert_eq!(Err(Refusal::NoCommand("eject")), named("eject"));
        assert_eq!(Err(Refusal::NoCommand("digit_1")), named("DIGIT_1"));
        // Also one that needs a parameter.
        for name in NO_COMMAND_WITH_PARAMETER {
            let upper = name.to_ascii_uppercase();
            assert_eq!(Err(Refusal::NoCommand(name)), named(&upper), "{upper}");
        }
        // The names of the remote entity commands have no Apple TV command, in any case.
        for name in ["stop_send", "send_cmd", "send_cmd_sequence"] {
            assert_eq!(Err(Refusal::NoCommand(name)), named(name), "{name}");
            let upper = name.to_ascii_uppercase();
            assert_eq!(Err(Refusal::NoCommand(name)), named(&upper), "{upper}");
        }
        // Each command without parameters gives the action of the library command. Only the
        // names of `NO_COMMAND` and `stop_send` have no Apple TV command.
        let names = lib::MediaPlayerCommand::NAMES
            .iter()
            .copied()
            .chain(SimpleCommand::VARIANTS.iter().map(AsRef::as_ref));
        for name in names {
            let result = named(name);
            let listed = NO_COMMAND.contains(&name) || name == "stop_send";
            assert_eq!(
                listed,
                matches!(result, Err(Refusal::NoCommand(id)) if id == name),
                "{name}"
            );
            let Ok(action) = result else { continue };
            assert_eq!(Ok(action), typed(name, json!({})), "{name}");
        }
    }

    #[test]
    fn command_names_fit_the_lowercase_buffer() {
        let longest = lib::MediaPlayerCommand::NAMES.iter().map(|n| n.len()).max();
        assert!(longest.is_some_and(|n| n <= MAX_COMMAND_LEN), "{longest:?}");
        assert!(named(&"A".repeat(MAX_COMMAND_LEN + 1)).is_err());
        assert!(named("CURSOR_ÜP").is_err());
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

    /// Unknown volume and mute are left out. With the Mute key rule, mute is left out.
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

        // With the Mute key rule, the value of the Apple TV is left out.
        s.mute_key = true;
        let expected = PlayerChange {
            update: Some(lib::MediaPlayerUpdate::new().volume(50)),
            ..PlayerChange::default()
        };
        assert_eq!(Some(expected), change(&s, Dirty::VOLUME, 0.0));
        let attrs = wire(&s, Dirty::CONNECTION, 0.0);
        assert!(attrs.contains_key("volume") && !attrs.contains_key("muted"));
        s.mute_key = false;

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

    /// While off, each group that describes the media clears the media, without values for
    /// them. Other groups do not clear it.
    #[test]
    fn off_clears_the_media() {
        let s = Snapshot {
            connected: true,
            power: Power::Off,
            title: Some("Song".into()),
            volume_level: Some(0.5),
            ..at_10(1.0)
        };
        for dirty in [
            Dirty::METADATA,
            Dirty::POSITION,
            Dirty::DURATION,
            Dirty::PLAYBACK,
            Dirty::ARTWORK,
            Dirty::POWER,
            Dirty::CONNECTION,
        ] {
            let change = change(&s, dirty, 1000.5).expect("a change");
            assert!(change.clear_media, "{dirty:?}");
            assert_eq!(
                (None, None),
                (change.duration, change.position),
                "{dirty:?}"
            );
            let attrs = lib::MediaPlayer::attributes(change.update.unwrap_or_default());
            assert!(!attrs.keys().any(|k| k.starts_with("media_")), "{attrs:?}");
        }
        let volume = change(&s, Dirty::VOLUME, 1000.5).expect("a change");
        assert!(!volume.clear_media);
        let attrs = wire(&s, Dirty::ALL, 1000.5);
        assert_eq!(Some(&json!("OFF")), attrs.get("state"));
        assert_eq!(Some(&json!(50)), attrs.get("volume"));
        assert_eq!(Some(&Value::Null), attrs.get("media_title"));
    }

    /// While on, a missing text is sent empty.
    #[test]
    fn missing_texts_are_empty_while_on() {
        let s = Snapshot {
            connected: true,
            ..Snapshot::default()
        };
        let expected = lib::MediaPlayerUpdate::new()
            .title("")
            .artist("")
            .album("")
            .media_type("")
            .image_url("");
        let change = change(&s, Dirty::METADATA | Dirty::ARTWORK, 0.0).expect("a change");
        assert!(!change.clear_media);
        assert_eq!(Some(expected), change.update);
    }

    /// The album artist or the composer is `media_artist` only for an item that is not a video
    /// and has no artist and no series name.
    #[test]
    fn artist_is_the_series_name_before_the_album_artist_or_the_composer() {
        let artist = |media_type, series_name: Option<&str>, album_artist, composer| {
            let mut np = ratv::mrp::NowPlaying::default();
            np.title = Some("Title".into());
            np.media_type = Some(media_type);
            np.series_name = series_name.map(Into::into);
            np.album_artist = album_artist;
            np.composer = composer;
            let mut s = Snapshot {
                connected: true,
                ..Snapshot::default()
            };
            s.update_now_playing(&np);
            wire(&s, Dirty::METADATA, 0.0)["media_artist"].clone()
        };
        let text = |t: &str| Some(t.to_owned());
        // A TV episode and a movie with a composer.
        assert_eq!(
            "Show",
            artist(MediaType::Video, Some("Show"), None, text("Writer"))
        );
        assert_eq!("", artist(MediaType::Video, None, None, text("Writer")));
        // Audio with an album artist, with and without a series name.
        assert_eq!(
            "Show",
            artist(MediaType::Audio, Some("Show"), text("Orchestra"), None)
        );
        assert_eq!(
            "Orchestra",
            artist(MediaType::Audio, None, text("Orchestra"), None)
        );
    }

    /// An image of the artwork store is sent as artwork of the library, a URL of the Apple TV as
    /// it is.
    #[tokio::test]
    async fn image_of_the_artwork_store_or_url() {
        let image = crate::test_support::artwork("art").await;
        let mut s = Snapshot {
            connected: true,
            power: Power::On,
            state: Some(PlaybackState::Playing),
            cover: Cover::of(image.clone(), 0),
            ..Snapshot::default()
        };
        let update = |s: &Snapshot| change(s, Dirty::ARTWORK, 0.0).expect("a change").update;
        let expected = lib::MediaPlayerUpdate::new().artwork(&image);
        assert_eq!(Some(expected), update(&s));
        s.cover = Cover::of("https://cdn.example/1.jpg", 0);
        let expected = lib::MediaPlayerUpdate::new().image_url("https://cdn.example/1.jpg");
        assert_eq!(Some(expected), update(&s));
        // The image of another item, then nothing plays.
        for (item, state) in [(1, s.state), (0, None)] {
            s.item_seq = item;
            s.state = state;
            let expected = lib::MediaPlayerUpdate::new().image_url("");
            assert_eq!(Some(expected), update(&s));
        }
        // An item without an image shows the icon of its app.
        let icon = crate::test_support::artwork("icon").await;
        s.state = Some(PlaybackState::Playing);
        s.cover = Cover::default();
        s.app = Some("tv".into());
        let _ = s.set_app_icon(Some(("tv".into(), icon.clone())));
        let expected = lib::MediaPlayerUpdate::new().artwork(&icon);
        assert_eq!(Some(expected), update(&s));
        // A change of the app sends the image too: the icon belongs to the app.
        let app = change(&s, Dirty::APP, 0.0).expect("a change").update;
        let expected = lib::MediaPlayerUpdate::new()
            .title("")
            .artwork(&icon)
            .source("");
        assert_eq!(Some(expected), app);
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

    /// [`PlayerChange::update`] never holds the state, the length or the position, also when
    /// all groups are dirty and all of them have a value: the position pre-filter of the link
    /// reads them from their own fields.
    #[test]
    fn update_has_no_state_length_or_position() {
        let app = crate::device::state::AppInfo {
            bundle_id: "music".into(),
            name: "Music".into(),
        };
        for (connected, power) in [(true, Power::On), (true, Power::Off), (false, Power::On)] {
            let s = Snapshot {
                connected,
                power,
                state: Some(PlaybackState::Playing),
                title: Some("Song".into()),
                artist: Some("Artist".into()),
                album: Some("Album".into()),
                media_type: Some(MediaType::Audio),
                shuffle: Some(ShuffleMode::Songs),
                repeat: Some(RepeatMode::All),
                cover: Cover::of("http://host/artwork", 0),
                volume_level: Some(0.5),
                muted: Some(false),
                apps: vec![app.clone()],
                app: Some("music".into()),
                ..at_10(1.0)
            };
            let change = change(&s, Dirty::ALL, 1000.5).expect("a change");
            assert!(change.state.is_some(), "{connected} {power:?}");
            if power == Power::On {
                assert_eq!(Some(20), change.duration, "{connected}");
                assert!(change.position.is_some(), "{connected}");
            }
            let attrs = lib::MediaPlayer::attributes(change.update.expect("other attributes"));
            assert_eq!(Some(&json!(50)), attrs.get("volume"));
            for name in [
                "state",
                "media_duration",
                "media_position",
                "media_position_updated_at",
            ] {
                assert!(!attrs.contains_key(name), "{name} {connected} {power:?}");
            }
        }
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

    #[allow(
        unused_qualifications,
        reason = "the `#[proptest]` macro writes full paths that the lint finds not needed"
    )]
    mod props {
        use super::super::*;
        use proptest::prelude::*;
        use test_strategy::proptest;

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

        /// Command ids of the Integration API: with and without an Apple TV command, with a
        /// parameter, and ids that the library does not hold.
        const COMMAND_IDS: &[&str] = &[
            "play_pause",
            "cursor_up",
            "next",
            "volume_up",
            "info",
            "seek",
            "on",
            "stop_send",
        ];

        /// A simple command, a command id or any text.
        fn name() -> impl Strategy<Value = String> {
            use strum::VariantArray;
            prop_oneof![
                prop::sample::select(SimpleCommand::VARIANTS).prop_map(|c| c.as_ref().to_owned()),
                prop::sample::select(COMMAND_IDS).prop_map(str::to_owned),
                any::<String>(),
            ]
        }

        /// A hold of any command name gives the name and the action of its tap, or the refusal
        /// of its tap. A name that the library does not hold gives no panic.
        #[proptest]
        fn hold_maps_the_name_as_its_tap(#[strategy(name())] name: String) {
            use lib::EntityKind as _;
            let Some(hold) = lib::MediaPlayer::held(name.clone(), None) else {
                return Ok(());
            };
            let tap = lib::MediaPlayer::parse_command(&name, serde_json::Map::new());
            let tap = parse(tap.expect("the library holds only a command that it parses"));
            let expected = tap.map(|(name, action)| (name, PressAndHold::Hold(action)));
            prop_assert_eq!(Ok(expected), parse_held(hold));
        }
    }
}
