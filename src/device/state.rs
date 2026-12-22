// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Last known state of one Apple TV.
//!
//! The snapshot copies only the fields that changed, and reports them as [`Dirty`] groups. Only
//! the attributes of dirty groups are built again.

use crate::util::cmp_names;
use bytes::Bytes;
use ratv::companion::AttentionState;
use ratv::mrp::{
    AudioFormat, Chapter, Command, LanguageOption, MediaSubType, MediaType, NowPlaying,
    OutputDevice, PlaybackState, QueueItem, RepeatMode, ShuffleMode, Volume, chapter_index,
};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::ops::{BitOr, BitOrAssign};
use std::time::Duration;
use tokio::time::Instant;
use ucr_integration::artwork::Artwork;

/// Size of the requested artwork.
pub const ARTWORK_SIZE: u32 = 480;

/// Groups of changed state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Dirty(u32);

impl Dirty {
    pub const NONE: Self = Self(0);
    pub const CONNECTION: Self = Self(1);
    pub const POWER: Self = Self(1 << 1);
    pub const PLAYBACK: Self = Self(1 << 2);
    pub const METADATA: Self = Self(1 << 3);
    /// The position changed, or a new item started: the Remote needs the position of the new
    /// item.
    pub const POSITION: Self = Self(1 << 4);
    pub const ARTWORK: Self = Self(1 << 5);
    pub const VOLUME: Self = Self(1 << 6);
    /// The app list changed.
    pub const APPS: Self = Self(1 << 7);
    pub const OUTPUTS: Self = Self(1 << 8);
    /// The language lists changed.
    pub const LANGUAGES: Self = Self(1 << 9);
    pub const CHAPTERS: Self = Self(1 << 10);
    pub const QUEUE: Self = Self(1 << 11);
    /// The playback rate changed.
    pub const RATE: Self = Self(1 << 12);
    pub const SHUFFLE_REPEAT: Self = Self(1 << 13);
    pub const ACCOUNTS: Self = Self(1 << 14);
    /// The current chapter changed, but not the list.
    pub const CHAPTER: Self = Self(1 << 15);
    /// The current app changed, but not the list.
    pub const APP: Self = Self(1 << 16);
    /// The current languages changed, but not the lists.
    pub const LANGUAGE: Self = Self(1 << 17);
    /// The supported playback rates changed.
    pub const RATES: Self = Self(1 << 18);
    /// The duration changed. Also sets [`Self::POSITION`]: the position is limited to the duration.
    pub const DURATION: Self = Self(1 << 19);
    pub const ALL: Self = Self(u32::MAX);

    /// Returns `true` if any group of `other` is dirty.
    pub const fn any(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    /// Both groups, for use in constants.
    pub const fn or(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

impl BitOr for Dirty {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

impl BitOrAssign for Dirty {
    fn bitor_assign(&mut self, rhs: Self) {
        self.0 |= rhs.0;
    }
}

/// Power state from the Companion attention state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Power {
    /// Companion is not connected or did not answer yet.
    #[default]
    Unknown,
    On,
    Off,
}

impl From<AttentionState> for Power {
    fn from(state: AttentionState) -> Self {
        match state {
            AttentionState::Asleep => Self::Off,
            s if s.is_on() => Self::On,
            _ => Self::Unknown,
        }
    }
}

/// Installed app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppInfo {
    pub bundle_id: String,
    pub name: String,
}

/// User account on the Apple TV.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountInfo {
    pub id: String,
    pub name: String,
}

/// Most entries of the audio output select that are made from whole group sizes. The current
/// group can be one more entry.
const MAX_COMBOS: usize = 64;
/// Most devices besides the Apple TV in a group of the list. The current group can have more.
const MAX_GROUP: usize = 4;

/// One entry of the audio output select: a group of AirPlay outputs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputCombo {
    pub name: String,
    /// Output uids besides the Apple TV. Empty means only the Apple TV.
    pub uids: Vec<String>,
}

/// The shown image of an item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShownArtwork {
    /// A URL from the Apple TV. The Remote reads the image from it.
    Url(String),
    /// An image in the artwork store. The library serves it.
    Image(Artwork),
}

/// Why the image of an older item shows with the current item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtworkHold {
    /// The image of the current item is fetched or loaded. The image before stays until then.
    Loading,
    /// The current item has no image, and the item before was short.
    ShortItem,
}

/// The last image, the item it belongs to, and the hold of a later item. The fields are
/// private: [`Snapshot::shown_artwork`] alone tells if the image shows.
#[derive(Debug, Default)]
pub struct Cover {
    image: Option<ShownArtwork>,
    /// `item_seq` of the item that `image` belongs to.
    item: u32,
    /// `item_seq` of a later item that shows `image`, and why. Not valid for any other item.
    hold: Option<(u32, ArtworkHold)>,
    /// The image of the current artwork id or image data was asked for and is not bound yet.
    wanted: bool,
}

#[cfg(test)]
impl Cover {
    /// `image` for the item with the sequence `item`, without a hold.
    pub(crate) fn of(image: impl Into<ShownArtwork>, item: u32) -> Self {
        Self {
            image: Some(image.into()),
            item,
            ..Self::default()
        }
    }

    /// With a hold for the item with the sequence `item`.
    pub(crate) fn with_hold(mut self, item: u32, hold: ArtworkHold) -> Self {
        self.hold = Some((item, hold));
        self
    }
}

#[cfg(test)]
impl Snapshot {
    /// The hold that is set for the current item.
    pub(crate) fn artwork_hold(&self) -> Option<ArtworkHold> {
        let (item, hold) = self.cover.hold?;
        (item == self.item_seq).then_some(hold)
    }
}

/// A URL.
#[cfg(test)]
impl From<&str> for ShownArtwork {
    fn from(url: &str) -> Self {
        Self::Url(url.into())
    }
}

#[cfg(test)]
impl From<Artwork> for ShownArtwork {
    fn from(image: Artwork) -> Self {
        Self::Image(image)
    }
}

/// Last known state of one Apple TV.
#[derive(Debug, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct Snapshot {
    pub connected: bool,
    /// Siri can be used with the connected protocols and the Siri mode. In MRP mode also true
    /// while MRP joins. Set at connect, when a protocol closes, when the MRP join fails and when
    /// the Siri mode changes.
    pub siri: bool,
    pub power: Power,
    pub name: String,

    pub app: Option<String>,
    pub app_name: Option<String>,
    pub state: Option<PlaybackState>,
    pub title: Option<String>,
    /// Episode title for TV shows.
    pub subtitle: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub series_name: Option<String>,
    pub season: Option<i32>,
    pub episode: Option<i32>,
    pub genre: Option<String>,
    pub content_rating: Option<String>,
    pub media_type: Option<MediaType>,
    pub media_sub_type: Option<MediaSubType>,
    pub is_live: Option<bool>,
    pub audio_format: Option<AudioFormat>,
    pub duration: Option<f64>,
    pub elapsed: Option<f64>,
    pub elapsed_timestamp: Option<f64>,
    pub rate: Option<f32>,
    pub shuffle: Option<ShuffleMode>,
    pub repeat: Option<RepeatMode>,
    pub audio_languages: Vec<LanguageOption>,
    pub subtitle_languages: Vec<LanguageOption>,
    pub audio_language: Option<LanguageOption>,
    pub subtitle_language: Option<LanguageOption>,
    /// True if subtitles are shown, from Companion.
    pub captions_enabled: Option<bool>,
    pub chapters: Vec<Chapter>,
    pub up_next: Vec<QueueItem>,
    /// Rates as the app lists them, to find changes.
    pub rates: Vec<f32>,
    /// Playback speeds for the select, from [`NowPlaying::playback_speeds`]. Empty when the app
    /// has [`Command::ChangePlaybackRate`] off, because ratv sends no rate then.
    pub supported_rates: Vec<f32>,
    /// Commands the app supports. Empty if nothing plays.
    pub commands: Vec<Command>,
    /// Skip intervals of the app in seconds.
    pub skip_forward_interval: Option<f64>,
    pub skip_backward_interval: Option<f64>,
    pub artwork_id: Option<String>,
    /// The last image: a CDN URL, or an image in the artwork store. Read it with
    /// [`Self::shown_artwork`].
    pub cover: Cover,
    /// The app gives no artwork URL: the driver fetches the image.
    pub artwork_fetch: bool,
    /// Image of the item from Companion. Saves the fetch over MRP.
    pub artwork_data: Option<Bytes>,
    /// Changes when title, artist or album change.
    pub item_seq: u32,
    /// Start of the current item, or the last image change of it.
    pub item_started: Option<Instant>,
    /// How long the item before lasted, from its last image change.
    pub prev_item_lasted: Option<Duration>,

    pub volume_level: Option<f32>,
    pub muted: Option<bool>,
    pub volume_available: Option<bool>,
    pub outputs: Vec<OutputDevice>,
    /// Output uid of the Apple TV itself. Change it with [`Snapshot::set_own_output_uid`]: the
    /// output combinations leave this uid out.
    pub own_output_uid: Option<String>,
    pub global_volume: bool,

    /// Installed apps, sorted by name (see [`cmp_names`]), then by bundle id.
    pub apps: Vec<AppInfo>,
    pub accounts: Vec<AccountInfo>,
    /// Id of the last account chosen through the driver. The Apple TV does not report it.
    pub current_account: Option<String>,
    /// Bundle id of the app opened through the driver. Shown until another app plays media.
    /// It is also dropped 1.5 s after the last screen change or a connect that finds no player,
    /// when the launch was more than 5 s before: another screen may then be in front.
    pub launched_app: Option<String>,
    /// AirPlay devices on the network that can join the group: (uid, name).
    pub airplay_devices: Vec<(String, String)>,
    /// Derived from `airplay_devices`, `outputs`, `name` and `own_output_uid`. Their setters
    /// and [`Snapshot::update_volume`] build it again.
    pub output_combos: Vec<OutputCombo>,
}

/// Copy a field if it changed and mark the group dirty.
macro_rules! update {
    ($dirty:ident, $group:expr, $dst:expr, $src:expr) => {
        if $dst != $src {
            $dst.clone_from(&$src);
            $dirty |= $group;
        }
    };
}

impl Snapshot {
    /// Copy the changed fields of a now playing update.
    pub fn update_now_playing(&mut self, np: &NowPlaying) -> Dirty {
        let shown = self.shown_artwork().is_some();
        let d = self.copy_now_playing(np, shown);
        d | self.artwork_change(shown)
    }

