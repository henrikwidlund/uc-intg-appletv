// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Voice assistant entity: Siri on the Apple TV.
//!
//! Siri shows its answer on the TV. No text or speech is sent back to the Remote.

use crate::config_store::DeviceConfig;
use crate::device::state::Snapshot;
use crate::entities::{EntityKind, entity_name};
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

/// Entity state: ON with Siri, OFF when connected without Siri.
pub const fn state(s: &Snapshot) -> lib::VoiceAssistantState {
    use lib::VoiceAssistantState as S;
    match (s.connected, s.siri) {
        (true, true) => S::On,
        (true, false) => S::Off,
        (false, _) => S::Unavailable,
    }
}

#[cfg(test)]
mod tests {
    use super::{lib, state};
    use crate::device::state::Snapshot;

    #[test]
    fn off_without_siri_unavailable_without_connection() {
        let mut s = Snapshot {
            connected: true,
            siri: true,
            ..Snapshot::default()
        };
        assert_eq!(lib::VoiceAssistantState::On, state(&s));
        s.siri = false;
        assert_eq!(lib::VoiceAssistantState::Off, state(&s));
        s.connected = false;
        assert_eq!(lib::VoiceAssistantState::Unavailable, state(&s));
    }
}
