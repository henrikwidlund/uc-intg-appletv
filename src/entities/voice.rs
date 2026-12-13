// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Voice assistant entity: Siri on the Apple TV.
//!
//! Siri shows its answer on the TV. No text or speech is sent back to the Remote.

use crate::config_store::DeviceConfig;
use crate::device::state::Snapshot;
use crate::entities::{EntityKind, entity_name};
use serde_json::{Map, Value};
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

/// The voice assistant entity of a device. It has no features: Siri shows its answer on the TV.
pub fn entity(cfg: &DeviceConfig) -> lib::Entity<lib::VoiceAssistant> {
    let kind = EntityKind::VoiceAssistant;
    lib::VoiceAssistant::entity(kind.entity_id(&cfg.key), entity_name(&cfg.name, kind))
        .with_audio(siri_audio())
}

/// Typed update from the attributes of [`attributes`]: the state. `None` without a known state.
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

/// Insert the state attribute: ON with Siri, OFF when connected without Siri.
pub fn attributes(s: &Snapshot, out: &mut Map<String, Value>) {
    let state = match (s.connected, s.siri) {
        (true, true) => "ON",
        (true, false) => "OFF",
        (false, _) => "UNAVAILABLE",
    };
    out.insert("state".into(), state.into());
}

#[cfg(test)]
mod tests {
    use super::attributes;
    use crate::device::state::Snapshot;
    use serde_json::{Map, json};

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