    /// [`Self::update_now_playing`] without the check of the shown image. `shown` tells if an
    /// image showed before the update.
    fn copy_now_playing(&mut self, np: &NowPlaying, shown: bool) -> Dirty {
        let mut d = Dirty::NONE;
        let no_artwork = self.item_has_no_artwork();
        let item_changed =
            self.title != np.title || self.artist != np.artist || self.album != np.album;
        if item_changed {
            // The Remote shows, or keeps counting from, the position of the item before: send the
            // position.
            d |= Dirty::POSITION;
            self.item_seq = self.item_seq.wrapping_add(1);
            let now = Instant::now();
            self.prev_item_lasted = self.item_started.map(|t| now - t);
            self.item_started = Some(now);
        }
        let had_state = self.state.is_some();
        update!(d, Dirty::PLAYBACK, self.state, np.state);
        // The image is only shown and fetched with a state.
        if had_state != self.state.is_some() {
            d |= Dirty::ARTWORK;
        }
        if np.app.is_some() && self.app != np.app && self.launched_app.take().is_some() {
            d |= Dirty::APP;
        }
        update!(d, Dirty::APP, self.app, np.app);
        update!(d, Dirty::APP, self.app_name, np.app_name);
        update!(d, Dirty::METADATA, self.title, np.title);
        update!(d, Dirty::METADATA, self.subtitle, np.subtitle);
        update!(d, Dirty::METADATA, self.artist, np.artist);
        update!(d, Dirty::METADATA, self.album, np.album);
        update!(d, Dirty::METADATA, self.series_name, np.series_name);
        update!(d, Dirty::METADATA, self.season, np.season);
        update!(d, Dirty::METADATA, self.episode, np.episode);
        update!(d, Dirty::METADATA, self.genre, np.genre);
        update!(d, Dirty::METADATA, self.content_rating, np.content_rating);
        update!(d, Dirty::METADATA, self.media_type, np.media_type);
        update!(d, Dirty::METADATA, self.media_sub_type, np.media_sub_type);
        update!(d, Dirty::METADATA, self.is_live, np.is_live);
        update!(d, Dirty::METADATA, self.audio_format, np.audio_format);
        // Live content can report a duration of 0.
        let duration = np.known_duration();
        update!(
            d,
            Dirty::POSITION | Dirty::DURATION,
            self.duration,
            duration
        );
        update!(d, Dirty::POSITION, self.elapsed, np.elapsed);
        update!(
            d,
            Dirty::POSITION,
            self.elapsed_timestamp,
            np.elapsed_timestamp
        );
        update!(d, Dirty::POSITION | Dirty::RATE, self.rate, np.rate);
        update!(d, Dirty::SHUFFLE_REPEAT, self.shuffle, np.shuffle);
        update!(d, Dirty::SHUFFLE_REPEAT, self.repeat, np.repeat);
        update!(
            d,
            Dirty::LANGUAGES,
            self.audio_languages,
            np.audio_languages
        );
        update!(
            d,
            Dirty::LANGUAGES,
            self.subtitle_languages,
            np.subtitle_languages
        );
        update!(d, Dirty::LANGUAGE, self.audio_language, np.audio_language);
        update!(
            d,
            Dirty::LANGUAGE,
            self.subtitle_language,
            np.subtitle_language
        );
        update!(
            d,
            Dirty::LANGUAGE,
            self.captions_enabled,
            np.captions_enabled
        );
        update!(d, Dirty::CHAPTERS, self.chapters, np.chapters);
        update!(d, Dirty::QUEUE, self.up_next, np.up_next);
        d |= self.update_rates(np);
        // Used for commands and for the rate command above.
        if self.commands != np.commands {
            self.commands.clone_from(&np.commands);
        }
        self.skip_forward_interval = np.skip_forward_interval;
        self.skip_backward_interval = np.skip_backward_interval;

        let mut artwork = self.update_artwork(np, item_changed);
        if artwork.is_empty() && no_artwork != self.item_has_no_artwork() {
            // For example only the subtitle came or went: fetch the image, or clear it.
            self.set_artwork(np);
            artwork = Dirty::ARTWORK;
        }
        // An item that has no image to fetch gets no hold.
        if item_changed && self.artwork_fetch && !self.item_has_no_artwork() {
            self.hold_while_loading(shown);
        }
        d | artwork
    }

    /// The speeds of the select. Call it before `commands` is updated.
    fn update_rates(&mut self, np: &NowPlaying) -> Dirty {
        // `playback_speeds` allocates, so call it only when the rates change or the rate command
        // turns on or off.
        let rate_command = np.supports(Command::ChangePlaybackRate);
        let rate_command_changed =
            self.commands.contains(&Command::ChangePlaybackRate) != rate_command;
        if self.rates != np.supported_rates || rate_command_changed {
            self.rates.clone_from(&np.supported_rates);
            let speeds = if rate_command {
                np.playback_speeds()
            } else {
                Vec::new()
            };
            if self.supported_rates != speeds {
                self.supported_rates = speeds;
                return Dirty::RATES;
            }
        }
        Dirty::NONE
    }

    /// Copy only the fields that Companion gives, while MRP connects or before its first value.
    /// The other fields keep their values until MRP sends them, or until
    /// [`Self::update_now_playing`] clears them.
    /// A new title clears the fields of the item before. An empty title, or no title and no
    /// state, means that nothing plays. No title with a state keeps the current item: Companion
    /// has no title before its first full update. For the same item, a missing duration,
    /// position or captions value keeps the known one. For the same item without a position, a
    /// missing rate keeps the known one, and a new rate applies from now: the known position is
    /// counted up to now first. The actor does not pass a value with no title and no state while
    /// MRP joins or before the first MRP value.
    pub fn update_companion_now_playing(&mut self, np: &NowPlaying) -> Dirty {
        self.update_companion_now_playing_at(np, super::now())
    }

    /// [`Self::update_companion_now_playing`] at the MRP time `now`.
    fn update_companion_now_playing_at(&mut self, np: &NowPlaying, now: f64) -> Dirty {
        let shown = self.shown_artwork().is_some();
        let d = self.copy_companion_now_playing(np, now, shown);
        d | self.artwork_change(shown)
    }

    /// [`Self::update_companion_now_playing_at`] without the check of the shown image. `shown`
    /// tells if an image showed before the update.
    fn copy_companion_now_playing(&mut self, np: &NowPlaying, now: f64, shown: bool) -> Dirty {
        let mut d = Dirty::NONE;
        // `None`: the title is not in this update.
        let title = match &np.title {
            Some(t) if t.is_empty() => Some(None),
            Some(t) => Some(Some(t)),
            None if np.state.is_none() => Some(None),
            None => None,
        };
        let new_item = title.is_some_and(|t| self.title.as_ref() != t);
        if new_item {
            self.item_seq = self.item_seq.wrapping_add(1);
            let started = Instant::now();
            self.prev_item_lasted = self.item_started.map(|t| started - t);
            self.item_started = Some(started);
            self.title = title.flatten().cloned();
            // The Remote shows, or keeps counting from, the position of the item before: send the
            // position.
            d |= Dirty::METADATA | Dirty::POSITION | self.clear_item_fields();
        }
        let had_state = self.state.is_some();
        update!(d, Dirty::PLAYBACK, self.state, np.state);
        if had_state != self.state.is_some() {
            d |= Dirty::ARTWORK;
        }
        // Companion gives the app only for some apps.
        if np.app.is_some() && self.app != np.app {
            self.launched_app = None;
            self.app.clone_from(&np.app);
            self.app_name = None;
            d |= Dirty::APP;
        }
        let duration = np.known_duration();
        if new_item || duration.is_some() {
            update!(
                d,
                Dirty::POSITION | Dirty::DURATION,
                self.duration,
                duration
            );
        }
        // ratv already matches the rate to the state.
        if new_item || np.elapsed.is_some() {
            update!(d, Dirty::POSITION, self.elapsed, np.elapsed);
            update!(
                d,
                Dirty::POSITION,
                self.elapsed_timestamp,
                np.elapsed_timestamp
            );
            update!(d, Dirty::POSITION | Dirty::RATE, self.rate, np.rate);
        } else if np.rate.is_some() && self.rate != np.rate {
            // The known position is counted up to now, so that the new rate applies from now.
            if let Some(at) = self.position(now) {
                self.elapsed = Some(at);
                self.elapsed_timestamp = Some(now);
            }
            self.rate = np.rate;
            d |= Dirty::POSITION | Dirty::RATE;
        }
        if new_item || np.captions_enabled.is_some() {
            update!(
                d,
                Dirty::LANGUAGE,
                self.captions_enabled,
                np.captions_enabled
            );
        }
        // Companion sends the title and the image in the same update.
        if new_item {
            // No image for an empty title: nothing plays.
            let image = np.artwork_data.as_ref().filter(|_| self.title.is_some());
            self.artwork_id = None;
            self.artwork_data = image.cloned();
            // With an image, it is shown from the data. Without one, it is fetched when MRP
            // connects.
            self.artwork_fetch = self.title.is_some();
            self.cover.wanted = self.artwork_fetch;
            // The image that showed before stays until the actor has loaded the image of this
            // item.
            if image.is_some() {
                self.hold_while_loading(shown);
            }
            // Also without a change to show: the actor then waits for MRP to fetch it.
            if self.artwork_fetch {
                d |= Dirty::ARTWORK;
            }
            return d;
        }
        // An image of this item with a known artwork id stays: the same image is not loaded
        // again. A CDN image of this item stays too.
        if self.item_artwork().is_some() && (self.artwork_id.is_some() || !self.artwork_fetch) {
            return d;
        }
        let data_changed = image_changed(self.artwork_data.as_ref(), np.artwork_data.as_ref());
        if data_changed && np.artwork_data.is_some() && self.title.is_some() {
            // Shown from the data. Without an id, the data names the image, so the MRP image
            // of an artwork id is not replaced. MRP later sends the id as a change.
            self.artwork_data.clone_from(&np.artwork_data);
            self.artwork_id = None;
            self.artwork_fetch = true;
            self.cover.wanted = true;
            d |= Dirty::ARTWORK;
        }
        d
    }

    /// Clear the MRP fields that belong to the current item. App, shuffle, repeat and the artwork
    /// stay: the caller sets the artwork, duration, position and captions.
    fn clear_item_fields(&mut self) -> Dirty {
        fn clear<T>(field: &mut Option<T>) -> bool {
            field.take().is_some()
        }
        let mut d = Dirty::NONE;
        let metadata = clear(&mut self.subtitle)
            | clear(&mut self.artist)
            | clear(&mut self.album)
            | clear(&mut self.series_name)
            | clear(&mut self.season)
            | clear(&mut self.episode)
            | clear(&mut self.genre)
            | clear(&mut self.content_rating)
            | clear(&mut self.media_type)
            | clear(&mut self.media_sub_type)
            | clear(&mut self.is_live)
            | clear(&mut self.audio_format);
        if metadata {
            d |= Dirty::METADATA;
        }
        if !self.chapters.is_empty() {
            self.chapters.clear();
            d |= Dirty::CHAPTERS;
        }
        if !self.up_next.is_empty() {
            self.up_next.clear();
            d |= Dirty::QUEUE;
        }
        if !self.audio_languages.is_empty() || !self.subtitle_languages.is_empty() {
            self.audio_languages.clear();
            self.subtitle_languages.clear();
            d |= Dirty::LANGUAGES;
        }
        let language = clear(&mut self.audio_language) | clear(&mut self.subtitle_language);
        if language {
            d |= Dirty::LANGUAGE;
        }
        // The speeds need the commands of the new item. The next MRP update builds them again.
        self.rates.clear();
        if !self.supported_rates.is_empty() {
            self.supported_rates.clear();
            d |= Dirty::RATES;
        }
        self.commands.clear();
        self.skip_forward_interval = None;
        self.skip_backward_interval = None;
        d
    }

    /// Copy the artwork fields of a now playing update.
    fn update_artwork(&mut self, np: &NowPlaying, item_changed: bool) -> Dirty {
        let data_changed = image_changed(self.artwork_data.as_ref(), np.artwork_data.as_ref());
        if data_changed {
            self.artwork_data.clone_from(&np.artwork_data);
        }
        // The next item has the same artwork id: the image of the item before is its image
        // too. Not while an image was asked for and did not come: it is asked for again below.
        let same_image = item_changed
            && self.artwork_id.is_some()
            && self.artwork_id == np.artwork_id
            && !self.cover.wanted
            && self.cover.image.is_some()
            && self.cover.item == self.item_seq.wrapping_sub(1);
        if same_image {
            self.cover.item = self.item_seq;
        }
        if self.artwork_id != np.artwork_id {
            self.artwork_id.clone_from(&np.artwork_id);
            if !item_changed && np.artwork_id.is_some() {
                self.item_started = Some(Instant::now());
            }
            self.set_artwork(np);
            Dirty::ARTWORK
        } else if self.artwork_fetch && np.artwork_url.is_some() {
            // The URL can arrive after the id.
            self.set_artwork(np);
            Dirty::ARTWORK
        } else if item_changed && !same_image {
            // Some apps send no artwork id, but the image is there. Ask again for each item.
            // Also with an artwork id whose image is not bound to the item before.
            self.set_artwork(np);
            Dirty::ARTWORK
        } else if self.artwork_fetch && data_changed && self.artwork_data.is_some() {
            // Companion can send the image after the item.
            self.cover.wanted = true;
            Dirty::ARTWORK
        } else {
            Dirty::NONE
        }
    }

