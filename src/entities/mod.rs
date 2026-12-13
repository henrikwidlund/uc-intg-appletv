// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Entities of one Apple TV: ids, definitions, attributes and command mapping.
//!
//! Entity ids have the form `<type>.<key>[.<suffix>]`. The key is 12 characters, so the longest
//! id is 34 characters, below the limit of 36.

pub mod command;
pub mod media_player;
pub mod remote;
pub mod select;
pub mod sensor;
pub mod voice;

use crate::device::state::{Dirty, Snapshot};
use uc_api::EntityType;
use ucr_integration::entity as lib;

/// Longest entity id that this driver makes. A rule of this driver, not a limit of the Remote.
#[cfg(test)]
pub const MAX_ENTITY_ID_LEN: usize = 36;

/// Select entities of an Apple TV.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, strum::AsRefStr, strum::EnumString, strum::VariantArray,
)]
#[strum(serialize_all = "snake_case")]
pub enum SelectKind {
    App,
    AudioOutput,
    AudioLanguage,
    Subtitles,
    Account,
    Chapter,
    UpNext,
    PlaybackSpeed,
    Shuffle,
    Repeat,
}

/// Sensor entities of an Apple TV.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, strum::AsRefStr, strum::EnumString, strum::VariantArray,
)]
#[strum(serialize_all = "snake_case")]
pub enum SensorKind {
    App,
    AudioOutput,
    AudioLanguage,
    Subtitles,
    PlaybackSpeed,
    Shuffle,
    Repeat,
    Episode,
    Genre,
    ContentRating,
    AudioFormat,
    IsLive,
    VolumeControl,
}

/// Entity of an Apple TV.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntityKind {
    MediaPlayer,
    Remote,
    VoiceAssistant,
    Select(SelectKind),
    Sensor(SensorKind),
}

impl EntityKind {
    /// Every entity of one Apple TV.
    pub fn all() -> impl Iterator<Item = Self> {
        use strum::VariantArray;
        [Self::MediaPlayer, Self::Remote, Self::VoiceAssistant]
            .into_iter()
            .chain(SelectKind::VARIANTS.iter().copied().map(Self::Select))
            .chain(SensorKind::VARIANTS.iter().copied().map(Self::Sensor))
    }

    pub const fn entity_type(self) -> EntityType {
        match self {
            Self::MediaPlayer => EntityType::MediaPlayer,
            Self::Remote => EntityType::Remote,
            Self::VoiceAssistant => EntityType::VoiceAssistant,
            Self::Select(_) => EntityType::Select,
            Self::Sensor(_) => EntityType::Sensor,
        }
    }

    /// Build the entity id for a device key.
    pub fn entity_id(self, key: &str) -> String {
        let mut id = String::new();
        self.write_entity_id(key, &mut id);
        id
    }

    /// Append the entity id for a device key to `out`.
    pub fn write_entity_id(self, key: &str, out: &mut String) {
        use std::fmt::Write;
        let ty = self.entity_type();
        let _ = match self {
            Self::MediaPlayer | Self::Remote | Self::VoiceAssistant => write!(out, "{ty}.{key}"),
            Self::Select(s) => write!(out, "{ty}.{key}.{}", s.as_ref()),
            Self::Sensor(s) => write!(out, "{ty}.{key}.{}", s.as_ref()),
        };
    }

    /// Parse an entity id into the device key and the entity kind.
    #[cfg(test)]
    pub fn parse(entity_id: &str) -> Option<(&str, Self)> {
        let mut parts = entity_id.splitn(3, '.');
        let ty = parts.next()?;
        let key = parts.next()?;
        let suffix = parts.next();
        let kind = match (ty, suffix) {
            ("media_player", None) => Self::MediaPlayer,
            ("remote", None) => Self::Remote,
            ("voice_assistant", None) => Self::VoiceAssistant,
            ("select", Some(s)) => Self::Select(s.parse().ok()?),
            ("sensor", Some(s)) => Self::Sensor(s.parse().ok()?),
            _ => return None,
        };
        Some((key, kind))
    }
}

/// Changed attributes of one entity. The media player change goes through the position
/// pre-filter of the link, the others are updates of the library.
#[derive(Debug, PartialEq)]
pub enum Change {
    MediaPlayer(media_player::PlayerChange),
    Remote(lib::RemoteUpdate),
    VoiceAssistant(lib::VoiceAssistantUpdate),
    Select(SelectKind, lib::SelectUpdate),
    Sensor(SensorKind, lib::SensorUpdate),
}

