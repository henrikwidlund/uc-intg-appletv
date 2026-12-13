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

use crate::config_store::DeviceConfig;
use crate::device::state::{Dirty, Snapshot};
use serde_json::{Map, Value};
use std::collections::HashMap;
use uc_api::EntityType;
use uc_api::intg::AvailableIntgEntity;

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

/// Build all entity definitions of an Apple TV.
pub fn definitions(cfg: &DeviceConfig) -> Vec<AvailableIntgEntity> {
    EntityKind::all()
        .map(|kind| definition(cfg, kind))
        .collect()
}

/// Build the definition of one entity.
pub fn definition(cfg: &DeviceConfig, kind: EntityKind) -> AvailableIntgEntity {
    let entity = AvailableIntgEntity {
        entity_id: kind.entity_id(&cfg.key),
        device_id: None,
        entity_type: kind.entity_type(),
        device_class: None,
        name: HashMap::from([("en".to_string(), entity_name(&cfg.name, kind))]),
        icon: None,
        description: None,
        features: None,
        area: None,
        options: None,
        attributes: None,
    };
    match kind {
        EntityKind::MediaPlayer => media_player::definition(entity),
        EntityKind::Remote => remote::definition(entity),
        EntityKind::VoiceAssistant => voice::definition(entity),
        EntityKind::Select(_) => entity,
        EntityKind::Sensor(s) => sensor::definition(entity, s),
    }
}