    /// Use the CDN URL, or mark the image for fetching. The last image stays until the fetch and
    /// the load end.
    fn set_artwork(&mut self, np: &NowPlaying) {
        if let Some(url) = np.artwork_url_sized(ARTWORK_SIZE, ARTWORK_SIZE) {
            self.bind_artwork(ShownArtwork::Url(url));
            self.artwork_fetch = false;
        } else {
            self.artwork_fetch = true;
            self.cover.wanted = true;
        }
    }

    /// The image to send to the Remote. Only this method tells if the last image shows. It
    /// shows while a playback state is known, and only if it belongs to the current item or
    /// a hold is set for the current item, see [`ArtworkHold`].
    pub fn shown_artwork(&self) -> Option<&ShownArtwork> {
        let cover = &self.cover;
        let valid = cover.item == self.item_seq
            || cover.hold.is_some_and(|(item, _)| item == self.item_seq);
        cover
            .image
            .as_ref()
            .filter(|_| valid && self.state.is_some())
    }

    /// The image that belongs to the current item, also while no playback state is known.
    pub fn item_artwork(&self) -> Option<&ShownArtwork> {
        let cover = &self.cover;
        cover.image.as_ref().filter(|_| cover.item == self.item_seq)
    }

    /// [`Dirty::ARTWORK`] if an image shows and `shown` is false, or the reverse. `shown` is
    /// the value from before a change.
    fn artwork_change(&self, shown: bool) -> Dirty {
        if shown == self.shown_artwork().is_some() {
            Dirty::NONE
        } else {
            Dirty::ARTWORK
        }
    }

    /// Make `image` the image of the current item. A hold ends.
    fn bind_artwork(&mut self, image: ShownArtwork) {
        self.cover = Cover {
            image: Some(image),
            item: self.item_seq,
            hold: None,
            wanted: false,
        };
    }

    /// Set the hold [`ArtworkHold::Loading`] for the current item, which has no image yet.
    /// Only if an image showed before the update (`shown`) and a playback state is still
    /// known: an image that did not show must not show with this item.
    const fn hold_while_loading(&mut self, shown: bool) {
        if shown && self.state.is_some() && self.cover.item != self.item_seq {
            self.cover.hold = Some((self.item_seq, ArtworkHold::Loading));
        }
    }

    /// Show `image` as the image of the current item. Returns [`Dirty::ARTWORK`] if the
    /// image to send changed.
    #[must_use]
    pub fn show_artwork(&mut self, image: ShownArtwork) -> Dirty {
        let shown = self.shown_artwork();
        let (was_shown, same) = (shown.is_some(), shown == Some(&image));
        self.bind_artwork(image);
        if !same && (was_shown || self.state.is_some()) {
            Dirty::ARTWORK
        } else {
            Dirty::NONE
        }
    }

    /// End the hold of the current item: its fetch or load ended without an image, or none
    /// was started. An image of the current item stays. Returns [`Dirty::ARTWORK`] if an
    /// image showed.
    #[must_use]
    pub fn end_artwork_hold(&mut self) -> Dirty {
        let shown = self.shown_artwork().is_some();
        self.cover.hold = None;
        self.artwork_change(shown)
    }

    /// The current item has no image: set the hold [`ArtworkHold::ShortItem`] if
    /// [`Self::keep_artwork`] allows it, else end the hold. An image of the current item
    /// stays. Returns [`Dirty::ARTWORK`] if an image shows and did not before, or the reverse.
    #[must_use]
    pub fn keep_short_item_artwork(&mut self) -> Dirty {
        let shown = self.shown_artwork().is_some();
        self.cover.hold = self
            .keep_artwork()
            .then_some((self.item_seq, ArtworkHold::ShortItem));
        self.artwork_change(shown)
    }

    /// Copy the changed fields of a volume update.
    pub fn update_volume(&mut self, v: &Volume) -> Dirty {
        let mut d = Dirty::NONE;
        update!(d, Dirty::VOLUME, self.volume_level, v.level);
        update!(d, Dirty::VOLUME, self.muted, v.muted);
        update!(d, Dirty::VOLUME, self.volume_available, v.available);
        if self.outputs != v.outputs {
            // The volume of an output changes often. The combinations only depend on the group.
            let group_changed = self.outputs.len() != v.outputs.len()
                || self
                    .outputs
                    .iter()
                    .zip(&v.outputs)
                    .any(|(a, b)| a.uid != b.uid || a.name != b.name);
            self.outputs.clone_from(&v.outputs);
            d |= Dirty::VOLUME;
            if group_changed {
                d |= Dirty::OUTPUTS;
                self.rebuild_output_combos();
            }
        }
        d
    }

    /// Set the AirPlay devices that can join the group. They are sorted by name, see
    /// [`cmp_names`], then by uid.
    pub fn set_airplay_devices(&mut self, mut devices: Vec<(String, String)>) -> Dirty {
        devices.sort_unstable_by(|a, b| cmp_names(&a.1, &b.1).then_with(|| a.0.cmp(&b.0)));
        if self.airplay_devices == devices {
            return Dirty::NONE;
        }
        self.airplay_devices = devices;
        self.rebuild_output_combos();
        Dirty::OUTPUTS
    }

    /// Set the installed apps. They are sorted by name, see [`cmp_names`], then by bundle id.
    pub fn set_apps(&mut self, mut apps: Vec<AppInfo>) -> Dirty {
        apps.sort_unstable_by(|a, b| {
            cmp_names(&a.name, &b.name).then_with(|| a.bundle_id.cmp(&b.bundle_id))
        });
        if self.apps == apps {
            return Dirty::NONE;
        }
        self.apps = apps;
        Dirty::APPS
    }

    /// Set the output uid of the Apple TV. The output combinations leave it out.
    pub fn set_own_output_uid(&mut self, uid: Option<&str>) -> Dirty {
        if self.own_output_uid.as_deref() == uid {
            return Dirty::NONE;
        }
        self.own_output_uid = uid.map(str::to_owned);
        self.rebuild_output_combos();
        Dirty::OUTPUTS
    }

    /// Set the device name. The output names include it.
    pub fn set_name(&mut self, name: &str) -> Dirty {
        if self.name == name {
            return Dirty::NONE;
        }
        name.clone_into(&mut self.name);
        self.rebuild_output_combos();
        Dirty::OUTPUTS
    }

    pub fn set_accounts(&mut self, accounts: Vec<AccountInfo>) -> Dirty {
        if self.accounts == accounts {
            return Dirty::NONE;
        }
        self.accounts = accounts;
        Dirty::ACCOUNTS
    }

    pub fn set_power(&mut self, power: Power) -> Dirty {
        if self.power == power {
            return Dirty::NONE;
        }
        self.power = power;
        Dirty::POWER
    }

    /// Mark the state as disconnected. The rest is kept, so the Remote keeps showing the media
    /// info until the device sends new values after the reconnect.
    pub const fn disconnected(&mut self) -> Dirty {
        self.connected = false;
        self.siri = false;
        Dirty::ALL
    }

    /// Current playback position in seconds, see [`ratv::mrp::position`].
    pub const fn position(&self, now: f64) -> Option<f64> {
        ratv::mrp::position(
            self.elapsed,
            self.elapsed_timestamp,
            self.rate,
            self.duration,
            now,
        )
    }

    /// Index of the chapter that contains the position, see [`chapter_index`].
    pub fn current_chapter(&self, now: f64) -> Option<usize> {
        chapter_index(&self.chapters, self.position(now)?)
    }

    /// Output uids of the group besides the Apple TV.
    pub fn grouped_uids(&self) -> impl Iterator<Item = &str> {
        let own = self.own_output_uid.as_deref();
        self.outputs
            .iter()
            .map(|o| o.uid.as_str())
            .filter(move |uid| Some(*uid) != own)
    }

    /// Index of the current output combination.
    pub fn current_output_combo(&self) -> Option<usize> {
        let mut grouped: Vec<&str> = self.grouped_uids().collect();
        grouped.sort_unstable();
        self.output_combos.iter().position(|c| {
            c.uids.len() == grouped.len()
                && c.uids
                    .iter()
                    .all(|u| grouped.binary_search(&u.as_str()).is_ok())
        })
    }

    /// Volume in percent. With `global_volume` it is the average of the outputs that report a
    /// volume, else the Apple TV level.
    pub fn volume_percent(&self) -> Option<u8> {
        let level = if self.global_volume {
            let (sum, count) = self
                .outputs
                .iter()
                .filter_map(|o| o.volume)
                .fold((0.0_f32, 0_u32), |(s, c), v| (s + v, c + 1));
            if count > 0 {
                Some(sum / count as f32)
            } else {
                self.volume_level
            }
        } else {
            self.volume_level
        }?;
        Some((level.clamp(0.0, 1.0) * 100.0).round() as u8)
    }

    /// Key of the playing item, from title, artist and album.
    pub fn item_key(&self) -> u64 {
        let mut h = DefaultHasher::new();
        (&self.title, &self.artist, &self.album).hash(&mut h);
        h.finish()
    }

    /// True if the item has no title, subtitle, artist, album, series name and artwork id.
    /// The Apple TV then has no image to fetch, for example after an app closed its player.
    /// Checks only the metadata and the artwork id, not a CDN URL.
    pub fn item_has_no_artwork(&self) -> bool {
        let empty = |v: &Option<String>| v.as_deref().is_none_or(str::is_empty);
        [
            &self.title,
            &self.subtitle,
            &self.artist,
            &self.album,
            &self.series_name,
        ]
        .into_iter()
        .all(empty)
            && self.artwork_id.is_none()
    }

    /// True if title, artist or album is set: [`Self::item_key`] then belongs to this item only.
    pub fn has_item_key(&self) -> bool {
        [&self.title, &self.artist, &self.album]
            .into_iter()
            .any(|v| v.as_deref().is_some_and(|t| !t.is_empty()))
    }

    /// Forget the last image and its hold. Returns [`Dirty::ARTWORK`] if an image showed.
    #[must_use]
    pub fn clear_artwork(&mut self) -> Dirty {
        let shown = self.shown_artwork().is_some();
        self.cover.image = None;
        self.cover.hold = None;
        self.artwork_change(shown)
    }

    /// True if the item without an image may keep the image of the item before. Some apps
    /// (for example Telia) send the channel logo with a short first item, then the program
    /// without an image.
    pub fn keep_artwork(&self) -> bool {
        const SHORT_ITEM: Duration = Duration::from_secs(2);
        self.cover.image.is_some()
            && self.cover.item == self.item_seq.wrapping_sub(1)
            && self.prev_item_lasted.is_some_and(|d| d < SHORT_ITEM)
    }

