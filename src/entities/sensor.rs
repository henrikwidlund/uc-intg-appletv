// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Sensor entities.

use crate::config_store::DeviceConfig;
use crate::device::state::{Dirty, Power, Snapshot};
use crate::entities::{EntityKind, SelectKind, SensorKind, entity_name, select};
use ratv::mrp::{AudioFormat, AudioTier, PlaybackState};
use std::borrow::Cow;
use ucr_integration::entity as lib;

/// The sensor entity `kind` of a device.
pub fn entity(cfg: &DeviceConfig, kind: SensorKind) -> lib::Entity<lib::Sensor> {
    let class = if is_binary(kind) {
        lib::SensorDeviceClass::Binary
    } else {
        lib::SensorDeviceClass::Custom
    };
    let kind = EntityKind::Sensor(kind);
    lib::Sensor::entity(kind.entity_id(&cfg.key), entity_name(&cfg.name, kind))
        .with_device_class(class)
}

const fn is_binary(kind: SensorKind) -> bool {
    matches!(kind, SensorKind::IsLive | SensorKind::VolumeControl)
}

/// Select whose current option is the value of the sensor. Its groups also trigger the sensor.
/// Playback speed falls back to the live rate, see [`value`].
const fn mirror(kind: SensorKind) -> Option<SelectKind> {
    match kind {
        SensorKind::App => Some(SelectKind::App),
        SensorKind::AudioOutput => Some(SelectKind::AudioOutput),
        SensorKind::AudioLanguage => Some(SelectKind::AudioLanguage),
        SensorKind::Subtitles => Some(SelectKind::Subtitles),
        SensorKind::PlaybackSpeed => Some(SelectKind::PlaybackSpeed),
        SensorKind::Shuffle => Some(SelectKind::Shuffle),
        SensorKind::Repeat => Some(SelectKind::Repeat),
        _ => None,
    }
}

const fn dirty_groups(kind: SensorKind) -> Dirty {
    match mirror(kind) {
        Some(s) => select::dirty_groups(s),
        None => match kind {
            SensorKind::VolumeControl => Dirty::VOLUME,
            SensorKind::IsLive => Dirty::METADATA.or(Dirty::PLAYBACK).or(Dirty::DURATION),
            _ => Dirty::METADATA,
        },
    }
}

/// The attributes of a sensor whose groups are dirty. `None` if none of them changed.
pub fn update(s: &Snapshot, kind: SensorKind, dirty: Dirty, now: f64) -> Option<lib::SensorUpdate> {
    if !dirty.any(dirty_groups(kind) | Dirty::CONNECTION | Dirty::POWER) {
        return None;
    }
    let mut update = lib::SensorUpdate::new();
    if dirty.any(Dirty::CONNECTION) {
        update = update.state(state(s));
    }
    Some(match value(s, kind, now) {
        Some(value) => update.value(value),
        None => update.no_value(),
    })
}

/// Entity state of a sensor: ON when connected.
const fn state(s: &Snapshot) -> lib::SensorState {
    if s.connected {
        lib::SensorState::On
    } else {
        lib::SensorState::Unavailable
    }
}

/// The value of a sensor. `None` for no value.
fn value(s: &Snapshot, kind: SensorKind, now: f64) -> Option<String> {
    // The option name of the select, or the live rate when the app does not list it.
    if kind == SensorKind::PlaybackSpeed {
        return Some(
            select::current(s, SelectKind::PlaybackSpeed, now).map_or_else(
                || {
                    s.rate
                        .filter(|r| *r > 0.0)
                        .map_or_else(String::new, select::rate_name)
                },
                Cow::into_owned,
            ),
        );
    }
    if let Some(select) = mirror(kind) {
        return Some(
            select::current(s, select, now)
                .unwrap_or_default()
                .into_owned(),
        );
    }
    // Values are kept while disconnected, like the media player attributes.
    let off = s.power == Power::Off;
    Some(match kind {
        SensorKind::VolumeControl => match s.volume_available {
            Some(true) => "on".into(),
            Some(false) => "off".into(),
            None => return None,
        },
        SensorKind::IsLive => if !off && is_live(s) { "on" } else { "off" }.into(),
        _ if off => String::new(),
        SensorKind::Episode => episode(s).unwrap_or_default(),
        SensorKind::Genre => s.genre.clone().unwrap_or_default(),
        SensorKind::ContentRating => s.content_rating.clone().unwrap_or_default(),
        SensorKind::AudioFormat => s.audio_format.as_ref().map_or_default(audio_format),
        _ => return None,
    })
}

/// Live content. Apps often do not set `is_live`: then content that plays without a duration
/// counts as live.
fn is_live(s: &Snapshot) -> bool {
    s.is_live.unwrap_or_else(|| {
        matches!(
            s.state,
            Some(PlaybackState::Playing | PlaybackState::Paused)
        ) && s.duration.is_none()
    })
}

/// Episode text, for example `Show - S2E5`.
fn episode(s: &Snapshot) -> Option<String> {
    use std::fmt::Write;

    /// Room for ` - S00E00` and longer numbers.
    const NUMBER_LEN: usize = 16;

    let series = s.series_name.as_deref();
    if series.is_none() && s.episode.is_none() {
        return None;
    }
    let mut out = String::with_capacity(series.map_or(0, str::len) + NUMBER_LEN);
    out.push_str(series.unwrap_or_default());
    // The season is shown only with an episode.
    if let Some(episode) = s.episode {
        if series.is_some() {
            out.push_str(" - ");
        }
        if let Some(season) = s.season {
            let _ = write!(out, "S{season}");
        }
        let _ = write!(out, "E{episode}");
    }
    Some(out)
}