/// The attributes of an entity that depend on the dirty groups. `None` if none of them changed.
pub fn change(s: &Snapshot, kind: EntityKind, dirty: Dirty, now: f64) -> Option<Change> {
    match kind {
        EntityKind::MediaPlayer => media_player::change(s, dirty, now).map(Change::MediaPlayer),
        EntityKind::Remote => dirty
            .any(Dirty::CONNECTION | Dirty::POWER)
            .then(|| Change::Remote(remote::state(s).into())),
        EntityKind::VoiceAssistant => dirty
            .any(Dirty::CONNECTION)
            .then(|| Change::VoiceAssistant(voice::state(s).into())),
        EntityKind::Select(k) => select::update(s, k, dirty, now).map(|u| Change::Select(k, u)),
        EntityKind::Sensor(k) => sensor::update(s, k, dirty, now).map(|u| Change::Sensor(k, u)),
    }
}

const fn entity_name_suffix(kind: EntityKind) -> &'static str {
    match kind {
        EntityKind::MediaPlayer => "",
        EntityKind::Remote => "Remote",
        EntityKind::VoiceAssistant => "Siri",
        EntityKind::Select(s) => match s {
            SelectKind::App => "App",
            SelectKind::AudioOutput => "Audio output",
            SelectKind::AudioLanguage => "Audio language",
            SelectKind::Subtitles => "Subtitles",
            SelectKind::Account => "Account",
            SelectKind::Chapter => "Chapter",
            SelectKind::UpNext => "Up Next",
            SelectKind::PlaybackSpeed => "Playback speed",
            SelectKind::Shuffle => "Shuffle",
            SelectKind::Repeat => "Repeat",
        },
        EntityKind::Sensor(s) => match s {
            SensorKind::App => "App",
            SensorKind::AudioOutput => "Audio output",
            SensorKind::AudioLanguage => "Audio language",
            SensorKind::Subtitles => "Subtitles",
            SensorKind::PlaybackSpeed => "Playback speed",
            SensorKind::Shuffle => "Shuffle",
            SensorKind::Repeat => "Repeat",
            SensorKind::Episode => "Episode",
            SensorKind::Genre => "Genre",
            SensorKind::ContentRating => "Content rating",
            SensorKind::AudioFormat => "Audio format",
            SensorKind::IsLive => "Live",
            SensorKind::VolumeControl => "Volume control",
        },
    }
}