    /// Build the output combinations: the Apple TV alone, then the Apple TV with 1 device, then
    /// with 2, 3 and 4 devices. A group size is added only if all its combinations fit in
    /// [`MAX_COMBOS`]: the first size that does not fit ends the list. The current group is
    /// added at the end if it is not in the list.
    /// Names include the Apple TV, because it always stays in the group.
    fn rebuild_output_combos(&mut self) {
        // Candidates: devices on the network and devices in the group, without the Apple TV.
        let own = self.own_output_uid.as_deref();
        let mut candidates: Vec<(&str, &str)> = self
            .airplay_devices
            .iter()
            .map(|(u, n)| (u.as_str(), n.as_str()))
            .filter(|(u, _)| Some(*u) != own)
            .collect();
        for o in &self.outputs {
            if Some(o.uid.as_str()) != own && !candidates.iter().any(|(u, _)| *u == o.uid) {
                candidates.push((&o.uid, &o.name));
            }
        }
        candidates.sort_unstable_by(|a, b| cmp_names(a.1, b.1).then_with(|| a.0.cmp(b.0)));

        let combo = |indexes: &[usize]| {
            let mut uids: Vec<String> = indexes
                .iter()
                .map(|&i| candidates[i].0.to_string())
                .collect();
            uids.sort_unstable();
            let mut name = self.name.clone();
            for &i in indexes {
                name.push_str(", ");
                name.push_str(candidates[i].1);
            }
            OutputCombo { name, uids }
        };
        let mut combos = vec![combo(&[])];
        let mut indexes = Vec::with_capacity(MAX_GROUP);
        // Largest group size in the list.
        let mut listed = 0;
        for size in 1..=MAX_GROUP.min(candidates.len()) {
            let count = combination_count(candidates.len(), size);
            if combos.len().saturating_add(count) > MAX_COMBOS {
                break;
            }
            combos.reserve(count);
            indexes.clear();
            indexes.extend(0..size);
            loop {
                combos.push(combo(&indexes));
                if !next_combination(&mut indexes, candidates.len()) {
                    break;
                }
            }
            listed = size;
        }
        // The list has all groups up to the size `listed`, so only a larger group is missing.
        indexes.clear();
        indexes.extend(
            candidates
                .iter()
                .enumerate()
                .filter(|(_, (uid, _))| self.outputs.iter().any(|o| o.uid == *uid))
                .map(|(i, _)| i),
        );
        if indexes.len() > listed {
            combos.push(combo(&indexes));
        }
        self.output_combos = combos;
    }
}

/// Number of ways to choose `k` of `n` items. `usize::MAX` if the number does not fit.
fn combination_count(n: usize, k: usize) -> usize {
    if k > n {
        return 0;
    }
    // Each step gives a whole number: a product of `i + 1` numbers in a row can be divided by
    // each number up to `i + 1`.
    (0..k)
        .try_fold(1usize, |count, i| Some(count.checked_mul(n - i)? / (i + 1)))
        .unwrap_or(usize::MAX)
}

/// Same image bytes. Checks the buffer first: ratv usually keeps the buffer while the image is
/// the same.
fn same_image(a: &Bytes, b: &Bytes) -> bool {
    a.len() == b.len() && (a.as_ptr() == b.as_ptr() || a == b)
}

/// True if the image bytes changed: other bytes, or bytes only before or only after.
fn image_changed(before: Option<&Bytes>, after: Option<&Bytes>) -> bool {
    match (before, after) {
        (Some(a), Some(b)) => !same_image(a, b),
        (a, b) => a.is_some() != b.is_some(),
    }
}

/// Move to the next combination of indexes in lexicographic order.
fn next_combination(indexes: &mut [usize], n: usize) -> bool {
    let k = indexes.len();
    let Some(i) = (0..k).rev().find(|&i| indexes[i] != i + n - k) else {
        return false;
    };
    indexes[i] += 1;
    for j in i + 1..k {
        indexes[j] = indexes[j - 1] + 1;
    }
    true
}

/// Image per item key, the oldest first. `None` if the item had more than one image.
#[derive(Debug, Default)]
pub struct ItemArtwork(VecDeque<(u64, Option<Artwork>)>);

impl ItemArtwork {
    const KEEP: usize = 32;

    pub fn remember(&mut self, item_key: u64, image: Artwork) {
        // A title used by many items (for example "No program information") has more than one
        // image.
        let image = match self.0.iter().position(|(k, _)| *k == item_key) {
            Some(i) => self
                .0
                .remove(i)
                .and_then(|(_, old)| old)
                .filter(|old| *old == image),
            None => Some(image),
        };
        if self.0.len() >= Self::KEEP {
            self.0.pop_front();
        }
        self.0.push_back((item_key, image));
    }