fn audio_format(f: &AudioFormat) -> String {
    // An unknown tier value is left out.
    let tier = f.tier.and_then(|t| AudioTier::try_from(t).ok());
    let name = tier.map(|t| match t {
        AudioTier::LowBandwidthStereo => "Stereo",
        AudioTier::HighQualityStereo => "High quality stereo",
        AudioTier::Lossless => "Lossless",
        AudioTier::HighResolutionLossless => "Hi-Res Lossless",
        AudioTier::Spatial => "Spatial",
    });
    match (name, f.spatialized == Some(true)) {
        (Some(t), true) if tier != Some(AudioTier::Spatial) => format!("{t}, spatial"),
        (Some(t), _) => t.to_string(),
        (None, true) => "Spatial".into(),
        (None, false) => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_format_names() {
        let format = |tier: Option<i32>, spatialized: Option<bool>| {
            audio_format(&AudioFormat {
                tier,
                spatialized,
                ..AudioFormat::default()
            })
        };
        assert_eq!("", format(None, None));
        assert_eq!("Spatial", format(None, Some(true)));
        assert_eq!(
            "Stereo",
            format(Some(AudioTier::LowBandwidthStereo as i32), None)
        );
        assert_eq!(
            "Hi-Res Lossless, spatial",
            format(Some(AudioTier::HighResolutionLossless as i32), Some(true))
        );
        assert_eq!(
            "Spatial",
            format(Some(AudioTier::Spatial as i32), Some(true))
        );
        // An unknown tier value is left out.
        assert_eq!("", format(Some(99), Some(false)));
        assert_eq!("Spatial", format(Some(0), Some(true)));
    }

    #[test]
    fn playback_speed_without_rate_options() {
        let s = Snapshot {
            rate: Some(1.0),
            ..Snapshot::default()
        };
        assert_eq!(Some("1x".into()), value(&s, SensorKind::PlaybackSpeed, 0.0));
        // Same name as the select option for a rate close to it.
        let s = Snapshot {
            rate: Some(1.006),
            supported_rates: vec![1.0, 2.0],
            ..Snapshot::default()
        };
        assert_eq!(Some("1x".into()), value(&s, SensorKind::PlaybackSpeed, 0.0));
    }

    #[test]
    fn live_without_duration() {
        let mut s = Snapshot {
            state: Some(PlaybackState::Playing),
            ..Snapshot::default()
        };
        assert!(is_live(&s));
        s.duration = Some(60.0);
        assert!(!is_live(&s));
        s.is_live = Some(true);
        assert!(is_live(&s));
        s.is_live = None;
        s.duration = None;
        s.state = Some(PlaybackState::Stopped);
        assert!(!is_live(&s));
    }

    #[test]
    fn episode_text() {
        let mut s = Snapshot {
            series_name: Some("Show".into()),
            season: Some(2),
            episode: Some(5),
            ..Snapshot::default()
        };
        assert_eq!(Some("Show - S2E5".into()), episode(&s));
        s.season = None;
        assert_eq!(Some("Show - E5".into()), episode(&s));
        s.series_name = None;
        assert_eq!(Some("E5".into()), episode(&s));
        s.season = Some(2);
        assert_eq!(Some("S2E5".into()), episode(&s));
        // A season without an episode is not shown.
        s.episode = None;
        assert_eq!(None, episode(&s));
        s.series_name = Some("Show".into());
        assert_eq!(Some("Show".into()), episode(&s));
    }

    /// The state comes with a connection change, always with the value.
    #[test]
    fn state_follows_the_connection() {
        let mut s = Snapshot::default();
        let kind = SensorKind::Genre;
        assert_eq!(None, update(&s, kind, Dirty::NONE, 0.0));
        assert_eq!(None, update(&s, kind, Dirty::VOLUME, 0.0));
        let expected = lib::SensorUpdate::new()
            .state(lib::SensorState::Unavailable)
            .value("");
        assert_eq!(Some(expected), update(&s, kind, Dirty::CONNECTION, 0.0));
        s.connected = true;
        s.genre = Some("Jazz".into());
        let expected = lib::SensorUpdate::new()
            .state(lib::SensorState::On)
            .value("Jazz");
        assert_eq!(Some(expected), update(&s, kind, Dirty::CONNECTION, 0.0));
        let expected = lib::SensorUpdate::new().value("Jazz");
        assert_eq!(Some(expected), update(&s, kind, Dirty::POWER, 0.0));
    }

    #[test]
    fn binary_sensor_values() {
        let mut s = Snapshot {
            connected: true,
            ..Snapshot::default()
        };
        assert_eq!(None, value(&s, SensorKind::VolumeControl, 0.0));
        s.volume_available = Some(false);
        assert_eq!(
            Some("off".into()),
            value(&s, SensorKind::VolumeControl, 0.0)
        );
        s.is_live = Some(true);
        assert_eq!(Some("on".into()), value(&s, SensorKind::IsLive, 0.0));
    }
}