/// Insert the attributes of an entity that depend on the dirty groups.
pub fn attributes(
    s: &Snapshot,
    kind: EntityKind,
    dirty: Dirty,
    now: f64,
    out: &mut Map<String, Value>,
) {
    match kind {
        EntityKind::MediaPlayer => media_player::attributes(s, dirty, now, out),
        EntityKind::Remote => {
            if dirty.any(Dirty::CONNECTION | Dirty::POWER) {
                out.insert("state".into(), remote::state(s).into());
            }
        }
        EntityKind::VoiceAssistant => {
            if dirty.any(Dirty::CONNECTION) {
                voice::attributes(s, out);
            }
        }
        EntityKind::Select(k) => select::attributes(s, k, dirty, now, out),
        EntityKind::Sensor(k) => sensor::attributes(s, k, dirty, now, out),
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

/// The texts of a list attribute, for the typed updates. Items of another type are left out.
fn texts(items: Vec<Value>) -> impl Iterator<Item = String> {
    items.into_iter().filter_map(|item| match item {
        Value::String(text) => Some(text),
        _ => None,
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::config_store::KEY_LEN;
    use crate::device::state::{AppInfo, Power};
    use crate::test_support::TestDriver;
    use ratv::mrp::{MediaType, PlaybackState, RepeatMode, ShuffleMode};
    use serde_json::json;
    use ucr_integration::DeviceHandle;
    use ucr_integration::entity::{self as lib, CommandError, EntityHandle};
    use ucr_integration::voice::{VoiceError, VoiceSession};

    /// A handler that accepts each command.
    async fn accept<K: lib::EntityKind>(
        _entity: EntityHandle<K>,
        _command: K::Command,
    ) -> Result<(), CommandError> {
        Ok(())
    }

    /// Adds the typed entity `kind` of `cfg` to `device`, with handlers that accept each
    /// command.
    async fn add_typed(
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

    /// The definitions that a Remote gets from a driver with all typed entities of `cfg`.
    /// Fails the test when the library refuses an entity.
    pub(crate) async fn available_entities(cfg: &DeviceConfig) -> Vec<Value> {
        let driver = TestDriver::start(|builder| builder).await;
        let device = driver
            .handle()
            .add_device(cfg.key.clone())
            .await
            .expect("add the device");
        for kind in EntityKind::all() {
            if let Err(e) = add_typed(&device, cfg, kind).await {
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

    /// A definition with each field that is `null` left out. No features or options is the same
    /// as an empty list or map, and an option of `null` is not set.
    fn definition_fields(entity: &Value) -> Value {
        let mut fields = entity.as_object().cloned().expect("an object");
        fields.retain(|_, v| !v.is_null());
        let mut options = entity["options"].as_object().cloned().unwrap_or_default();
        options.retain(|_, v| !v.is_null());
        fields.insert("options".into(), options.into());
        fields
            .entry("features")
            .or_insert_with(|| Value::Array(Vec::new()));
        Value::Object(fields)
    }

    /// Each typed entity is accepted by the library, and a Remote gets its JSON definition. The
    /// only difference: POWER sends the `toggle` command of the remote entity.
    #[tokio::test]
    async fn typed_entities_have_the_json_definitions() {
        let cfg = crate::config_store::tests::device();
        let available = available_entities(&cfg).await;
        assert_eq!(EntityKind::all().count(), available.len());
        for kind in EntityKind::all() {
            let id = kind.entity_id(&cfg.key);
            let typed = available
                .iter()
                .find(|e| e["entity_id"] == id.as_str())
                .unwrap_or_else(|| panic!("{id} is not available"));
            let mut expected = serde_json::to_value(definition(&cfg, kind)).expect("json");
            if kind == EntityKind::Remote {
                let mapping = expected["options"]["button_mapping"]
                    .as_array_mut()
                    .expect("button mapping");
                for entry in mapping {
                    if entry["button"] == "POWER" {
                        assert_eq!("TOGGLE", entry["short_press"]["cmd_id"]);
                        entry["short_press"]["cmd_id"] = "remote.toggle".into();
                    }
                }
            }
            assert_eq!(
                definition_fields(&expected),
                definition_fields(typed),
                "{id}"
            );
        }
    }

    /// The typed attributes of the update for `kind` from `attrs`.
    fn typed_attributes(kind: EntityKind, attrs: Map<String, Value>) -> Option<Map<String, Value>> {
        use lib::EntityKind as _;
        match kind {
            EntityKind::MediaPlayer => {
                media_player::update(attrs).map(lib::MediaPlayer::attributes)
            }
            EntityKind::Remote => remote::update(attrs).map(lib::Remote::attributes),
            EntityKind::VoiceAssistant => voice::update(attrs).map(lib::VoiceAssistant::attributes),
            EntityKind::Select(_) => select::update(attrs).map(lib::Select::attributes),
            EntityKind::Sensor(_) => sensor::update(attrs).map(lib::Sensor::attributes),
        }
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

    /// The typed update of each entity has all attributes of the actor output, besides the
    /// `null` volume, mute and position time of the media player: the library has no `null`
    /// for them. Snapshots with values, off, and not connected.
    #[test]
    fn typed_updates_keep_the_attributes() {
        let off = Snapshot {
            power: Power::Off,
            ..full_snapshot()
        };
        let disconnected = Snapshot::default();
        for (name, s) in [
            ("full", full_snapshot()),
            ("off", off),
            ("disconnected", disconnected),
        ] {
            for kind in EntityKind::all() {
                let mut attrs = Map::new();
                attributes(&s, kind, Dirty::ALL, 105.0, &mut attrs);
                assert!(!attrs.is_empty(), "{name} {kind:?}");
                let mut expected = attrs.clone();
                if kind == EntityKind::MediaPlayer {
                    expected.retain(|_, v| !v.is_null());
                }
                assert_eq!(
                    Some(expected),
                    typed_attributes(kind, attrs),
                    "{name} {kind:?}"
                );
            }
        }
    }

    /// Each state of the entity kinds of the library: a state of the kind keeps its text in the
    /// typed update, another state gives no update.
    #[test]
    fn each_state_of_each_kind() {
        const ALL: [&str; 8] = [
            "ON",
            "OFF",
            "PLAYING",
            "PAUSED",
            "STANDBY",
            "BUFFERING",
            "UNAVAILABLE",
            "UNKNOWN",
        ];
        for kind in EntityKind::all() {
            let states: &[&str] = match kind {
                EntityKind::MediaPlayer => &ALL,
                EntityKind::Remote | EntityKind::VoiceAssistant => {
                    &["ON", "OFF", "UNAVAILABLE", "UNKNOWN"]
                }
                EntityKind::Select(_) | EntityKind::Sensor(_) => &["ON", "UNAVAILABLE", "UNKNOWN"],
            };
            for state in ALL {
                let attrs = json!({ "state": state }).as_object().cloned();
                let attrs = attrs.expect("object");
                let expected = states.contains(&state).then(|| attrs.clone());
                assert_eq!(expected, typed_attributes(kind, attrs), "{kind:?} {state}");
            }
        }
    }

    /// Items of a list attribute that are no text are left out.
    #[test]
    fn list_items_that_are_no_text_are_left_out() {
        let mixed = json!(["a", 1, null, ["b"], "c"]);
        for (kind, name) in [
            (EntityKind::MediaPlayer, "source_list"),
            (EntityKind::MediaPlayer, "sound_mode_list"),
            (EntityKind::Select(SelectKind::App), "options"),
        ] {
            let attrs = json!({ name: mixed }).as_object().cloned();
            let expected = json!({ name: ["a", "c"] }).as_object().cloned();
            assert_eq!(
                expected,
                typed_attributes(kind, attrs.expect("object")),
                "{name}"
            );
        }
    }

    /// No attributes, or only attributes that are left out, give no update.
    #[test]
    fn empty_attributes_give_no_update() {
        for kind in EntityKind::all() {
            assert_eq!(None, typed_attributes(kind, Map::new()), "{kind:?}");
            let unknown = json!({ "state": "SOMETHING", "other": 1 });
            let unknown = unknown.as_object().cloned().expect("object");
            assert_eq!(None, typed_attributes(kind, unknown), "{kind:?}");
        }
        let nulls = json!({ "volume": null, "muted": null, "media_position_updated_at": null });
        let nulls = nulls.as_object().cloned().expect("object");
        assert_eq!(None, media_player::update(nulls));
    }

    /// A sensor without a value reports "no value". A select with no options reports an empty
    /// list and an empty current option.
    #[test]
    fn sensor_without_value_and_select_without_options() {
        let attrs = |v: Value| v.as_object().cloned().expect("object");
        assert_eq!(
            Some(lib::SensorUpdate::new().no_value()),
            sensor::update(attrs(json!({ "value": null })))
        );
        assert_eq!(
            Some(lib::SensorUpdate::new().value("")),
            sensor::update(attrs(json!({ "value": "" })))
        );
        assert_eq!(
            Some(
                lib::SelectUpdate::new()
                    .options(Vec::<String>::new())
                    .current_option("")
            ),
            select::update(attrs(json!({ "options": [], "current_option": "" })))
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
        let build = |kind, dirty| {
            let mut out = Map::new();
            attributes(&s, kind, dirty, 0.0, &mut out);
            out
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
            assert!(build(EntityKind::Remote, group).is_empty());
            assert!(build(EntityKind::VoiceAssistant, group).is_empty());
        }
        assert!(build(EntityKind::Remote, Dirty::NONE).is_empty());
        assert!(build(EntityKind::VoiceAssistant, Dirty::NONE).is_empty());
        assert!(build(EntityKind::VoiceAssistant, Dirty::POWER).is_empty());

        for dirty in [Dirty::CONNECTION, Dirty::POWER, Dirty::ALL] {
            let out = build(EntityKind::Remote, dirty);
            assert_eq!(Some(&Value::from("ON")), out.get("state"));
            assert_eq!(1, out.len());
        }
        for dirty in [Dirty::CONNECTION, Dirty::ALL] {
            let mut expected = Map::new();
            voice::attributes(&s, &mut expected);
            assert!(!expected.is_empty());
            assert_eq!(expected, build(EntityKind::VoiceAssistant, dirty));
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

        /// Entity types, and one that is not used.
        const TYPES: &[&str] = &[
            "media_player",
            "remote",
            "voice_assistant",
            "select",
            "sensor",
            "light",
        ];

        /// A type with no, one or two parts after it, or any text.
        fn id() -> impl Strategy<Value = String> {
            prop_oneof![
                (prop::sample::select(TYPES), "(\\.\\w{0,4}(\\.\\w{0,16})?)?")
                    .prop_map(|(ty, rest)| format!("{ty}{rest}")),
                any::<String>(),
            ]
        }

        /// Ids with known and unknown types, with and without a suffix, and any text: no panic.
        #[proptest]
        fn parse_never_panics(#[strategy(id())] id: String) {
            let _ = EntityKind::parse(&id);
        }
    }
}