    /// Image seen before for the item.
    pub fn get(&self, item_key: u64) -> Option<&Artwork> {
        self.0.iter().find(|(k, _)| *k == item_key)?.1.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Snapshot {
        /// The URL of the image of the current item, if it has one.
        fn artwork_url(&self) -> Option<&str> {
            url(self.item_artwork())
        }

        /// The URL of the image to send, if it has one.
        fn shown_url(&self) -> Option<&str> {
            url(self.shown_artwork())
        }
    }

    fn url(image: Option<&ShownArtwork>) -> Option<&str> {
        match image? {
            ShownArtwork::Url(url) => Some(url),
            ShownArtwork::Image(_) => None,
        }
    }

    fn output(uid: &str, name: &str, volume: Option<f32>) -> OutputDevice {
        let mut o = OutputDevice::default();
        o.uid = uid.into();
        o.name = name.into();
        o.volume = volume;
        o
    }

    #[test]
    fn now_playing_update_marks_only_changed_groups() {
        let mut s = Snapshot::default();
        let mut np = NowPlaying::default();
        np.title = Some("Song".into());
        // A new item without an artwork id: ask the Apple TV for the image. A new item also
        // marks the position.
        assert_eq!(
            Dirty::METADATA | Dirty::ARTWORK | Dirty::POSITION,
            s.update_now_playing(&np)
        );
        assert_eq!(Dirty::NONE, s.update_now_playing(&np));

        np.state = Some(PlaybackState::Playing);
        np.elapsed = Some(10.0);
        let d = s.update_now_playing(&np);
        assert!(d.any(Dirty::PLAYBACK) && d.any(Dirty::POSITION));
        assert!(!d.any(Dirty::METADATA));
    }

    /// A new item marks the position, also when no position field changed.
    #[test]
    fn new_item_marks_the_position() {
        let mut s = Snapshot::default();
        let mut np = NowPlaying::default();
        np.title = Some("One".into());
        s.update_now_playing(&np);
        np.title = Some("Two".into());
        assert!(s.update_now_playing(&np).any(Dirty::POSITION));
        assert!(!s.update_now_playing(&np).any(Dirty::POSITION), "same item");

        let mut comp = NowPlaying::default();
        comp.title = Some("Three".into());
        let d = s.update_companion_now_playing(&comp);
        assert!(d.any(Dirty::POSITION));
        let d = s.update_companion_now_playing(&comp);
        assert!(!d.any(Dirty::POSITION), "same item");
    }

    #[test]
    fn speeds_only_with_rate_command() {
        let mut s = Snapshot::default();
        let mut np = NowPlaying::default();
        np.supported_rates = vec![0.5, 1.5, 2.0];
        // The app lists speeds, but the rate command is off.
        assert!(!s.update_now_playing(&np).any(Dirty::RATES));
        assert_eq!(Vec::<f32>::new(), s.supported_rates);

        np.commands = vec![Command::Play, Command::ChangePlaybackRate];
        assert!(s.update_now_playing(&np).any(Dirty::RATES));
        assert_eq!(vec![0.5, 1.0, 1.5, 2.0], s.supported_rates);
        // Another command change keeps the speeds.
        np.commands.push(Command::Pause);
        assert!(!s.update_now_playing(&np).any(Dirty::RATES));
        assert_eq!(4, s.supported_rates.len());

        np.commands.retain(|c| *c != Command::ChangePlaybackRate);
        assert!(s.update_now_playing(&np).any(Dirty::RATES));
        assert_eq!(Vec::<f32>::new(), s.supported_rates);

        // A new item from Companion hides the speeds until MRP sends its commands.
        np.commands.push(Command::ChangePlaybackRate);
        assert!(s.update_now_playing(&np).any(Dirty::RATES));
        let mut companion = NowPlaying::default();
        companion.title = Some("Next".into());
        assert!(s.update_companion_now_playing(&companion).any(Dirty::RATES));
        assert_eq!(Vec::<f32>::new(), s.supported_rates);
        assert!(s.update_now_playing(&np).any(Dirty::RATES));
        assert_eq!(4, s.supported_rates.len());
    }

    /// A position update is the most frequent update. It must not allocate.
    #[test]
    fn alloc_position_update() {
        let mut s = Snapshot::default();
        let mut np = NowPlaying::default();
        np.title = Some("Song".into());
        np.artist = Some("Artist".into());
        np.state = Some(PlaybackState::Playing);
        np.rate = Some(1.0);
        np.elapsed = Some(10.0);
        np.elapsed_timestamp = Some(100.0);
        np.duration = Some(200.0);
        s.update_now_playing(&np);
        let mut step = 0.0;
        let ((), allocs) = crate::util::alloc_count::measure(|| {
            step += 1.0;
            np.elapsed = Some(10.0 + step);
            np.elapsed_timestamp = Some(100.0 + step);
            assert_eq!(Dirty::POSITION, s.update_now_playing(&np));
        });
        assert!(allocs.blocks == 0 && allocs.bytes == 0, "{allocs:?}");
    }

    /// The value of ratv when nothing plays after Home clears the whole item. The item can come
    /// back.
    #[test]
    fn empty_value_clears_the_item() {
        let mut np = NowPlaying::default();
        np.app = Some("com.app".into());
        np.title = Some("Song".into());
        np.artist = Some("Artist".into());
        np.album = Some("Album".into());
        np.artwork_id = Some("id".into());
        np.state = Some(PlaybackState::Paused);
        np.duration = Some(200.0);
        np.commands = vec![Command::ChangePlaybackRate];
        np.supported_rates = vec![1.0, 2.0];
        np.audio_languages = vec![LanguageOption::default()];
        np.up_next = vec![QueueItem::default()];
        np.chapters = vec![Chapter::default()];
        let mut s = Snapshot::default();
        s.update_now_playing(&np);
        let item = s.item_seq;

        let empty = NowPlaying::default();
        assert_ne!(Dirty::NONE, s.update_now_playing(&empty));
        assert_eq!(
            (None, None, None, None, None, None, None),
            (
                s.state,
                s.app.as_deref(),
                s.title.as_deref(),
                s.artist.as_deref(),
                s.album.as_deref(),
                s.artwork_id.as_deref(),
                s.duration
            )
        );
        assert!(s.commands.is_empty() && s.supported_rates.is_empty());
        assert!(s.audio_languages.is_empty() && s.up_next.is_empty() && s.chapters.is_empty());
        assert_eq!(Dirty::NONE, s.update_now_playing(&empty));
        let empty_item = s.item_seq;
        assert_ne!(item, empty_item);

        s.update_now_playing(&np);
        assert_eq!(Some("Song"), s.title.as_deref());
        assert_eq!(Some("Artist"), s.artist.as_deref());
        assert_eq!(vec![Command::ChangePlaybackRate], s.commands);
        assert_ne!(empty_item, s.item_seq);
    }

    #[test]
    fn companion_update_keeps_mrp_fields() {
        let mut s = Snapshot::default();
        let mut np = NowPlaying::default();
        np.app = Some("com.app".into());
        np.app_name = Some("App".into());
        np.title = Some("Old".into());
        np.artist = Some("Artist".into());
        np.artwork_id = Some("id".into());
        np.skip_forward_interval = Some(15.0);
        np.state = Some(PlaybackState::Paused);
        np.duration = Some(200.0);
        np.audio_languages = vec![LanguageOption::default()];
        np.audio_language = Some(LanguageOption::default());
        np.up_next = vec![QueueItem::default()];
        let mut chapter = Chapter::default();
        chapter.start = Some(10.0);
        np.chapters = vec![chapter];
        s.update_now_playing(&np);
        s.cover = Cover::of("shown", s.item_seq);

        // Companion data as ratv merges it without MRP. Same item: MRP fields and the image of
        // the known artwork id stay.
        let mut comp = NowPlaying::default();
        comp.title = Some("Old".into());
        comp.state = Some(PlaybackState::Playing);
        comp.rate = Some(1.0);
        comp.elapsed = Some(3.0);
        comp.artwork_data = Some(Bytes::from_static(b"old"));
        let item = s.item_seq;
        let d = s.update_companion_now_playing(&comp);
        assert!(d.any(Dirty::PLAYBACK));
        assert!(d.any(Dirty::POSITION));
        assert!(!d.any(Dirty::METADATA));
        assert!(!d.any(Dirty::CHAPTERS));
        assert!(!d.any(Dirty::APP));
        assert!(!d.any(Dirty::ARTWORK));
        assert_eq!(s.item_seq, item);
        assert_eq!(s.elapsed, Some(3.0));
        assert_eq!(s.app.as_deref(), Some("com.app"));
        assert_eq!(s.app_name.as_deref(), Some("App"));
        assert_eq!(s.artist.as_deref(), Some("Artist"));
        assert_eq!(s.chapters.len(), 1);
        assert_eq!(s.skip_forward_interval, Some(15.0));
        assert_eq!(s.artwork_id.as_deref(), Some("id"));
        assert_eq!(s.artwork_url(), Some("shown"));
        assert_eq!(s.artwork_data, None);
        assert_eq!(s.duration, Some(200.0));
        assert_eq!(Dirty::NONE, s.update_companion_now_playing(&comp));

        // New title: the fields of the item before are cleared, the app stays, and the
        // Companion image is used.
        comp.title = Some("New".into());
        comp.artwork_data = Some(Bytes::from_static(b"new"));
        let d = s.update_companion_now_playing(&comp);
        assert!(d.any(Dirty::METADATA));
        assert!(d.any(Dirty::CHAPTERS));
        assert!(d.any(Dirty::LANGUAGES));
        assert!(d.any(Dirty::LANGUAGE));
        assert!(d.any(Dirty::QUEUE));
        assert!(d.any(Dirty::ARTWORK));
        assert!(!d.any(Dirty::APP));
        assert_ne!(s.item_seq, item);
        assert_eq!(s.duration, None, "not sent for the new item");
        assert!(d.any(Dirty::DURATION) && d.any(Dirty::POSITION));
        assert_eq!(s.audio_languages, Vec::new());
        assert_eq!(s.audio_language, None);
        assert_eq!(s.up_next, Vec::new());
        assert_eq!(s.title.as_deref(), Some("New"));
        assert_eq!(s.artist, None);
        assert_eq!(s.chapters, Vec::new());
        assert_eq!(s.skip_forward_interval, None);
        assert_eq!(s.app.as_deref(), Some("com.app"));
        assert_eq!(s.artwork_id, None);
        // The image of the item before stays until the new image is loaded.
        assert_eq!(s.shown_url(), Some("shown"));
        assert_eq!(s.item_artwork(), None);
        assert_eq!(s.artwork_hold(), Some(ArtworkHold::Loading));
        assert_eq!(s.artwork_data, comp.artwork_data);
        assert!(s.artwork_fetch);

        // A new app from Companion: its name comes later from MRP.
        s.launched_app = Some("com.launched".into());
        comp.app = Some("com.other".into());
        let d = s.update_companion_now_playing(&comp);
        assert!(d.any(Dirty::APP));
        assert_eq!(s.app.as_deref(), Some("com.other"));
        assert_eq!(s.app_name, None);
        assert_eq!(s.launched_app, None);

        // An empty title: nothing plays. No image is kept for it.
        s.artist = Some("Artist".into());
        s.cover = Cover::of("image", s.item_seq);
        comp.title = Some(String::new());
        comp.state = Some(PlaybackState::Stopped);
        let d = s.update_companion_now_playing(&comp);
        assert!(d.any(Dirty::METADATA));
        assert!(d.any(Dirty::ARTWORK));
        assert_eq!(s.title, None);
        assert_eq!(s.artist, None);
        assert_eq!(s.shown_artwork(), None);
        assert_eq!(s.artwork_data, None);
        assert!(!s.artwork_fetch);
        assert_eq!(Dirty::NONE, s.update_companion_now_playing(&comp));

        // Without MRP, the full update clears the MRP fields.
        comp.app = None;
        s.update_now_playing(&comp);
        assert_eq!(s.app, None);
    }

    #[test]
    fn companion_update_without_position_keeps_the_position() {
        let mut s = Snapshot::default();
        let mut comp = NowPlaying::default();
        comp.title = Some("Song".into());
        comp.state = Some(PlaybackState::Playing);
        comp.rate = Some(1.0);
        comp.elapsed = Some(100.0);
        comp.elapsed_timestamp = Some(1000.0);
        comp.duration = Some(300.0);
        s.update_companion_now_playing_at(&comp, 1000.0);

        // Only the state and the rate changed: the position is counted up to now and stays
        // there while paused.
        comp.state = Some(PlaybackState::Paused);
        comp.rate = Some(0.0);
        comp.elapsed = None;
        comp.elapsed_timestamp = None;
        comp.duration = None;
        let d = s.update_companion_now_playing_at(&comp, 1010.0);
        assert!(d.any(Dirty::PLAYBACK) && d.any(Dirty::POSITION) && d.any(Dirty::RATE));
        assert_eq!(Some(110.0), s.elapsed);
        assert_eq!(Some(1010.0), s.elapsed_timestamp);
        assert_eq!(Some(110.0), s.position(1050.0));
        assert_eq!(Some(300.0), s.duration);

        // Playing again: the position keeps counting from the pause.
        comp.state = Some(PlaybackState::Playing);
        comp.rate = Some(1.0);
        s.update_companion_now_playing_at(&comp, 1060.0);
        assert_eq!(Some(115.0), s.position(1065.0));

        // The same value again changes nothing.
        assert_eq!(
            Dirty::NONE,
            s.update_companion_now_playing_at(&comp, 1070.0)
        );

        // No rate either: the position and the rate stay.
        comp.rate = None;
        assert_eq!(
            Dirty::NONE,
            s.update_companion_now_playing_at(&comp, 1080.0)
        );
        assert_eq!(Some(1.0), s.rate);
        assert_eq!(Some(130.0), s.position(1080.0));

        // A position from Companion is used.
        comp.elapsed = Some(5.0);
        comp.elapsed_timestamp = Some(1080.0);
        comp.rate = Some(1.0);
        s.update_companion_now_playing_at(&comp, 1080.0);
        assert_eq!(Some(5.0), s.position(1080.0));

        // A position without a timestamp is used as it is.
        comp.elapsed = Some(7.0);
        comp.elapsed_timestamp = None;
        s.update_companion_now_playing_at(&comp, 1090.0);
        assert_eq!(Some(7.0), s.position(1100.0));

        // A new rate then applies from now.
        comp.elapsed = None;
        comp.rate = Some(0.5);
        s.update_companion_now_playing_at(&comp, 1100.0);
        assert_eq!(Some(9.5), s.position(1105.0));

        // No known position: a new rate is taken, and the position stays unknown.
        let mut s = Snapshot::default();
        comp.elapsed = None;
        s.update_companion_now_playing_at(&comp, 1000.0);
        comp.rate = Some(0.0);
        let d = s.update_companion_now_playing_at(&comp, 1010.0);
        assert!(d.any(Dirty::RATE));
        assert_eq!(Some(0.0), s.rate);
        assert_eq!(None, s.elapsed);
        assert_eq!(None, s.position(1010.0));
    }

    #[test]
    fn companion_partial_updates() {
        let image = |b: &'static [u8]| Some(Bytes::from_static(b));
        let mut s = Snapshot::default();
        let mut full = NowPlaying::default();
        full.title = Some("A".into());
        full.state = Some(PlaybackState::Playing);
        full.duration = Some(100.0);
        full.captions_enabled = Some(true);
        // No artwork id and no URL: the image is to be fetched.
        s.update_now_playing(&full);
        s.artist = Some("Artist".into());
        assert!(s.artwork_fetch);

        // Same title, no id: a new image is used.
        let mut comp = NowPlaying::default();
        comp.title = Some("A".into());
        comp.state = Some(PlaybackState::Playing);
        comp.artwork_data = image(b"one");
        let d = s.update_companion_now_playing(&comp);
        assert!(d.any(Dirty::ARTWORK));
        assert!(!d.any(Dirty::METADATA));
        assert_eq!(s.artwork_data, comp.artwork_data);
        assert_eq!(Dirty::NONE, s.update_companion_now_playing(&comp));
        comp.artwork_data = image(b"two");
        assert!(s.update_companion_now_playing(&comp).any(Dirty::ARTWORK));

        // Partial update: duration and captions are not sent and stay.
        assert_eq!(s.duration, Some(100.0));
        assert_eq!(s.captions_enabled, Some(true));

        // No title with a state: the same item.
        comp.title = None;
        let d = s.update_companion_now_playing(&comp);
        assert!(!d.any(Dirty::METADATA));
        assert_eq!(s.title.as_deref(), Some("A"));
        assert_eq!(s.artist.as_deref(), Some("Artist"));

        // A shown CDN image is not replaced.
        s.cover = Cover::of("cdn", s.item_seq);
        s.artwork_fetch = false;
        comp.artwork_data = image(b"three");
        assert!(!s.update_companion_now_playing(&comp).any(Dirty::ARTWORK));
        assert_eq!(s.artwork_url(), Some("cdn"));

        // A new item without an image, then its image in a later update.
        comp.title = Some("B".into());
        comp.artwork_data = None;
        comp.duration = Some(50.0);
        let d = s.update_companion_now_playing(&comp);
        assert!(d.any(Dirty::METADATA));
        assert!(d.any(Dirty::ARTWORK));
        assert_eq!(s.shown_artwork(), None);
        assert_eq!(s.artwork_data, None);
        assert!(s.artwork_fetch, "fetched over MRP after the join");
        assert_eq!(s.duration, Some(50.0), "replaced for the new item");
        comp.artwork_data = image(b"b");
        assert!(s.update_companion_now_playing(&comp).any(Dirty::ARTWORK));
        assert!(s.artwork_fetch);
        assert_eq!(s.artwork_data, comp.artwork_data);

        // A new item without an image while no image is shown: the fetch waits for MRP.
        s.cover = Cover::default();
        comp.title = Some("D".into());
        comp.artwork_data = None;
        let d = s.update_companion_now_playing(&comp);
        assert!(d.any(Dirty::ARTWORK));
        assert!(s.artwork_fetch);
        assert_eq!(s.artwork_data, None);

        // A shown image without an id is replaced by a new image.
        s.cover = Cover::of("image", s.item_seq);
        comp.artwork_data = image(b"b2");
        assert!(s.update_companion_now_playing(&comp).any(Dirty::ARTWORK));
        assert_eq!(s.artwork_data, comp.artwork_data);

        // No title and no state: nothing plays.
        let d = s.update_companion_now_playing(&NowPlaying::default());
        assert!(d.any(Dirty::METADATA));
        assert!(d.any(Dirty::ARTWORK));
        assert_eq!(s.title, None);
        assert_eq!(s.artwork_data, None);

        // An empty title: its image is not used.
        comp.title = Some("C".into());
        s.update_companion_now_playing(&comp);
        comp.title = Some(String::new());
        let d = s.update_companion_now_playing(&comp);
        assert!(d.any(Dirty::METADATA));
        assert_eq!(s.title, None);
        assert_eq!(s.artwork_data, None);
        assert!(!s.artwork_fetch);
        assert!(!s.update_companion_now_playing(&comp).any(Dirty::ARTWORK));
        assert_eq!(s.artwork_data, None);
    }

    #[test]
    fn companion_image_without_item() {
        let image = Some(Bytes::from_static(b"img"));
        // No title, but a state: no item starts and the image is not used.
        let mut s = Snapshot::default();
        let mut comp = NowPlaying::default();
        comp.state = Some(PlaybackState::Playing);
        comp.artwork_data.clone_from(&image);
        s.update_companion_now_playing(&comp);
        assert_eq!(s.title, None);
        assert_eq!(s.item_seq, 0);
        assert_eq!(s.artwork_data, None);

        // Same title with a known id, but no image shown: the Companion image is used.
        let mut full = NowPlaying::default();
        full.title = Some("A".into());
        full.state = Some(PlaybackState::Playing);
        full.artwork_id = Some("id".into());
        s.update_now_playing(&full);
        assert_eq!(s.item_artwork(), None);
        comp.title = Some("A".into());
        assert!(s.update_companion_now_playing(&comp).any(Dirty::ARTWORK));
        assert_eq!(s.artwork_data, image);
        assert_eq!(s.artwork_id, None);
        assert!(s.artwork_fetch);
    }

    #[test]
    fn artwork_stays_until_a_new_one_is_there() {
        let mut s = Snapshot::default();
        let mut np = NowPlaying::default();
        np.title = Some("Channel".into());
        np.artwork_id = Some("a".into());
        s.update_now_playing(&np);
        s.cover = Cover::of("shown", s.item_seq);

        let item = s.item_seq;
        np.artwork_id = None;
        assert!(s.update_now_playing(&np).any(Dirty::ARTWORK));
        assert!(s.artwork_fetch);
        assert_eq!(Some("shown"), s.artwork_url());
        assert_eq!(item, s.item_seq);

        np.title = Some("Other channel".into());
        assert!(s.update_now_playing(&np).any(Dirty::ARTWORK));
        assert_ne!(item, s.item_seq);
    }

    #[test]
    fn empty_item_has_no_artwork() {
        let mut s = Snapshot::default();
        assert!(s.item_has_no_artwork());
        s.title = Some(String::new());
        assert!(s.item_has_no_artwork());
        s.artwork_id = Some("a".into());
        assert!(!s.item_has_no_artwork());
        s.artwork_id = None;
        s.title = Some("Show".into());
        assert!(!s.item_has_no_artwork());
        // Artist or album alone is an item too, as for `item_key`.
        s.title = None;
        s.artist = Some("Artist".into());
        assert!(!s.item_has_no_artwork());
        s.artist = Some(String::new());
        s.album = Some("Album".into());
        assert!(!s.item_has_no_artwork());
        s.album = None;
        assert!(s.item_has_no_artwork());
        s.subtitle = Some("Episode".into());
        assert!(!s.item_has_no_artwork());
        s.subtitle = None;
        s.series_name = Some("Series".into());
        assert!(!s.item_has_no_artwork());
        s.series_name = Some(String::new());
        assert!(s.item_has_no_artwork());
    }

    #[test]
    fn artwork_when_only_the_subtitle_comes_and_goes() {
        let mut s = Snapshot::default();
        let mut np = NowPlaying::default();
        np.state = Some(PlaybackState::Paused);
        s.update_now_playing(&np);
        // Title, artist and album do not change, so the item stays the same.
        let item = s.item_seq;

        np.subtitle = Some("Episode".into());
        assert!(s.update_now_playing(&np).any(Dirty::ARTWORK));
        assert!(!s.item_has_no_artwork());
        assert!(s.artwork_fetch);
        assert_eq!(item, s.item_seq);
        s.cover = Cover::of("image", s.item_seq);

        np.subtitle = None;
        assert!(s.update_now_playing(&np).any(Dirty::ARTWORK));
        assert!(s.item_has_no_artwork());
        assert_eq!(item, s.item_seq);
        assert_eq!(Dirty::ARTWORK, s.clear_artwork());

        np.subtitle = Some("Episode".into());
        assert!(s.update_now_playing(&np).any(Dirty::ARTWORK));
        assert!(s.artwork_fetch);
        assert_eq!(item, s.item_seq);
        assert_eq!(Dirty::NONE, s.update_now_playing(&np));
    }

    #[test]
    fn cdn_artwork_when_only_the_subtitle_comes_and_goes() {
        let mut s = Snapshot::default();
        let mut np = NowPlaying::default();
        np.state = Some(PlaybackState::Paused);
        s.update_now_playing(&np);

        np.subtitle = Some("Episode".into());
        np.artwork_url = Some("http://cdn/a.jpg".into());
        assert!(s.update_now_playing(&np).any(Dirty::ARTWORK));
        assert_eq!(Some("http://cdn/a.jpg"), s.artwork_url());
        assert!(!s.artwork_fetch);

        // Without the item, the actor clears the image: it is not a CDN image anymore.
        np.subtitle = None;
        np.artwork_url = None;
        assert!(s.update_now_playing(&np).any(Dirty::ARTWORK));
        assert!(s.item_has_no_artwork());
        assert!(s.artwork_fetch);
    }

    #[test]
    fn item_key_needs_title_artist_or_album() {
        let mut s = Snapshot::default();
        assert!(!s.has_item_key());
        s.subtitle = Some("Episode".into());
        s.title = Some(String::new());
        assert!(!s.has_item_key());
        s.album = Some("Album".into());
        assert!(s.has_item_key());
    }

    #[test]
    fn empty_item_clears_the_image_and_a_new_item_shows_one() {
        let mut s = Snapshot::default();
        let mut np = NowPlaying::default();
        np.state = Some(PlaybackState::Paused);
        np.title = Some("Movie".into());
        np.artwork_id = Some("a".into());
        s.update_now_playing(&np);
        s.cover = Cover::of("image", s.item_seq);

        // The app closed its player: the state stays, the item is gone.
        np.title = None;
        np.artwork_id = None;
        assert!(s.update_now_playing(&np).any(Dirty::ARTWORK));
        assert!(s.item_has_no_artwork());
        // The image belongs to the item before: it does not show.
        assert_eq!(None, s.shown_artwork());
        assert_eq!(Dirty::NONE, s.clear_artwork());

        // A new item does not keep an image of the item before and asks for its own.
        np.title = Some("Other".into());
        np.artwork_id = Some("b".into());
        assert!(s.update_now_playing(&np).any(Dirty::ARTWORK));
        assert!(!s.item_has_no_artwork());
        assert!(s.artwork_fetch);
        assert!(!s.keep_artwork());
    }

    #[test]
    fn artwork_again_when_the_state_comes() {
        let mut s = Snapshot::default();
        let mut np = NowPlaying::default();
        np.title = Some("Show".into());
        np.artwork_id = Some("a".into());
        s.update_now_playing(&np);
        np.state = Some(PlaybackState::Playing);
        assert!(s.update_now_playing(&np).any(Dirty::ARTWORK));
        np.state = Some(PlaybackState::Paused);
        assert!(!s.update_now_playing(&np).any(Dirty::ARTWORK));
    }

    /// A new item from Companion with an image keeps the shown image until the actor has
    /// loaded the new one. Only if the image showed before the update and a state is known
    /// after it.
    #[test]
    fn companion_new_item_keeps_the_shown_image() {
        let mut s = Snapshot::default();
        let mut comp = NowPlaying::default();
        let next = |s: &mut Snapshot, comp: &mut NowPlaying, title: &str, image: bool| {
            s.cover = Cover::of("shown", s.item_seq);
            comp.title = Some(title.into());
            comp.artwork_data = image.then(|| Bytes::copy_from_slice(title.as_bytes()));
            s.update_companion_now_playing(comp)
        };
        // Nothing plays: the image does not show before and after.
        comp.title = Some("A".into());
        s.update_companion_now_playing(&comp);
        assert_eq!(None, s.state);
        assert!(next(&mut s, &mut comp, "B", true).any(Dirty::ARTWORK));
        assert_eq!((None, None), (s.shown_artwork(), s.artwork_hold()));

        comp.state = Some(PlaybackState::Playing);
        s.update_companion_now_playing(&comp);
        assert!(next(&mut s, &mut comp, "C", true).any(Dirty::ARTWORK));
        assert_eq!(Some("shown"), s.shown_url());
        assert_eq!(Some(ArtworkHold::Loading), s.artwork_hold());
        // A new item without an image.
        assert!(next(&mut s, &mut comp, "D", false).any(Dirty::ARTWORK));
        assert_eq!((None, None), (s.shown_artwork(), s.artwork_hold()));

        // A state before the update, none after it. The image stays hidden when the state
        // comes again.
        comp.state = None;
        assert!(next(&mut s, &mut comp, "E", true).any(Dirty::ARTWORK));
        assert_eq!((None, None), (s.shown_artwork(), s.artwork_hold()));
        comp.state = Some(PlaybackState::Playing);
        s.update_companion_now_playing(&comp);
        assert_eq!((None, None), (s.shown_artwork(), s.artwork_hold()));

        // The update with the new item and its image also brings the state: the image from
        // before did not show while nothing played.
        comp.state = None;
        s.update_companion_now_playing(&comp);
        assert_eq!(None, s.state);
        comp.state = Some(PlaybackState::Playing);
        assert!(next(&mut s, &mut comp, "F", true).any(Dirty::ARTWORK));
        assert_eq!((None, None), (s.shown_artwork(), s.artwork_hold()));
    }

    /// An empty title from Companion while the state stays known: the item changes, so the
    /// image of the item before does not show and its late load is not used.
    #[test]
    fn companion_empty_title_hides_the_image() {
        let mut s = Snapshot::default();
        let mut comp = NowPlaying::default();
        comp.title = Some("A".into());
        comp.state = Some(PlaybackState::Playing);
        comp.artwork_data = Some(Bytes::from_static(b"a"));
        s.update_companion_now_playing(&comp);
        s.cover = Cover::of("shown", s.item_seq);
        let item = s.item_seq;
        comp.title = Some(String::new());
        comp.artwork_data = None;
        let d = s.update_companion_now_playing(&comp);
        assert!(d.any(Dirty::ARTWORK), "the Remote gets the change");
        assert!(s.state.is_some());
        assert_ne!(item, s.item_seq);
        assert_eq!((None, None), (s.shown_artwork(), s.artwork_hold()));
    }

    /// An MRP item change while nothing plays: the image of the item before does not show
    /// when playback starts.
    #[test]
    fn item_change_while_nothing_plays_hides_the_older_image() {
        let mut s = Snapshot::default();
        let mut np = NowPlaying::default();
        np.title = Some("A".into());
        np.artwork_id = Some("a".into());
        np.state = Some(PlaybackState::Playing);
        s.update_now_playing(&np);
        s.cover = Cover::of("shown", s.item_seq);
        np.state = None;
        assert!(s.update_now_playing(&np).any(Dirty::ARTWORK));
        np.title = Some("B".into());
        np.artwork_id = Some("b".into());
        s.update_now_playing(&np);
        np.state = Some(PlaybackState::Playing);
        assert!(s.update_now_playing(&np).any(Dirty::ARTWORK));
        assert_eq!((None, None), (s.shown_artwork(), s.artwork_hold()));

        // While it plays, the image stays until the fetch of the next item ends.
        s.cover = Cover::of("shown", s.item_seq);
        np.title = Some("C".into());
        np.artwork_id = Some("c".into());
        assert!(s.update_now_playing(&np).any(Dirty::ARTWORK));
        assert_eq!(Some("shown"), s.shown_url());
        assert_eq!(Some(ArtworkHold::Loading), s.artwork_hold());
        assert_eq!(Dirty::ARTWORK, s.end_artwork_hold());
        assert_eq!(None, s.shown_artwork());
    }

    /// The next item has the same artwork id: the image is its image too. An image that was
    /// asked for and did not come is asked for again.
    #[test]
    fn same_artwork_id_for_the_next_item() {
        let mut s = Snapshot::default();
        let mut np = NowPlaying::default();
        np.title = Some("Track 1".into());
        np.artwork_id = Some("album".into());
        np.state = Some(PlaybackState::Playing);
        assert!(s.update_now_playing(&np).any(Dirty::ARTWORK));
        // The image did not come yet.
        np.title = Some("Track 2".into());
        assert!(s.update_now_playing(&np).any(Dirty::ARTWORK), "asked again");
        let image = ShownArtwork::Url("album".into());
        assert_eq!(Dirty::ARTWORK, s.show_artwork(image.clone()));
        assert_eq!(Dirty::NONE, s.show_artwork(image));

        np.title = Some("Track 3".into());
        assert!(!s.update_now_playing(&np).any(Dirty::ARTWORK));
        assert_eq!(Some("album"), s.artwork_url());
        assert_eq!(Some("album"), s.shown_url());

        // A new artwork id for the same item, then the next item before the image came.
        np.artwork_id = Some("single".into());
        assert!(s.update_now_playing(&np).any(Dirty::ARTWORK));
        np.title = Some("Track 4".into());
        assert!(s.update_now_playing(&np).any(Dirty::ARTWORK), "asked again");
        assert_eq!(None, s.item_artwork());
        assert_eq!(Some("album"), s.shown_url(), "until the fetch ends");
    }

    #[test]
    fn companion_artwork_after_the_item() {
        let mut s = Snapshot::default();
        let mut np = NowPlaying::default();
        np.title = Some("Show".into());
        np.artwork_id = Some("a".into());
        s.update_now_playing(&np);
        assert!(s.artwork_fetch);

        let image = Bytes::from_static(b"\xff\xd8\xff");
        np.artwork_data = Some(image.clone());
        assert_eq!(Dirty::ARTWORK, s.update_now_playing(&np));
        // The same buffer again is no change.
        np.artwork_data = Some(image);
        assert_eq!(Dirty::NONE, s.update_now_playing(&np));
        np.artwork_data = Some(Bytes::from_static(b"\x89PNG\r\n"));
        assert_eq!(Dirty::ARTWORK, s.update_now_playing(&np));
        // A lost image keeps the shown one.
        np.artwork_data = None;
        assert_eq!(Dirty::NONE, s.update_now_playing(&np));
        assert!(s.artwork_data.is_none());
    }

    #[test]
    fn same_image_compares_bytes() {
        let a = Bytes::from_static(b"img");
        assert!(same_image(&a, &a.clone()));
        assert!(same_image(&a, &Bytes::from(b"img".to_vec())));
        assert!(!same_image(&a, &Bytes::from_static(b"imh")));
        assert!(!same_image(&a, &Bytes::from_static(b"im")));
    }

    #[tokio::test]
    async fn item_artwork() {
        let [a, b, x] = ["a", "b", "x"].map(crate::test_support::artwork);
        let (a, b, x) = (a.await, b.await, x.await);
        let mut art = ItemArtwork::default();
        art.remember(1, a.clone());
        art.remember(1, a.clone());
        assert_eq!(Some(&a), art.get(1));
        // One title with two images: not used.
        art.remember(2, a);
        art.remember(2, b.clone());
        assert_eq!(None, art.get(2));
        art.remember(2, b);
        assert_eq!(None, art.get(2));
        for k in 10..10 + ItemArtwork::KEEP as u64 {
            art.remember(k, x.clone());
        }
        assert_eq!(None, art.get(1));
    }

    /// The next item comes while the load of an item runs: the hold moves to the next item.
    #[test]
    fn hold_moves_to_the_next_item_while_a_load_runs() {
        let mut s = Snapshot::default();
        let mut comp = NowPlaying::default();
        comp.title = Some("A".into());
        comp.state = Some(PlaybackState::Playing);
        s.update_companion_now_playing(&comp);
        s.cover = Cover::of("shown", s.item_seq);
        for title in ["B", "C"] {
            comp.title = Some(title.into());
            comp.artwork_data = Some(Bytes::copy_from_slice(title.as_bytes()));
            s.update_companion_now_playing(&comp);
            assert_eq!(Some("shown"), s.shown_url(), "{title}");
            assert_eq!(Some(ArtworkHold::Loading), s.artwork_hold(), "{title}");
            assert_eq!(None, s.item_artwork());
        }
        assert_eq!(Dirty::ARTWORK, s.end_artwork_hold());
        assert_eq!(None, s.shown_artwork());
    }

    #[test]
    fn short_item_passes_its_image_on_once() {
        let mut s = Snapshot {
            cover: Cover::of("logo", 1),
            item_seq: 2,
            state: Some(PlaybackState::Playing),
            prev_item_lasted: Some(Duration::from_secs(1)),
            ..Snapshot::default()
        };
        assert!(s.keep_artwork());
        assert_eq!(Dirty::ARTWORK, s.keep_short_item_artwork());
        assert_eq!(Some(ArtworkHold::ShortItem), s.artwork_hold());
        assert_eq!(Some("logo"), s.shown_url());
        assert_eq!(Dirty::NONE, s.keep_short_item_artwork());
        // The item after it does not get the image.
        s.item_seq = 3;
        assert!(!s.keep_artwork());
        assert_eq!((None, None), (s.shown_artwork(), s.artwork_hold()));
        assert_eq!(Dirty::NONE, s.keep_short_item_artwork());
        assert_eq!(None, s.shown_artwork());
        // The item before was not short.
        s.item_seq = 2;
        s.prev_item_lasted = Some(Duration::from_secs(60));
        assert!(!s.keep_artwork());
        assert_eq!(Dirty::NONE, s.keep_short_item_artwork());
        assert_eq!(None, s.shown_artwork());
    }

    /// The image shows only with a state, and only for its item or for the item of a hold.
    #[test]
    fn shown_artwork_rule() {
        let mut s = Snapshot {
            cover: Cover::of("url", 1),
            item_seq: 1,
            ..Snapshot::default()
        };
        assert_eq!(None, s.shown_artwork(), "nothing plays");
        assert_eq!(Some("url"), s.artwork_url());
        s.state = Some(PlaybackState::Paused);
        assert_eq!(Some("url"), s.shown_url());
        // An image of the item ends no hold and stays.
        assert_eq!(Dirty::NONE, s.end_artwork_hold());
        assert_eq!(Some("url"), s.shown_url());

        // The next item: only with a hold.
        s.item_seq = 2;
        assert_eq!(None, s.shown_artwork());
        for hold in [ArtworkHold::Loading, ArtworkHold::ShortItem] {
            s.cover = Cover::of("url", 1).with_hold(2, hold);
            assert_eq!(Some("url"), s.shown_url(), "{hold:?}");
            assert_eq!(Some(hold), s.artwork_hold());
            assert_eq!(None, s.item_artwork());
            // A hold of item 2 is not valid for item 3.
            s.item_seq = 3;
            assert_eq!((None, None), (s.shown_artwork(), s.artwork_hold()));
            s.item_seq = 2;
            s.state = None;
            assert_eq!(None, s.shown_artwork(), "nothing plays");
            s.state = Some(PlaybackState::Paused);
            assert_eq!(Dirty::ARTWORK, s.end_artwork_hold());
            assert_eq!(None, s.shown_artwork());
            assert_eq!(Dirty::NONE, s.end_artwork_hold());
        }

        // A new image belongs to the current item and ends the hold.
        s.cover = Cover::of("url", 1).with_hold(2, ArtworkHold::Loading);
        assert_eq!(Dirty::ARTWORK, s.show_artwork("new".into()));
        assert_eq!((Some("new"), None), (s.shown_url(), s.artwork_hold()));
        assert_eq!(Dirty::ARTWORK, s.clear_artwork());
        assert_eq!(Dirty::NONE, s.clear_artwork());
    }

    #[test]
    fn position_moves_with_rate() {
        let s = Snapshot {
            elapsed: Some(10.0),
            elapsed_timestamp: Some(100.0),
            rate: Some(1.0),
            duration: Some(20.0),
            ..Snapshot::default()
        };
        assert_eq!(Some(15.0), s.position(105.0));
        assert_eq!(Some(20.0), s.position(200.0));

        let paused = Snapshot {
            rate: Some(0.0),
            ..s
        };
        assert_eq!(Some(10.0), paused.position(105.0));
    }

    #[test]
    fn current_chapter_from_position() {
        let mut c1 = Chapter::default();
        c1.start = Some(0.0);
        let mut c2 = Chapter::default();
        c2.start = Some(60.0);
        let s = Snapshot {
            elapsed: Some(75.0),
            chapters: vec![c1, c2],
            ..Snapshot::default()
        };
        assert_eq!(Some(1), s.current_chapter(0.0));
        // A position just before a chapter start counts as in that chapter.
        let s = Snapshot {
            elapsed: Some(59.2),
            ..s
        };
        assert_eq!(Some(1), s.current_chapter(0.0));
        let s = Snapshot {
            elapsed: Some(58.9),
            ..s
        };
        assert_eq!(Some(0), s.current_chapter(0.0));
    }

    #[test]
    fn output_combinations() {
        let mut s = Snapshot {
            name: "Living Room".into(),
            own_output_uid: Some("ATV".into()),
            ..Snapshot::default()
        };
        s.set_airplay_devices(vec![
            ("B".into(), "Bedroom".into()),
            ("K".into(), "Kitchen".into()),
        ]);
        let names: Vec<_> = s.output_combos.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            vec![
                "Living Room",
                "Living Room, Bedroom",
                "Living Room, Kitchen",
                "Living Room, Bedroom, Kitchen"
            ],
            names
        );

        s.update_volume(&{
            let mut v = Volume::default();
            v.outputs = vec![
                output("ATV", "Living Room", Some(0.5)),
                output("K", "Kitchen", Some(0.3)),
            ];
            v
        });
        assert_eq!(Some(2), s.current_output_combo());
    }