/// Name of an entity: the device name, then the name of the entity kind.
pub fn entity_name(device: &str, kind: EntityKind) -> String {
    let suffix = entity_name_suffix(kind);
    if suffix.is_empty() {
        device.to_string()
    } else {
        format!("{device} {suffix}")
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::config_store::{DeviceConfig, KEY_LEN};
    use crate::device::state::{AppInfo, Power};
    use crate::test_support::TestDriver;
    use ratv::mrp::{MediaType, PlaybackState, RepeatMode, ShuffleMode};
    use serde_json::{Map, Value, json};
    use ucr_integration::DeviceHandle;
    use ucr_integration::entity::{CommandError, EntityHandle};
    use ucr_integration::voice::{VoiceError, VoiceSession};

    /// A handler that accepts each command.
    async fn accept<K: lib::EntityKind>(
        _entity: EntityHandle<K>,
        _command: K::Command,
    ) -> Result<(), CommandError> {
        Ok(())
    }

    /// Adds the entity `kind` of `cfg` to `device`, with handlers that accept each
    /// command.
    async fn add_entity(
        device: &DeviceHandle,
        cfg: &DeviceConfig,
        kind: EntityKind,
    ) -> Result<(), ucr_integration::Error> {
        match kind {
            EntityKind::MediaPlayer => device
                .add_entity(media_player::entity(cfg), accept::<lib::MediaPlayer>)
                .await
                .map(drop),
            EntityKind::Remote => device
                .add_entity(remote::entity(cfg), accept::<lib::Remote>)
                .await
                .map(drop),
            EntityKind::VoiceAssistant => device
                .add_voice_assistant(voice::entity(cfg), |_session: VoiceSession| async {
                    Ok::<(), VoiceError>(())
                })
                .await
                .map(drop),
            EntityKind::Select(k) => device
                .add_entity(select::entity(cfg, k), accept::<lib::Select>)
                .await
                .map(drop),
            EntityKind::Sensor(k) => device
                .add_entity(sensor::entity(cfg, k), lib::NoCommands)
                .await
                .map(drop),
        }
    }

    /// The definitions that a Remote gets from a driver with all entities of `cfg`.
    /// Fails the test when the library refuses an entity.
    pub(crate) async fn available_entities(cfg: &DeviceConfig) -> Vec<Value> {
        let driver = TestDriver::start().await;
        let device = driver
            .handle()
            .add_device(cfg.key.clone())
            .await
            .expect("add the device");
        for kind in EntityKind::all() {
            if let Err(e) = add_entity(&device, cfg, kind).await {
                panic!("{kind:?} is refused: {e}");
            }
        }
        let mut remote = driver.remote().await;
        let answer = remote
            .request("get_available_entities", None)
            .await
            .expect("an answer");
        remote.close().await;
        driver.stop().await.expect("a clean stop");
        assert_eq!(200, answer["code"], "{answer}");
        answer["msg_data"]["available_entities"]
            .as_array()
            .expect("available entities")
            .clone()
    }

    /// Each entity is accepted by the library, with its id, type, name, features, device class and
    /// options.
    #[tokio::test]
    async fn entities_are_accepted() {
        let cfg = crate::config_store::tests::device();
        let available = available_entities(&cfg).await;
        assert_eq!(EntityKind::all().count(), available.len());
        for kind in EntityKind::all() {
            let id = kind.entity_id(&cfg.key);
            let typed = available
                .iter()
                .find(|e| e["entity_id"] == id.as_str())
                .unwrap_or_else(|| panic!("{id} is not available"));
            assert_eq!(kind.entity_type().as_ref(), typed["entity_type"], "{id}");
            assert_eq!(entity_name(&cfg.name, kind), typed["name"]["en"], "{id}");
            let expected = definition(kind);
            for (key, value) in expected.as_object().expect("map") {
                assert_eq!(*value, typed[key], "{id} {key}");
            }
        }
    }

    /// The features, device class and options that a Remote gets for `kind`. The `remote` tests
    /// check the options of the remote entity.
    fn definition(kind: EntityKind) -> Value {
        use strum::VariantArray;
        let simple: Vec<&str> = media_player::SimpleCommand::VARIANTS
            .iter()
            .map(AsRef::as_ref)
            .collect();
        match kind {
            EntityKind::MediaPlayer => json!({
                "device_class": "tv",
                "features": [
                    "on_off", "toggle", "play_pause", "stop", "next", "previous", "fast_forward",
                    "rewind", "seek", "repeat", "shuffle", "media_duration", "media_position",
                    "media_title", "media_artist", "media_album", "media_image_url", "media_type",
                    "home", "menu", "context_menu", "guide", "dpad", "channel_switcher",
                    "select_source", "select_sound_mode", "audio_track", "subtitle", "play_media",
                    "browse_media", "volume", "volume_up_down", "mute_toggle", "mute", "unmute",
                ],
                "options": { "simple_commands": simple, "stable_id_support": 1 },
            }),
            EntityKind::Remote => json!({ "features": ["send_cmd", "on_off", "toggle"] }),
            EntityKind::VoiceAssistant => json!({
                "features": [],
                "options": {
                    "audio_cfg": { "channels": 1, "sample_format": "I16", "sample_rate": 16000 },
                },
            }),
            EntityKind::Select(_) => {
                json!({ "features": [], "device_class": null, "options": null })
            }
            EntityKind::Sensor(SensorKind::IsLive | SensorKind::VolumeControl) => {
                json!({ "features": [], "device_class": "binary", "options": null })
            }
            EntityKind::Sensor(_) => {
                json!({ "features": [], "device_class": "custom", "options": null })
            }
        }
    }

    /// The attributes that the library sends for `change`. The media player change does not go
    /// through the position pre-filter: a position without a time is sent without a time.
    fn wire(change: Change) -> Map<String, Value> {
        use lib::EntityKind as _;
        match change {
            Change::MediaPlayer(c) => lib::MediaPlayer::attributes(c.into_update()),
            Change::Remote(u) => lib::Remote::attributes(u),
            Change::VoiceAssistant(u) => lib::VoiceAssistant::attributes(u),
            Change::Select(_, u) => lib::Select::attributes(u),
            Change::Sensor(_, u) => lib::Sensor::attributes(u),
        }
    }

    /// [`wire`] of the change of `kind`. Empty without a change.
    fn build(s: &Snapshot, kind: EntityKind, dirty: Dirty, now: f64) -> Map<String, Value> {
        change(s, kind, dirty, now).map_or_default(wire)
    }

    /// A snapshot with a value in each group.
    fn full_snapshot() -> Snapshot {
        let mut s = Snapshot {
            connected: true,
            siri: true,
            power: Power::On,
            name: "Den".into(),
            state: Some(PlaybackState::Playing),
            title: Some("Song".into()),
            artist: Some("Band".into()),
            album: Some("Album".into()),
            genre: Some("Pop".into()),
            media_type: Some(MediaType::Audio),
            duration: Some(200.0),
            elapsed: Some(10.0),
            elapsed_timestamp: Some(100.0),
            rate: Some(1.0),
            supported_rates: vec![1.0, 2.0],
            shuffle: Some(ShuffleMode::Songs),
            repeat: Some(RepeatMode::All),
            volume_level: Some(0.5),
            muted: Some(false),
            volume_available: Some(true),
            artwork_url: Some("http://192.0.2.1:10001/artwork/KEY/1.jpg".into()),
            ..Snapshot::default()
        };
        s.set_apps(vec![
            AppInfo {
                bundle_id: "music".into(),
                name: "Music".into(),
            },
            AppInfo {
                bundle_id: "tv".into(),
                name: "TV".into(),
            },
        ]);
        s.app = Some("music".into());
        s
    }

    /// Each entity has a change for all groups, with the state and, for selects and sensors,
    /// all their attributes: with values, off, and not connected.
    #[test]
    fn each_entity_has_a_change_for_all_groups() {
        let off = Snapshot {
            power: Power::Off,
            ..full_snapshot()
        };
        for (name, s) in [
            ("full", full_snapshot()),
            ("off", off),
            ("disconnected", Snapshot::default()),
        ] {
            for kind in EntityKind::all() {
                let attrs = build(&s, kind, Dirty::ALL, 105.0);
                let keys: &[&str] = match kind {
                    EntityKind::Select(_) => &["state", "current_option", "options"],
                    EntityKind::Sensor(_) => &["state", "value"],
                    _ => &["state"],
                };
                for key in keys {
                    assert!(attrs.contains_key(*key), "{name} {kind:?} {key}");
                }
            }
        }
    }

    /// The attributes of the media player for all groups, as the library sends them.
    #[test]
    fn media_player_attributes() {
        let attrs = build(&full_snapshot(), EntityKind::MediaPlayer, Dirty::ALL, 105.0);
        let expected = json!({
            "state": "PLAYING",
            "volume": 50,
            "muted": false,
            "media_title": "Song",
            "media_artist": "Band",
            "media_album": "Album",
            "media_type": "music",
            "media_duration": 200,
            "media_position": 15,
            "media_position_updated_at": "2001-01-01T00:01:45.000000+00:00",
            "media_image_url": "http://192.0.2.1:10001/artwork/KEY/1.jpg",
            "source_list": ["Music", "TV"],
            "source": "Music",
            "sound_mode_list": [],
            "sound_mode": "",
            "repeat": "ALL",
            "shuffle": true,
        });
        assert_eq!(expected, Value::Object(attrs));

        // Off: the media attributes are empty, the length and the position are 0.
        let off = Snapshot {
            power: Power::Off,
            ..full_snapshot()
        };
        let attrs = build(&off, EntityKind::MediaPlayer, Dirty::ALL, 105.0);
        for (key, value) in [
            ("state", json!("OFF")),
            ("media_title", json!("")),
            ("media_artist", json!("")),
            ("media_album", json!("")),
            ("media_type", json!("")),
            ("media_image_url", json!("")),
            ("media_duration", json!(0)),
            ("media_position", json!(0)),
        ] {
            assert_eq!(Some(&value), attrs.get(key), "{key}");
        }
        assert!(!attrs.contains_key("media_position_updated_at"));
    }

    /// No dirty group gives no change. Unknown volume and mute give no change: the library has
    /// no `null` for them.
    #[test]
    fn no_change_without_attributes() {
        let s = full_snapshot();
        for kind in EntityKind::all() {
            assert_eq!(None, change(&s, kind, Dirty::NONE, 0.0), "{kind:?}");
        }
        let unknown = Snapshot {
            volume_level: None,
            muted: None,
            ..full_snapshot()
        };
        assert_eq!(
            None,
            change(&unknown, EntityKind::MediaPlayer, Dirty::VOLUME, 0.0)
        );
    }

    /// A sensor without a value reports "no value". A select with no options reports an empty
    /// list and an empty current option.
    #[test]
    fn sensor_without_value_and_select_without_options() {
        let s = Snapshot::default();
        let volume = SensorKind::VolumeControl;
        assert_eq!(
            Some(Change::Sensor(volume, lib::SensorUpdate::new().no_value())),
            change(&s, EntityKind::Sensor(volume), Dirty::VOLUME, 0.0)
        );
        let genre = SensorKind::Genre;
        assert_eq!(
            Some(Change::Sensor(genre, lib::SensorUpdate::new().value(""))),
            change(&s, EntityKind::Sensor(genre), Dirty::METADATA, 0.0)
        );
        let speed = SelectKind::PlaybackSpeed;
        let expected = lib::SelectUpdate::new()
            .current_option("")
            .options(Vec::<String>::new());
        assert_eq!(
            Some(Change::Select(speed, expected)),
            change(&s, EntityKind::Select(speed), Dirty::RATES, 0.0)
        );
    }

    #[test]
    fn entity_ids_fit_the_limit() {
        let key = "A".repeat(KEY_LEN);
        for kind in EntityKind::all() {
            let id = kind.entity_id(&key);
            assert!(id.len() <= MAX_ENTITY_ID_LEN, "{id} is too long");
            assert!(
                id.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)),
                "{id}"
            );
        }
    }

    #[test]
    fn entity_id_round_trip() {
        for kind in EntityKind::all() {
            let id = kind.entity_id("AABBCCDDEEFF");
            assert_eq!(Some(("AABBCCDDEEFF", kind)), EntityKind::parse(&id), "{id}");
        }
    }

    #[test]
    fn invalid_entity_ids() {
        assert_eq!(None, EntityKind::parse("media_player"));
        assert_eq!(None, EntityKind::parse("select.KEY"));
        assert_eq!(None, EntityKind::parse("select.KEY.unknown"));
        assert_eq!(None, EntityKind::parse("remote.KEY.app"));
        assert_eq!(None, EntityKind::parse("light.KEY"));
    }

    #[test]
    fn remote_and_voice_attributes_follow_their_groups() {
        let s = Snapshot {
            connected: true,
            ..Snapshot::default()
        };
        // All groups besides `CONNECTION` and `POWER`.
        let groups = [
            Dirty::PLAYBACK,
            Dirty::METADATA,
            Dirty::POSITION,
            Dirty::ARTWORK,
            Dirty::VOLUME,
            Dirty::APPS,
            Dirty::OUTPUTS,
            Dirty::LANGUAGES,
            Dirty::CHAPTERS,
            Dirty::QUEUE,
            Dirty::RATE,
            Dirty::SHUFFLE_REPEAT,
            Dirty::ACCOUNTS,
            Dirty::CHAPTER,
            Dirty::APP,
            Dirty::LANGUAGE,
            Dirty::RATES,
            Dirty::DURATION,
        ];
        for group in groups {
            assert_eq!(None, change(&s, EntityKind::Remote, group, 0.0));
            assert_eq!(None, change(&s, EntityKind::VoiceAssistant, group, 0.0));
        }
        assert_eq!(None, change(&s, EntityKind::Remote, Dirty::NONE, 0.0));
        assert_eq!(
            None,
            change(&s, EntityKind::VoiceAssistant, Dirty::NONE, 0.0)
        );
        assert_eq!(
            None,
            change(&s, EntityKind::VoiceAssistant, Dirty::POWER, 0.0)
        );

        for dirty in [Dirty::CONNECTION, Dirty::POWER, Dirty::ALL] {
            let expected = lib::RemoteUpdate::new().state(lib::RemoteState::On);
            assert_eq!(
                Some(Change::Remote(expected)),
                change(&s, EntityKind::Remote, dirty, 0.0)
            );
        }
        for dirty in [Dirty::CONNECTION, Dirty::ALL] {
            let expected = lib::VoiceAssistantUpdate::new().state(lib::VoiceAssistantState::Off);
            assert_eq!(
                Some(Change::VoiceAssistant(expected)),
                change(&s, EntityKind::VoiceAssistant, dirty, 0.0)
            );
        }
    }

    // The `#[proptest]` macro writes paths that the lint finds too long.
    #[allow(unused_qualifications)]
    mod props {
        use super::super::EntityKind;
        use proptest::prelude::*;
        use test_strategy::proptest;

        /// An entity id gives back its device key and kind.
        #[proptest]
        fn entity_id_round_trip(#[strategy("[A-Za-z0-9_-]{1,20}")] key: String) {
            for kind in EntityKind::all() {
                let id = kind.entity_id(&key);
                prop_assert_eq!(Some((key.as_str(), kind)), EntityKind::parse(&id));
            }
        }
    }
}
