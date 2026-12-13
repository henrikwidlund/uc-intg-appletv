// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Sensor entities.

use crate::config_store::DeviceConfig;
use crate::device::state::{Dirty, Power, Snapshot};
use crate::entities::{EntityKind, SelectKind, SensorKind, entity_name, select};
use ratv::mrp::{AudioFormat, AudioTier, PlaybackState};
use serde_json::{Map, Value};
use std::borrow::Cow;
use uc_api::SensorDeviceClass;
use uc_api::intg::AvailableIntgEntity;
use ucr_integration::entity as lib;

/// The sensor entity `kind` of a device, for `ucr-integration`.
#[cfg_attr(not(test), allow(dead_code))]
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

/// Typed update from the attributes of [`attributes`]. A `null` value is "no value". Unknown
/// attributes and values that do not fit are left out. `None` if nothing is left.
#[cfg_attr(not(test), allow(dead_code))]
pub fn update(attrs: Map<String, Value>) -> Option<lib::SensorUpdate> {
    use lib::SensorState as S;
    let mut update = lib::SensorUpdate::new();
    let mut any = false;
    for (key, value) in attrs {
        update = match (key.as_str(), value) {
            ("state", Value::String(state)) => match state.as_str() {
                "ON" => update.state(S::On),
                "UNAVAILABLE" => update.state(S::Unavailable),
                "UNKNOWN" => update.state(S::Unknown),
                _ => continue,
            },
            ("value", Value::String(value)) => update.value(value),
            ("value", Value::Null) => update.no_value(),
            _ => continue,
        };
        any = true;
    }
    any.then_some(update)
}

pub fn definition(mut entity: AvailableIntgEntity, kind: SensorKind) -> AvailableIntgEntity {
    let class = if is_binary(kind) {
        SensorDeviceClass::Binary
    } else {
        SensorDeviceClass::Custom
    };
    entity.device_class = Some(class.as_ref().into());
    entity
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

/// Insert the attributes of a sensor if one of its groups is dirty.
pub fn attributes(
    s: &Snapshot,
    kind: SensorKind,
    dirty: Dirty,
    now: f64,
    out: &mut Map<String, Value>,
) {
    if dirty.any(Dirty::CONNECTION) {
        out.insert(
            "state".into(),
            if s.connected { "ON" } else { "UNAVAILABLE" }.into(),
        );
    }
    if dirty.any(dirty_groups(kind) | Dirty::CONNECTION | Dirty::POWER) {
        out.insert("value".into(), value(s, kind, now));
    }
}

fn value(s: &Snapshot, kind: SensorKind, now: f64) -> Value {
    // The option name of the select, or the live rate when the app does not list it.
    if kind == SensorKind::PlaybackSpeed {
        return select::current(s, SelectKind::PlaybackSpeed, now)
            .map_or_else(
                || {
                    s.rate
                        .filter(|r| *r > 0.0)
                        .map_or_else(String::new, select::rate_name)
                },
                Cow::into_owned,
            )
            .into();
    }
    if let Some(select) = mirror(kind) {
        return select::current(s, select, now)
            .unwrap_or_default()
            .into_owned()
            .into();
    }
    // Values are kept while disconnected, like the media player attributes.
    let off = s.power == Power::Off;
    match kind {
        SensorKind::VolumeControl => match s.volume_available {
            Some(true) => "on".into(),
            Some(false) => "off".into(),
            None => Value::Null,
        },
        SensorKind::IsLive => if !off && is_live(s) { "on" } else { "off" }.into(),
        _ if off => "".into(),
        SensorKind::Episode => episode(s).unwrap_or_default().into(),
        SensorKind::Genre => s.genre.clone().unwrap_or_default().into(),
        SensorKind::ContentRating => s.content_rating.clone().unwrap_or_default().into(),
        SensorKind::AudioFormat => s.audio_format.as_ref().map_or_default(audio_format).into(),
        _ => Value::Null,
    }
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
        assert_eq!(Value::from("1x"), value(&s, SensorKind::PlaybackSpeed, 0.0));
        // Same name as the select option for a rate close to it.
        let s = Snapshot {
            rate: Some(1.006),
            supported_rates: vec![1.0, 2.0],
            ..Snapshot::default()
        };
        assert_eq!(Value::from("1x"), value(&s, SensorKind::PlaybackSpeed, 0.0));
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

    #[test]
    fn binary_sensor_values() {
        let mut s = Snapshot {
            connected: true,
            ..Snapshot::default()
        };
        assert_eq!(Value::Null, value(&s, SensorKind::VolumeControl, 0.0));
        s.volume_available = Some(false);
        assert_eq!(
            Value::from("off"),
            value(&s, SensorKind::VolumeControl, 0.0)
        );
        s.is_live = Some(true);
        assert_eq!(Value::from("on"), value(&s, SensorKind::IsLive, 0.0));
    }
}