    #[test]
    fn rename_updates_output_names() {
        let mut s = Snapshot {
            name: "Old".into(),
            ..Snapshot::default()
        };
        s.set_airplay_devices(vec![("K".into(), "Kitchen".into())]);
        assert_eq!(Dirty::OUTPUTS, s.set_name("New"));
        assert_eq!(Dirty::NONE, s.set_name("New"));
        let names: Vec<_> = s.output_combos.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(vec!["New", "New, Kitchen"], names);
    }

    #[test]
    fn apps_sorted_case_insensitive() {
        let app = |name: &str| AppInfo {
            bundle_id: name.into(),
            name: name.into(),
        };
        let mut s = Snapshot::default();
        s.set_apps(vec![app("b"), app("C"), app("a")]);
        let names: Vec<_> = s.apps.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(vec!["a", "b", "C"], names);
    }

    #[test]
    fn apps_with_equal_names_are_sorted_by_exact_name_then_bundle_id() {
        let app = |bundle_id: &str, name: &str| AppInfo {
            bundle_id: bundle_id.into(),
            name: name.into(),
        };
        let mut s = Snapshot::default();
        let apps = vec![
            app("z", "tv"),
            app("b", "TV"),
            app("a", "tv"),
            app("c", "Music"),
        ];
        assert_eq!(Dirty::APPS, s.set_apps(apps.clone()));
        let order: Vec<_> = s
            .apps
            .iter()
            .map(|a| (a.name.as_str(), a.bundle_id.as_str()))
            .collect();
        assert_eq!(
            vec![("Music", "c"), ("TV", "b"), ("tv", "a"), ("tv", "z")],
            order
        );
        // The same apps in another order are no change.
        assert_eq!(Dirty::NONE, s.set_apps(apps.into_iter().rev().collect()));
    }

