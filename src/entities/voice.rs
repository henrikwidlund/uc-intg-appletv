// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Voice assistant entity: Siri on the Apple TV.
//!
//! Siri shows its answer on the TV. No text or speech is sent back to the Remote.

use crate::config_store::DeviceConfig;
use crate::device::state::Snapshot;
use crate::entities::{EntityKind, entity_name, media_player};
use crate::errors::ServiceError;
use serde_json::{Map, Value};
use uc_api::intg::AvailableIntgEntity;
use uc_api::{AudioConfiguration, SampleFormat, VoiceAssistantEntityOptions};
use ucr_integration::entity as lib;
use ucr_integration::voice::AudioConfig;

/// Sample rate of the voice audio stream. Siri needs 16 kHz.
pub const VOICE_SAMPLE_RATE: u32 = 16_000;

/// The audio that Siri takes: 16 kHz mono audio with signed 16-bit samples.
pub fn siri_audio() -> AudioConfig {
    AudioConfig::new(
        1,
        VOICE_SAMPLE_RATE,
        ucr_integration::voice::SampleFormat::I16,
    )
}

/// The voice assistant entity of a device, for `ucr-integration`. It has no features: Siri
/// shows its answer on the TV.
#[cfg_attr(not(test), allow(dead_code))]
pub fn entity(cfg: &DeviceConfig) -> lib::Entity<lib::VoiceAssistant> {
    let kind = EntityKind::VoiceAssistant;
    lib::VoiceAssistant::entity(kind.entity_id(&cfg.key), entity_name(&cfg.name, kind))
        .with_audio(siri_audio())
}

/// Typed update from the attributes of [`attributes`]: the state. `None` without a known state.
#[cfg_attr(not(test), allow(dead_code))]
pub fn update(attrs: Map<String, Value>) -> Option<lib::VoiceAssistantUpdate> {
    use lib::VoiceAssistantState as S;
    let state = match attrs.get("state")?.as_str()? {
        "ON" => S::On,
        "OFF" => S::Off,
        "UNAVAILABLE" => S::Unavailable,
        "UNKNOWN" => S::Unknown,
        _ => return None,
    };
    Some(lib::VoiceAssistantUpdate::new().state(state))
}

pub fn definition(mut entity: AvailableIntgEntity) -> AvailableIntgEntity {
    entity.features = Some(Vec::new());
    let options = VoiceAssistantEntityOptions {
        audio_cfg: Some(AudioConfiguration {
            channels: 1,
            sample_rate: VOICE_SAMPLE_RATE,
            sample_format: SampleFormat::I16,
        }),
        profiles: None,
        preferred_profile: None,
    };
    if let Ok(Value::Object(map)) = serde_json::to_value(options) {
        entity.options = Some(map);
    }
    entity
}

/// Insert the state attribute: ON with Siri, OFF when connected without Siri.
pub fn attributes(s: &Snapshot, out: &mut Map<String, Value>) {
    let state = match (s.connected, s.siri) {
        (true, true) => "ON",
        (true, false) => "OFF",
        (false, _) => "UNAVAILABLE",
    };
    out.insert("state".into(), state.into());
}

/// The `session_id` parameter of a voice command.
pub fn session_id(params: Option<&Map<String, Value>>) -> Result<u32, ServiceError> {
    media_player::param(params, "session_id")?
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
        .ok_or_else(|| media_player::invalid_param("session_id"))
}

#[cfg(test)]
mod tests {
    use super::{attributes, session_id};
    use crate::device::state::Snapshot;
    use crate::errors::ServiceError;
    use serde_json::{Map, Value, json};

    /// A missing `session_id` and one with a wrong type or value give different texts.
    #[test]
    fn session_id_missing_or_invalid() {
        let id = |v: Value| session_id(v.as_object());
        let missing = Err(ServiceError::BadRequest(
            "Missing parameter: session_id".into(),
        ));
        let invalid = Err(ServiceError::BadRequest(
            "Invalid parameter: session_id".into(),
        ));
        assert_eq!(missing, session_id(None));
        assert_eq!(missing, id(json!({})));
        assert_eq!(Ok(5), id(json!({ "session_id": 5 })));
        for bad in [
            json!("5"),
            json!(-1),
            json!(u64::from(u32::MAX) + 1),
            Value::Null,
        ] {
            assert_eq!(invalid, id(json!({ "session_id": bad })));
        }
    }

    #[test]
    fn off_without_siri_unavailable_without_connection() {
        let mut s = Snapshot {
            connected: true,
            siri: true,
            ..Snapshot::default()
        };
        let mut out = Map::new();
        attributes(&s, &mut out);
        assert_eq!(Some(&json!("ON")), out.get("state"));

        s.siri = false;
        attributes(&s, &mut out);
        assert_eq!(Some(&json!("OFF")), out.get("state"));

        s.connected = false;
        attributes(&s, &mut out);
        assert_eq!(Some(&json!("UNAVAILABLE")), out.get("state"));
    }

    #[test]
    fn typed_update_has_the_state() {
        use super::{lib, update};
        for (text, state) in [
            ("ON", lib::VoiceAssistantState::On),
            ("OFF", lib::VoiceAssistantState::Off),
            ("UNAVAILABLE", lib::VoiceAssistantState::Unavailable),
            ("UNKNOWN", lib::VoiceAssistantState::Unknown),
        ] {
            let attrs = json!({ "state": text }).as_object().cloned();
            assert_eq!(
                Some(lib::VoiceAssistantUpdate::new().state(state)),
                update(attrs.expect("object"))
            );
        }
        assert_eq!(None, update(Map::new()));
    }
}