    #[test]
    fn airplay_devices_with_equal_names_are_sorted_by_exact_name_then_id() {
        let mut s = Snapshot::default();
        let devices: Vec<(String, String)> =
            [("Z", "den"), ("B", "Den"), ("A", "den"), ("C", "attic")]
                .into_iter()
                .map(|(u, n)| (u.into(), n.into()))
                .collect();
        assert_eq!(Dirty::OUTPUTS, s.set_airplay_devices(devices.clone()));
        let order: Vec<_> = s
            .airplay_devices
            .iter()
            .map(|(u, n)| (n.as_str(), u.as_str()))
            .collect();
        assert_eq!(
            vec![("attic", "C"), ("Den", "B"), ("den", "A"), ("den", "Z")],
            order
        );
        // The same devices in another order are no change.
        assert_eq!(
            Dirty::NONE,
            s.set_airplay_devices(devices.into_iter().rev().collect())
        );
    }

    #[test]
    fn output_candidates_with_equal_names_are_sorted_by_exact_name_then_id() {
        let mut s = Snapshot {
            name: "TV".into(),
            ..Snapshot::default()
        };
        // Outputs in the group that are not on the network are also candidates.
        s.update_volume(&{
            let mut v = Volume::default();
            v.outputs = vec![output("Z", "den", Some(0.5)), output("A", "den", Some(0.5))];
            v
        });
        s.set_airplay_devices(vec![("B".into(), "Den".into())]);
        let uids: Vec<_> = s.output_combos[1..4]
            .iter()
            .map(|c| c.uids.join(","))
            .collect();
        assert_eq!(vec!["B", "A", "Z"], uids);
    }

    /// Snapshot with `count` AirPlay devices `U0`, `U1` and so on, named `D0`, `D1` and so on.
    fn with_devices(count: usize) -> Snapshot {
        let mut s = Snapshot {
            name: "TV".into(),
            own_output_uid: Some("ATV".into()),
            ..Snapshot::default()
        };
        s.set_airplay_devices(
            (0..count)
                .map(|i| (format!("U{i}"), format!("D{i}")))
                .collect(),
        );
        s
    }

    /// Volume update with the Apple TV and the given devices in the group.
    fn group(uids: &[&str]) -> Volume {
        let mut v = Volume::default();
        v.outputs = std::iter::once(output("ATV", "TV", None))
            .chain(uids.iter().map(|uid| output(uid, uid, None)))
            .collect();
        v
    }

    #[test]
    fn output_combinations_have_whole_sizes_only() {
        // Devices, then the entries and the largest group size.
        for (devices, entries, largest) in [
            (1, 2, 1),
            (4, 16, 4),
            // 1 + 6 + 15 + 20 + 15.
            (6, 57, 4),
            // 1 + 7 + 21 + 35 is the limit. The groups of 4 do not fit.
            (7, 64, 3),
            // 1 + 10 + 45. The 120 groups of 3 do not fit.
            (10, 56, 2),
            // 1 + 11. The 55 groups of 2 do not fit.
            (11, 12, 1),
            (63, 64, 1),
            // Not all single devices fit: only the Apple TV alone.
            (64, 1, 0),
        ] {
            let s = with_devices(devices);
            assert_eq!(entries, s.output_combos.len(), "{devices} devices");
            assert!(s.output_combos.len() <= MAX_COMBOS, "{devices} devices");
            let max = s.output_combos.iter().map(|c| c.uids.len()).max();
            assert_eq!(Some(largest), max, "{devices} devices");
            // Each size in the list is complete.
            for size in 0..=largest {
                let count = s
                    .output_combos
                    .iter()
                    .filter(|c| c.uids.len() == size)
                    .count();
                assert_eq!(combination_count(devices, size), count, "{devices} devices");
            }
        }
    }

    #[test]
    fn combination_counts() {
        assert_eq!(1, combination_count(0, 0));
        assert_eq!(1, combination_count(5, 0));
        assert_eq!(0, combination_count(3, 4));
        assert_eq!(10, combination_count(5, 2));
        assert_eq!(120, combination_count(10, 3));
        assert_eq!(210, combination_count(10, 4));
        assert_eq!(usize::MAX, combination_count(usize::MAX, 2));
    }

    #[test]
    fn current_group_is_always_in_the_list() {
        // Groups of 3 are not in the list of 10 devices.
        let mut s = with_devices(10);
        let dirty = s.update_volume(&group(&["U7", "U2", "U5"]));
        assert!(dirty.any(Dirty::OUTPUTS));
        assert_eq!(57, s.output_combos.len());
        assert_eq!(Some(56), s.current_output_combo());
        let current = &s.output_combos[56];
        assert_eq!("TV, D2, D5, D7", current.name);
        assert_eq!(vec!["U2", "U5", "U7"], current.uids);

        // A group that is in the list adds no entry.
        s.update_volume(&group(&["U7", "U2"]));
        assert_eq!(56, s.output_combos.len());
        let current = s.current_output_combo().expect("current");
        assert_eq!("TV, D2, D7", s.output_combos[current].name);
        s.update_volume(&group(&[]));
        assert_eq!(56, s.output_combos.len());
        assert_eq!(Some(0), s.current_output_combo());

        // A group with more devices than the largest group of the list, and with a device that
        // is not on the network.
        let mut s = with_devices(4);
        s.update_volume(&group(&["U0", "U1", "U2", "U3", "X"]));
        // 5 devices: 1 + 5 + 10 + 10 + 5, and the current group.
        assert_eq!(32, s.output_combos.len());
        assert_eq!(Some(31), s.current_output_combo());
        assert_eq!(5, s.output_combos[31].uids.len());

        // The single devices do not fit, but the current group is in the list.
        let mut s = with_devices(64);
        s.update_volume(&group(&["U9"]));
        assert_eq!(2, s.output_combos.len());
        assert_eq!(Some(1), s.current_output_combo());
        assert_eq!("TV, D9", s.output_combos[1].name);
    }

    #[test]
    fn own_output_uid_is_no_candidate() {
        // The scan can find the Apple TV while its uid is not known.
        let mut s = Snapshot {
            name: "Den".into(),
            ..Snapshot::default()
        };
        s.set_airplay_devices(vec![
            ("ATV".into(), "Den".into()),
            ("K".into(), "Kitchen".into()),
        ]);
        s.update_volume(&group(&[]));
        let names = |s: &Snapshot| -> Vec<String> {
            s.output_combos.iter().map(|c| c.name.clone()).collect()
        };
        assert_eq!(
            vec!["Den", "Den, Den", "Den, Kitchen", "Den, Den, Kitchen"],
            names(&s)
        );

        assert_eq!(Dirty::OUTPUTS, s.set_own_output_uid(Some("ATV")));
        assert_eq!(Dirty::NONE, s.set_own_output_uid(Some("ATV")));
        assert_eq!(vec!["Den", "Den, Kitchen"], names(&s));
        assert_eq!(Some(0), s.current_output_combo());

        assert_eq!(Dirty::OUTPUTS, s.set_own_output_uid(None));
        assert_eq!(None, s.own_output_uid);
        assert_eq!(4, s.output_combos.len());
    }

    #[test]
    fn global_volume_is_average() {
        let mut s = Snapshot {
            global_volume: true,
            ..Snapshot::default()
        };
        let mut v = Volume::default();
        v.level = Some(0.2);
        v.outputs = vec![output("A", "A", Some(0.4)), output("B", "B", Some(0.6))];
        s.update_volume(&v);
        assert_eq!(Some(50), s.volume_percent());
        s.global_volume = false;
        assert_eq!(Some(20), s.volume_percent());

        // HDMI CEC: the Apple TV and its own output have no level.
        s.global_volume = true;
        v.level = None;
        v.outputs = vec![output("ATV", "TV", None), output("A", "A", Some(0.4))];
        s.update_volume(&v);
        assert_eq!(Some(40), s.volume_percent());
        s.global_volume = false;
        assert_eq!(None, s.volume_percent());
        s.global_volume = true;
        v.outputs.truncate(1);
        s.update_volume(&v);
        assert_eq!(None, s.volume_percent());
    }

    #[test]
    fn output_volume_keeps_the_combinations() {
        let mut s = Snapshot::default();
        let mut v = Volume::default();
        v.outputs = vec![output("A", "A", Some(0.4)), output("B", "B", Some(0.6))];
        assert!(s.update_volume(&v).any(Dirty::OUTPUTS));
        v.outputs[1].volume = Some(0.7);
        let d = s.update_volume(&v);
        assert!(d.any(Dirty::VOLUME) && !d.any(Dirty::OUTPUTS));
        assert_eq!(Some(0.7), s.outputs[1].volume);
    }

    // The `#[proptest]` macro writes full paths that the lint finds not needed.
    #[allow(unused_qualifications)]
    mod props {
        use super::super::{ArtworkHold, Dirty, ShownArtwork, Snapshot};
        use proptest::prelude::*;
        use ratv::mrp::{NowPlaying, PlaybackState};
        use test_strategy::proptest;

        /// One step that can change the image to send.
        #[derive(Debug, Clone)]
        enum Op {
            Mrp(NowPlaying),
            Companion(NowPlaying),
            /// `show_artwork` with a URL that names the current item.
            Show,
            EndHold,
            ShortItem,
            Clear,
        }

        /// One of `values`, or none.
        fn one_of(values: &'static [&'static str]) -> impl Strategy<Value = Option<&'static str>> {
            prop::option::of(prop::sample::select(values))
        }

        /// A now playing value from small sets, so that items repeat and change often.
        fn now_playing() -> impl Strategy<Value = NowPlaying> {
            let state = prop::sample::select(&[PlaybackState::Playing, PlaybackState::Paused][..]);
            (
                one_of(&["", "A", "B"]),
                any::<bool>(),
                one_of(&["a", "b"]),
                one_of(&["http://cdn/a.jpg", "http://cdn/b.jpg"]),
                one_of(&["one", "two"]),
                prop::option::of(state),
            )
                .prop_map(|(title, artist, id, url, data, state)| {
                    let mut np = NowPlaying::default();
                    np.title = title.map(Into::into);
                    np.artist = artist.then(|| "Artist".into());
                    np.artwork_id = id.map(Into::into);
                    np.artwork_url = url.map(Into::into);
                    np.artwork_data = data.map(|d| bytes::Bytes::from_static(d.as_bytes()));
                    np.state = state;
                    np
                })
        }

        fn op() -> impl Strategy<Value = Op> {
            prop_oneof![
                3 => now_playing().prop_map(Op::Mrp),
                3 => now_playing().prop_map(Op::Companion),
                1 => Just(Op::Show),
                1 => Just(Op::EndHold),
                1 => Just(Op::ShortItem),
                1 => Just(Op::Clear),
            ]
        }

        /// The URL that `Op::Show` gives the item with the sequence `item`.
        fn item_url(item: u32) -> ShownArtwork {
            ShownArtwork::Url(format!("item {item}"))
        }

        /// A change of the image to send is always reported. The hold of a fetch or load is
        /// set only for an item that wants an image. The image of another item is sent only
        /// with a hold, or for an MRP item that follows with the same artwork id.
        #[proptest]
        fn cover_rule(#[strategy(prop::collection::vec(op(), 1..40))] ops: Vec<Op>) {
            let mut s = Snapshot::default();
            // The image that the same artwork id carried on, and the item that got it.
            let mut carried: Option<(ShownArtwork, u32)> = None;
            for op in &ops {
                let before = s.shown_artwork().cloned();
                let (own, id, item) = (s.item_artwork().cloned(), s.artwork_id.clone(), s.item_seq);
                let dirty = match op {
                    Op::Mrp(np) => s.update_now_playing(np),
                    Op::Companion(np) => s.update_companion_now_playing(np),
                    Op::Show => s.show_artwork(item_url(s.item_seq)),
                    Op::EndHold => s.end_artwork_hold(),
                    Op::ShortItem => s.keep_short_item_artwork(),
                    Op::Clear => s.clear_artwork(),
                };
                let shown = s.shown_artwork();
                prop_assert!(
                    before.as_ref() == shown || dirty.any(Dirty::ARTWORK),
                    "{op:?}: {before:?} -> {shown:?} with {dirty:?}"
                );
                prop_assert!(
                    s.artwork_hold() != Some(ArtworkHold::Loading) || s.artwork_fetch,
                    "{op:?}: a hold for an item that wants no image"
                );
                // The model: an MRP update with the next item and the same artwork id.
                if let (Op::Mrp(np), Some(own)) = (op, own)
                    && s.item_seq == item.wrapping_add(1)
                    && id.is_some()
                    && id == np.artwork_id
                {
                    carried = Some((own, s.item_seq));
                }
                if let Some(url @ ShownArtwork::Url(text)) = shown
                    && text.starts_with("item ")
                    && *url != item_url(s.item_seq)
                {
                    let carried = carried
                        .as_ref()
                        .is_some_and(|(c, at)| c == url && *at == s.item_seq);
                    prop_assert!(
                        s.artwork_hold().is_some() || carried,
                        "{op:?}: {url:?} with item {}",
                        s.item_seq
                    );
                }
            }
        }
    }
}
