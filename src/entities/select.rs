// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Select entities: option lists, current option and command mapping.

use crate::config_store::DeviceConfig;
use crate::device::state::{Dirty, Snapshot};
use crate::entities::media_player::{SelectOp, current_app, param_str};
use crate::entities::{EntityKind, SelectKind, entity_name, texts};
use crate::errors::ServiceError;
use crate::logging::RemoteText;
use ratv::mrp::{
    LanguageOption, QueueItem, RepeatMode, ShuffleMode, SubtitleState, language_index, same_rate,
    subtitle_state,
};
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::str::FromStr;
use uc_api::SelectCommand;
use ucr_integration::entity as lib;

/// Option name for no subtitles.
const SUBTITLES_OFF: &str = "Off";
/// Option name for subtitles set to Auto.
const SUBTITLES_AUTO: &str = "Auto";
/// Shuffle options with their modes, in the order of the list.
const SHUFFLE_OPTIONS: [(&str, ShuffleMode); 3] = [
    ("Off", ShuffleMode::Off),
    ("Songs", ShuffleMode::Songs),
    ("Albums", ShuffleMode::Albums),
];
/// Repeat options with their modes, in the order of the list.
const REPEAT_OPTIONS: [(&str, RepeatMode); 3] = [
    ("Off", RepeatMode::Off),
    ("All", RepeatMode::All),
    ("One", RepeatMode::One),
];

/// Shuffle mode of the option at index `i` of the shuffle select.
pub const fn shuffle_mode(i: usize) -> ShuffleMode {
    SHUFFLE_OPTIONS[i].1
}

/// Repeat mode of the option at index `i` of the repeat select.
pub const fn repeat_mode(i: usize) -> RepeatMode {
    REPEAT_OPTIONS[i].1
}

/// Option name of `mode`. A mode that is not in `table` has the first name.
fn mode_name<M: PartialEq>(table: &[(&'static str, M)], mode: &M) -> &'static str {
    table
        .iter()
        .find(|(_, m)| m == mode)
        .map_or(table[0].0, |(name, _)| name)
}

/// Groups that change the attributes of a select.
pub const fn dirty_groups(kind: SelectKind) -> Dirty {
    match kind {
        SelectKind::App => Dirty::APPS.or(Dirty::APP),
        SelectKind::AudioLanguage | SelectKind::Subtitles => Dirty::LANGUAGES.or(Dirty::LANGUAGE),
        SelectKind::Chapter => Dirty::CHAPTERS.or(Dirty::CHAPTER),
        SelectKind::PlaybackSpeed => Dirty::RATES.or(Dirty::RATE),
        _ => list_groups(kind),
    }
}

/// Groups that change the options of a select. The others only change the current option.
const fn list_groups(kind: SelectKind) -> Dirty {
    match kind {
        SelectKind::App => Dirty::APPS,
        SelectKind::AudioOutput => Dirty::OUTPUTS,
        SelectKind::AudioLanguage | SelectKind::Subtitles => Dirty::LANGUAGES,
        SelectKind::Account => Dirty::ACCOUNTS,
        SelectKind::Chapter => Dirty::CHAPTERS,
        SelectKind::UpNext => Dirty::QUEUE,
        SelectKind::PlaybackSpeed => Dirty::RATES,
        SelectKind::Shuffle | SelectKind::Repeat => Dirty::SHUFFLE_REPEAT,
    }
}

/// Insert the attributes of a select if one of its groups is dirty.
pub fn attributes(
    s: &Snapshot,
    kind: SelectKind,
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
    if !dirty.any(dirty_groups(kind) | Dirty::CONNECTION) {
        return;
    }
    // Only the current option changed. The list is not built.
    if !dirty.any(list_groups(kind) | Dirty::CONNECTION) {
        out.insert(
            "current_option".into(),
            current(s, kind, now).unwrap_or_default().into(),
        );
        return;
    }
    let options = options(s, kind);
    let current = match kind {
        SelectKind::Chapter => s.current_chapter(now).and_then(|i| options.get(i).cloned()),
        _ => current(s, kind, now),
    };
    out.insert("current_option".into(), current.unwrap_or_default().into());
    out.insert("options".into(), json!(options));
}

/// Option names of a select.
pub fn options(s: &Snapshot, kind: SelectKind) -> Vec<Cow<'_, str>> {
    match kind {
        SelectKind::App => app_names(s),
        SelectKind::AudioOutput => output_names(s),
        SelectKind::AudioLanguage => unique(raw_language_names(&s.audio_languages)),
        // "Off", then the subtitles.
        SelectKind::Subtitles => unique(raw_subtitle_names(s)),
        SelectKind::Account => unique(raw_account_names(s)),
        SelectKind::Chapter => unique(chapter_names(s)),
        SelectKind::UpNext => unique(s.up_next.iter().map(queue_item_name)),
        SelectKind::PlaybackSpeed => s
            .supported_rates
            .iter()
            .map(|r| Cow::Owned(rate_name(*r)))
            .collect(),
        SelectKind::Shuffle => SHUFFLE_OPTIONS
            .iter()
            .map(|(name, _)| Cow::Borrowed(*name))
            .collect(),
        SelectKind::Repeat => REPEAT_OPTIONS
            .iter()
            .map(|(name, _)| Cow::Borrowed(*name))
            .collect(),
    }
}

/// Current option of a select. For subtitles on an Auto that the list does not have, this is
/// "Auto", which is not in the options unless a track has that name.
pub fn current(s: &Snapshot, kind: SelectKind, now: f64) -> Option<Cow<'_, str>> {
    match kind {
        SelectKind::App => current_app(s),
        SelectKind::AudioOutput => current_output(s),
        SelectKind::AudioLanguage => {
            current_language(&s.audio_languages, s.audio_language.as_ref())
        }
        SelectKind::Subtitles => {
            if s.subtitle_languages.is_empty() {
                return None;
            }
            // Index in the options, which start with "Off".
            let i = match subtitle_state(
                &s.subtitle_languages,
                s.subtitle_language.as_ref(),
                s.captions_enabled,
            ) {
                Some(SubtitleState::Auto) => match auto_index(s) {
                    Some(i) => i + 1,
                    None => return Some(Cow::Borrowed(SUBTITLES_AUTO)),
                },
                Some(SubtitleState::Track(i)) => i + 1,
                // Off, or on with a track that is not known.
                Some(SubtitleState::Off) | None => return Some(Cow::Borrowed(SUBTITLES_OFF)),
            };
            nth_unique(raw_subtitle_names(s), i).or(Some(Cow::Borrowed(SUBTITLES_OFF)))
        }
        SelectKind::Account => {
            let id = s.current_account.as_deref()?;
            let i = s.accounts.iter().position(|a| a.id == id)?;
            nth_unique(raw_account_names(s), i)
        }
        SelectKind::Chapter => nth_unique(chapter_names(s), s.current_chapter(now)?),
        // Up Next has no current item.
        SelectKind::UpNext => None,
        // Some apps play at 1x but do not list it as a supported rate.
        // The name of the matching option, so it is always in the list.
        SelectKind::PlaybackSpeed => {
            let r = s.rate.filter(|r| *r > 0.0)?;
            s.supported_rates
                .iter()
                .find(|x| same_rate(**x, r))
                .map(|x| Cow::Owned(rate_name(*x)))
        }
        SelectKind::Shuffle => Some(Cow::Borrowed(mode_name(&SHUFFLE_OPTIONS, &s.shuffle?))),
        SelectKind::Repeat => Some(Cow::Borrowed(mode_name(&REPEAT_OPTIONS, &s.repeat?))),
    }
}

/// Map a select command.
pub fn command(
    cmd_id: &str,
    params: Option<&Map<String, Value>>,
) -> Result<SelectOp, ServiceError> {
    let cmd = SelectCommand::from_str(cmd_id).map_err(|_| {
        ServiceError::BadRequest(format!("Unknown command: {}", RemoteText(cmd_id)))
    })?;
    // Optional: `true` if it is absent or has a bad value.
    let cycle = || {
        params
            .and_then(|p| p.get("cycle"))
            .and_then(Value::as_bool)
            .unwrap_or(true)
    };
    Ok(match cmd {
        SelectCommand::SelectOption => SelectOp::Option(param_str(params, "option")?.into()),
        SelectCommand::SelectFirst => SelectOp::First,
        SelectCommand::SelectLast => SelectOp::Last,
        SelectCommand::SelectNext => SelectOp::Next { cycle: cycle() },
        SelectCommand::SelectPrevious => SelectOp::Previous { cycle: cycle() },
    })
}

/// The select entity `kind` of a device, for `ucr-integration`.
#[cfg_attr(not(test), allow(dead_code))]
pub fn entity(cfg: &DeviceConfig, kind: SelectKind) -> lib::Entity<lib::Select> {
    let kind = EntityKind::Select(kind);
    lib::Select::entity(kind.entity_id(&cfg.key), entity_name(&cfg.name, kind))
}

/// Map a select command of the library. The library has checked the parameters.
#[cfg_attr(not(test), allow(dead_code))]
pub fn op(cmd: lib::SelectCommand) -> Result<SelectOp, ServiceError> {
    use lib::SelectCommand as C;
    Ok(match cmd {
        C::Option(option) => SelectOp::Option(option),
        C::First => SelectOp::First,
        C::Last => SelectOp::Last,
        C::Next { cycle, .. } => SelectOp::Next { cycle },
        C::Previous { cycle, .. } => SelectOp::Previous { cycle },
        other => return Err(ServiceError::NotSupported(command_name(&other).into())),
    })
}

/// Name of a select command of the library, for the log: the command id. `"unknown"` for a
/// command that this driver does not know.
#[cfg_attr(not(test), allow(dead_code))]
pub fn command_name(cmd: &lib::SelectCommand) -> &'static str {
    use lib::SelectCommand as C;
    let wire: &'static SelectCommand = match cmd {
        C::Option(_) => &SelectCommand::SelectOption,
        C::First => &SelectCommand::SelectFirst,
        C::Last => &SelectCommand::SelectLast,
        C::Next { .. } => &SelectCommand::SelectNext,
        C::Previous { .. } => &SelectCommand::SelectPrevious,
        _ => return "unknown",
    };
    wire.as_ref()
}

/// Typed update from the attributes of [`attributes`]. Unknown attributes and values that do not
/// fit are left out. `None` if nothing is left.
#[cfg_attr(not(test), allow(dead_code))]
pub fn update(attrs: Map<String, Value>) -> Option<lib::SelectUpdate> {
    use lib::SelectState as S;
    let mut update = lib::SelectUpdate::new();
    let mut any = false;
    for (key, value) in attrs {
        update = match (key.as_str(), value) {
            ("state", Value::String(state)) => match state.as_str() {
                "ON" => update.state(S::On),
                "UNAVAILABLE" => update.state(S::Unavailable),
                "UNKNOWN" => update.state(S::Unknown),
                _ => continue,
            },
            ("current_option", Value::String(option)) => update.current_option(option),
            ("options", Value::Array(items)) => update.options(texts(items)),
            _ => continue,
        };
        any = true;
    }
    any.then_some(update)
}

/// Index of the option to select.
pub fn resolve(
    op: &SelectOp,
    options: &[Cow<'_, str>],
    current: Option<&str>,
) -> Result<usize, ServiceError> {
    let len = options.len();
    if len == 0 {
        return Err(ServiceError::BadRequest("No options available".into()));
    }
    let pos = current.and_then(|c| options.iter().position(|o| o == c));
    let index = match op {
        SelectOp::Option(name) => options.iter().position(|o| o == name),
        SelectOp::First => Some(0),
        SelectOp::Last => Some(len - 1),
        SelectOp::Next { cycle } => match pos {
            None => Some(0),
            Some(p) if p + 1 < len => Some(p + 1),
            Some(_) => cycle.then_some(0),
        },
        SelectOp::Previous { cycle } => match pos {
            None => Some(len - 1),
            Some(p) if p > 0 => Some(p - 1),
            Some(_) => cycle.then_some(len - 1),
        },
    };
    index.ok_or_else(|| ServiceError::BadRequest("Invalid option".into()))
}

/// Names of the installed apps, in the order of the app list. Names are made unique.
pub fn app_names(s: &Snapshot) -> Vec<Cow<'_, str>> {
    unique(raw_app_names(s))
}

/// Name of the app at index `i`, as in [`app_names`].
pub fn app_name(s: &Snapshot, i: usize) -> Option<Cow<'_, str>> {
    nth_unique(raw_app_names(s), i)
}

/// App names before they are made unique.
fn raw_app_names(s: &Snapshot) -> impl Iterator<Item = Cow<'_, str>> + Clone {
    s.apps.iter().map(|a| Cow::Borrowed(a.name.as_str()))
}

/// Account names before they are made unique.
fn raw_account_names(s: &Snapshot) -> impl Iterator<Item = Cow<'_, str>> + Clone {
    s.accounts.iter().map(|a| Cow::Borrowed(a.name.as_str()))
}

/// Names of the output combinations, in their order. Names are made unique.
pub fn output_names(s: &Snapshot) -> Vec<Cow<'_, str>> {
    unique(raw_output_names(s))
}

/// Name of the current output combination, as in [`output_names`].
pub fn current_output(s: &Snapshot) -> Option<Cow<'_, str>> {
    nth_unique(raw_output_names(s), s.current_output_combo()?)
}

/// Output names before they are made unique.
fn raw_output_names(s: &Snapshot) -> impl Iterator<Item = Cow<'_, str>> + Clone {
    s.output_combos
        .iter()
        .map(|c| Cow::Borrowed(c.name.as_str()))
}

/// Display names of language options before they are made unique: the display name, else the
/// language tag, else "Track" with the number. An empty text counts as missing.
fn raw_language_names(options: &[LanguageOption]) -> impl Iterator<Item = Cow<'_, str>> + Clone {
    fn text(v: Option<&str>) -> Option<&str> {
        v.filter(|t| !t.is_empty())
    }
    options.iter().enumerate().map(|(i, o)| {
        text(o.display_name.as_deref())
            .or_else(|| text(o.language_tag.as_deref()))
            .map_or_else(|| Cow::Owned(format!("Track {}", i + 1)), Cow::Borrowed)
    })
}

/// Chapter names before they are made unique.
fn chapter_names(s: &Snapshot) -> impl Iterator<Item = Cow<'_, str>> + Clone {
    s.chapters.iter().enumerate().map(|(i, c)| {
        c.title
            .as_deref()
            .map_or_else(|| format!("Chapter {}", i + 1).into(), Cow::Borrowed)
    })
}

fn auto_index(s: &Snapshot) -> Option<usize> {
    s.subtitle_languages
        .iter()
        .position(LanguageOption::is_auto)
}

/// True if subtitles are on Auto and the list does not have Auto. Next and previous then start
/// from "Off", as the cycle command does.
pub fn unlisted_auto(s: &Snapshot) -> bool {
    subtitle_state(
        &s.subtitle_languages,
        s.subtitle_language.as_ref(),
        s.captions_enabled,
    ) == Some(SubtitleState::Auto)
        && auto_index(s).is_none()
}

/// Subtitle names before they are made unique. "Off" comes first if there are subtitles. The
/// Auto option is named "Auto" instead of its tag.
fn raw_subtitle_names(s: &Snapshot) -> impl Iterator<Item = Cow<'_, str>> + Clone {
    let tracks = &s.subtitle_languages;
    let off = (!tracks.is_empty()).then_some(Cow::Borrowed(SUBTITLES_OFF));
    off.into_iter()
        .chain(raw_language_names(tracks).zip(tracks).map(|(name, o)| {
            if o.is_auto() {
                Cow::Borrowed(SUBTITLES_AUTO)
            } else {
                name
            }
        }))
}

fn current_language<'a>(
    options: &'a [LanguageOption],
    current: Option<&LanguageOption>,
) -> Option<Cow<'a, str>> {
    let i = language_index(options, current?)?;
    nth_unique(raw_language_names(options), i)
}

fn queue_item_name(item: &QueueItem) -> Cow<'_, str> {
    match (item.title.as_deref(), item.artist.as_deref()) {
        (Some(t), Some(a)) => Cow::Owned(format!("{t} - {a}")),
        (Some(t), None) => Cow::Borrowed(t),
        (None, Some(a)) => Cow::Borrowed(a),
        (None, None) => Cow::Borrowed("Unknown"),
    }
}

/// Format a playback rate, for example `1x` or `1.5x`.
pub fn rate_name(rate: f32) -> String {
    let mut s = format!("{rate:.2}x");
    // Cut the zeros at the end of the number, then add the `x` again.
    let number = &s[..s.len() - 1];
    let len = number.trim_end_matches('0').trim_end_matches('.').len();
    s.truncate(len);
    s.push('x');
    s
}

/// Add a number to repeated names: "English", "English (2)".
fn unique<'a>(names: impl Iterator<Item = Cow<'a, str>>) -> Vec<Cow<'a, str>> {
    let mut out: Vec<Cow<'a, str>> = Vec::new();
    for name in names {
        if out.contains(&name) {
            let mut n = 2;
            let unique = loop {
                let candidate = format!("{name} ({n})");
                if !out.iter().any(|o| *o == candidate) {
                    break candidate;
                }
                n += 1;
            };
            out.push(Cow::Owned(unique));
        } else {
            out.push(name);
        }
    }
    out
}

/// Name at index `i` of [`unique`]. Only the names up to `i` are built, and only if the name can
/// differ from its form in `names`.
fn nth_unique<'a>(
    names: impl Iterator<Item = Cow<'a, str>> + Clone,
    i: usize,
) -> Option<Cow<'a, str>> {
    let name = names.clone().nth(i)?;
    // `unique` changes a name only if a name before it is equal. A name that it made ends
    // with ")".
    if !name.ends_with(')') && !names.clone().take(i).any(|n| n == name) {
        return Some(name);
    }
    unique(names.take(i.saturating_add(1))).pop()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(names: &[&'static str]) -> Vec<Cow<'static, str>> {
        names.iter().map(|n| Cow::Borrowed(*n)).collect()
    }

    #[test]
    fn resolve_options() {
        let o = opts(&["a", "b", "c"]);
        assert_eq!(
            1,
            resolve(&SelectOp::Option("b".into()), &o, None).expect("ok")
        );
        assert!(resolve(&SelectOp::Option("x".into()), &o, None).is_err());
        assert_eq!(0, resolve(&SelectOp::First, &o, Some("b")).expect("ok"));
        assert_eq!(2, resolve(&SelectOp::Last, &o, Some("b")).expect("ok"));
        assert_eq!(
            2,
            resolve(&SelectOp::Next { cycle: true }, &o, Some("b")).expect("ok")
        );
        assert_eq!(
            0,
            resolve(&SelectOp::Next { cycle: true }, &o, Some("c")).expect("ok")
        );
        assert!(resolve(&SelectOp::Next { cycle: false }, &o, Some("c")).is_err());
        assert_eq!(
            2,
            resolve(&SelectOp::Previous { cycle: true }, &o, Some("a")).expect("ok")
        );
        assert!(resolve(&SelectOp::First, &[], None).is_err());
    }

    #[test]
    fn rate_names() {
        assert_eq!("1x", rate_name(1.0));
        assert_eq!("0.5x", rate_name(0.5));
        assert_eq!("1.25x", rate_name(1.25));
        assert_eq!("2x", rate_name(2.0));
    }

    #[test]
    fn names_are_unique() {
        let names = unique(
            ["English", "English", "German", "English"]
                .into_iter()
                .map(Cow::Borrowed),
        );
        assert_eq!(
            opts(&["English", "English (2)", "German", "English (3)"]),
            names
        );
    }

    #[test]
    fn nth_unique_name() {
        let names = ["English", "English", "German", "English"];
        let all = unique(names.into_iter().map(Cow::Borrowed));
        for (i, name) in all.iter().enumerate() {
            assert_eq!(
                Some(name),
                nth_unique(names.into_iter().map(Cow::Borrowed), i).as_ref()
            );
        }
        assert_eq!(None, nth_unique(names.into_iter().map(Cow::Borrowed), 4));
        // A name can be equal to a name that `unique` made.
        let names = ["A", "A", "A (2)", "B"];
        let all = unique(names.into_iter().map(Cow::Borrowed));
        assert_eq!(opts(&["A", "A (2)", "A (2) (2)", "B"]), all);
        for (i, name) in all.iter().enumerate() {
            assert_eq!(
                Some(name),
                nth_unique(names.into_iter().map(Cow::Borrowed), i).as_ref()
            );
        }
    }

    #[test]
    fn made_name_before_equal_names() {
        let names = ["A (2)", "A", "A"];
        let all = unique(names.into_iter().map(Cow::Borrowed));
        assert_eq!(opts(&["A (2)", "A", "A (3)"]), all);
        for (i, name) in all.iter().enumerate() {
            assert_eq!(
                Some(name),
                nth_unique(names.into_iter().map(Cow::Borrowed), i).as_ref()
            );
        }
    }

    // The `#[proptest]` macro writes paths that the lint finds too long.
    #[allow(unused_qualifications)]
    mod props {
        use super::super::{nth_unique, unique};
        use proptest::prelude::*;
        use std::borrow::Cow;
        use test_strategy::proptest;

        /// Names that are equal to each other or to names that `unique` makes.
        const NAMES: &[&str] = &["A", "A (2)", "A (2) (2)", "B", "", ")"];

        /// `unique` keeps the length and gives no equal names, and `nth_unique` gives the same
        /// name for each index.
        #[proptest]
        fn unique_names(
            #[strategy(prop::collection::vec(prop::sample::select(NAMES), 0..8))] names: Vec<
                &'static str,
            >,
        ) {
            let raw = || names.iter().map(|n| Cow::Borrowed(*n));
            let all = unique(raw());
            prop_assert_eq!(names.len(), all.len());
            for (i, name) in all.iter().enumerate() {
                prop_assert!(!all[..i].contains(name), "{:?}", all);
                prop_assert_eq!(Some(name.clone()), nth_unique(raw(), i));
            }
            prop_assert_eq!(None, nth_unique(raw(), names.len()));
        }
    }

    #[test]
    fn equal_account_names_are_made_unique() {
        use crate::device::state::AccountInfo;
        let account = |id: &str, name: &str| AccountInfo {
            id: id.into(),
            name: name.into(),
        };
        let mut s = Snapshot::default();
        s.set_accounts(vec![
            account("1", "Sam"),
            account("2", "Kim"),
            account("3", "Sam"),
        ]);
        assert_eq!(
            opts(&["Sam", "Kim", "Sam (2)"]),
            options(&s, SelectKind::Account)
        );
        assert_eq!(None, current(&s, SelectKind::Account, 0.0));
        for (id, name) in [("1", "Sam"), ("3", "Sam (2)"), ("2", "Kim")] {
            s.current_account = Some(id.into());
            assert_eq!(
                Some(Cow::Borrowed(name)),
                current(&s, SelectKind::Account, 0.0)
            );
        }
        // An account that is not in the list any more.
        s.current_account = Some("4".into());
        assert_eq!(None, current(&s, SelectKind::Account, 0.0));
    }

    #[test]
    fn equal_app_and_output_names_are_made_unique() {
        use crate::device::state::AppInfo;
        let app = |id: &str, name: &str| AppInfo {
            bundle_id: id.into(),
            name: name.into(),
        };
        let mut s = Snapshot {
            name: "Den".into(),
            own_output_uid: Some("ATV".into()),
            ..Snapshot::default()
        };
        s.set_apps(vec![app("b", "TV"), app("a", "TV"), app("c", "Music")]);
        s.set_airplay_devices(vec![
            ("K2".into(), "Kitchen".into()),
            ("K1".into(), "Kitchen".into()),
        ]);
        assert_eq!(
            opts(&["Music", "TV", "TV (2)"]),
            options(&s, SelectKind::App)
        );
        let outputs = opts(&[
            "Den",
            "Den, Kitchen",
            "Den, Kitchen (2)",
            "Den, Kitchen, Kitchen",
        ]);
        assert_eq!(outputs, options(&s, SelectKind::AudioOutput));

        // The app list is sorted by name, then by bundle id.
        s.app = Some("a".into());
        assert_eq!(Some(Cow::Borrowed("TV")), current(&s, SelectKind::App, 0.0));
        s.app = Some("b".into());
        assert_eq!(
            Some(Cow::Borrowed("TV (2)")),
            current(&s, SelectKind::App, 0.0)
        );
        // The name from now playing is the name in the list without the number.
        s.app_name = Some("TV".into());
        assert_eq!(
            Some(Cow::Borrowed("TV (2)")),
            current(&s, SelectKind::App, 0.0)
        );
        s.launched_app = Some("a".into());
        assert_eq!(Some(Cow::Borrowed("TV")), current(&s, SelectKind::App, 0.0));

        let output = |uid: &str| {
            let mut o = ratv::mrp::OutputDevice::default();
            o.uid = uid.into();
            o
        };
        let mut v = ratv::mrp::Volume::default();
        v.outputs = vec![output("ATV"), output("K2")];
        s.update_volume(&v);
        assert_eq!(
            Some(Cow::Borrowed("Den, Kitchen (2)")),
            current(&s, SelectKind::AudioOutput, 0.0)
        );
    }

    #[test]
    fn chapter_position_update_sends_current_only() {
        let chapter = |start: f64| {
            let mut c = ratv::mrp::Chapter::default();
            c.start = Some(start);
            c
        };
        let s = Snapshot {
            connected: true,
            elapsed: Some(75.0),
            chapters: vec![chapter(0.0), chapter(60.0)],
            ..Snapshot::default()
        };
        let mut out = Map::new();
        attributes(&s, SelectKind::Chapter, Dirty::POSITION, 0.0, &mut out);
        assert!(out.is_empty());

        let mut out = Map::new();
        attributes(&s, SelectKind::Chapter, Dirty::CHAPTER, 0.0, &mut out);
        assert_eq!(None, out.get("options"));
        assert_eq!(Some(&json!("Chapter 2")), out.get("current_option"));

        let mut out = Map::new();
        attributes(&s, SelectKind::Chapter, Dirty::CHAPTERS, 0.0, &mut out);
        assert_eq!(Some(&json!(["Chapter 1", "Chapter 2"])), out.get("options"));
        assert_eq!(Some(&json!("Chapter 2")), out.get("current_option"));
    }

    #[test]
    fn rate_change_sends_only_the_current_option() {
        let s = Snapshot {
            supported_rates: vec![1.0, 2.0],
            rate: Some(2.0),
            ..Snapshot::default()
        };
        let mut out = Map::new();
        attributes(&s, SelectKind::PlaybackSpeed, Dirty::RATE, 0.0, &mut out);
        assert_eq!(None, out.get("options"));
        assert!(out.contains_key("current_option"));

        let mut out = Map::new();
        attributes(&s, SelectKind::PlaybackSpeed, Dirty::RATES, 0.0, &mut out);
        assert!(out.contains_key("options"));
    }

    #[test]
    fn rate_not_in_options_is_no_current_option() {
        let s = Snapshot {
            rate: Some(1.0),
            ..Snapshot::default()
        };
        let mut out = Map::new();
        attributes(&s, SelectKind::PlaybackSpeed, Dirty::RATES, 0.0, &mut out);
        assert_eq!(Some(&json!([])), out.get("options"));
        assert_eq!(Some(&json!("")), out.get("current_option"));

        // A live rate near a supported rate gets the name of that option.
        let s = Snapshot {
            rate: Some(1.006),
            supported_rates: vec![1.0, 2.0],
            ..Snapshot::default()
        };
        let mut out = Map::new();
        attributes(&s, SelectKind::PlaybackSpeed, Dirty::RATES, 0.0, &mut out);
        assert_eq!(Some(&json!("1x")), out.get("current_option"));
    }

    #[test]
    fn subtitles_have_off_option() {
        let en = LanguageOption {
            display_name: Some("English".into()),
            identifier: Some("en".into()),
            ..LanguageOption::default()
        };
        let s = Snapshot {
            subtitle_languages: vec![en],
            ..Snapshot::default()
        };
        assert_eq!(
            opts(&["Off", "English"]),
            options(&s, SelectKind::Subtitles)
        );
        assert_eq!(
            Some(Cow::Borrowed("Off")),
            current(&s, SelectKind::Subtitles, 0.0)
        );
    }

    #[test]
    fn captions_off_shows_off() {
        let en = LanguageOption {
            display_name: Some("English".into()),
            identifier: Some("en".into()),
            ..LanguageOption::default()
        };
        let mut s = Snapshot {
            subtitle_languages: vec![en.clone()],
            subtitle_language: Some(en),
            ..Snapshot::default()
        };
        assert_eq!(
            Some(Cow::Borrowed("English")),
            current(&s, SelectKind::Subtitles, 0.0)
        );
        s.captions_enabled = Some(false);
        assert_eq!(
            Some(Cow::Borrowed("Off")),
            current(&s, SelectKind::Subtitles, 0.0)
        );
        // Subtitles are on, but the track is not in the list.
        s.captions_enabled = Some(true);
        s.subtitle_language = Some(LanguageOption {
            identifier: Some("de".into()),
            ..LanguageOption::default()
        });
        assert_eq!(
            Some(Cow::Borrowed("Off")),
            current(&s, SelectKind::Subtitles, 0.0)
        );
    }

    #[test]
    fn subtitles_auto_is_named_auto() {
        let option = |tag: &str| LanguageOption {
            language_tag: Some(tag.into()),
            identifier: Some(tag.into()),
            ..LanguageOption::default()
        };
        let auto = option("__AUTO__");
        let s = Snapshot {
            subtitle_languages: vec![auto.clone(), option("en")],
            subtitle_language: Some(auto),
            ..Snapshot::default()
        };
        assert_eq!(
            opts(&["Off", "Auto", "en"]),
            options(&s, SelectKind::Subtitles)
        );
        assert_eq!(
            Some(Cow::Borrowed("Auto")),
            current(&s, SelectKind::Subtitles, 0.0)
        );

        // The Auto entry keeps its name when another subtitle is on.
        let s = Snapshot {
            subtitle_language: Some(option("en")),
            ..s
        };
        assert_eq!(
            opts(&["Off", "Auto", "en"]),
            options(&s, SelectKind::Subtitles)
        );
        assert_eq!(
            Some(Cow::Borrowed("en")),
            current(&s, SelectKind::Subtitles, 0.0)
        );
        assert!(!unlisted_auto(&s));

        // Auto that the list does not have is shown as "Auto", which is not an option.
        let s = Snapshot {
            subtitle_languages: vec![option("en")],
            subtitle_language: Some(option("__AUTO__")),
            ..s
        };
        assert_eq!(opts(&["Off", "en"]), options(&s, SelectKind::Subtitles));
        assert_eq!(
            Some(Cow::Borrowed("Auto")),
            current(&s, SelectKind::Subtitles, 0.0)
        );
        assert!(unlisted_auto(&s));
    }

    #[test]
    fn subtitles_named_off_or_auto_are_made_unique() {
        let option = |tag: &str, name: Option<&str>| LanguageOption {
            display_name: name.map(Into::into),
            language_tag: Some(tag.into()),
            identifier: Some(tag.into()),
            ..LanguageOption::default()
        };
        let off = option("en", Some("Off"));
        let auto = option("__AUTO__", None);
        let named_auto = option("de", Some("Auto"));
        let mut s = Snapshot {
            subtitle_languages: vec![off.clone(), auto.clone(), named_auto.clone()],
            subtitle_language: Some(off),
            ..Snapshot::default()
        };
        assert_eq!(
            opts(&["Off", "Off (2)", "Auto", "Auto (2)"]),
            options(&s, SelectKind::Subtitles)
        );
        assert_eq!(
            Some(Cow::Borrowed("Off (2)")),
            current(&s, SelectKind::Subtitles, 0.0)
        );
        s.subtitle_language = Some(auto);
        assert_eq!(
            Some(Cow::Borrowed("Auto")),
            current(&s, SelectKind::Subtitles, 0.0)
        );
        s.subtitle_language = Some(named_auto);
        assert_eq!(
            Some(Cow::Borrowed("Auto (2)")),
            current(&s, SelectKind::Subtitles, 0.0)
        );
    }

    #[test]
    fn empty_language_names_count_as_missing() {
        let option = |name: Option<&str>, tag: Option<&str>| LanguageOption {
            display_name: name.map(Into::into),
            language_tag: tag.map(Into::into),
            ..LanguageOption::default()
        };
        let s = Snapshot {
            audio_languages: vec![
                option(Some(""), Some("en")),
                option(Some(""), Some("")),
                option(None, Some("")),
                option(Some("German"), Some("")),
            ],
            ..Snapshot::default()
        };
        assert_eq!(
            opts(&["en", "Track 2", "Track 3", "German"]),
            options(&s, SelectKind::AudioLanguage)
        );
    }

    #[test]
    fn up_next_names() {
        let item = |title: Option<&str>, artist: Option<&str>| {
            let mut q = QueueItem::default();
            q.title = title.map(Into::into);
            q.artist = artist.map(Into::into);
            q
        };
        let s = Snapshot {
            up_next: vec![
                item(Some("Song"), Some("Band")),
                item(Some("Song"), None),
                item(None, Some("Band")),
                item(None, None),
                item(Some("Song"), None),
                item(None, None),
            ],
            ..Snapshot::default()
        };
        assert_eq!(
            opts(&[
                "Song - Band",
                "Song",
                "Band",
                "Unknown",
                "Song (2)",
                "Unknown (2)"
            ]),
            options(&s, SelectKind::UpNext)
        );
        assert_eq!(None, current(&s, SelectKind::UpNext, 0.0));
    }

    #[test]
    fn shuffle_and_repeat_options_match_their_modes() {
        let mut s = Snapshot::default();
        assert_eq!(None, current(&s, SelectKind::Shuffle, 0.0));
        assert_eq!(None, current(&s, SelectKind::Repeat, 0.0));
        // The option at each index gives the mode that is shown with the name of that option.
        for i in 0..SHUFFLE_OPTIONS.len() {
            s.shuffle = Some(shuffle_mode(i));
            let name = options(&s, SelectKind::Shuffle).swap_remove(i);
            assert_eq!(Some(name), current(&s, SelectKind::Shuffle, 0.0));
        }
        for i in 0..REPEAT_OPTIONS.len() {
            s.repeat = Some(repeat_mode(i));
            let name = options(&s, SelectKind::Repeat).swap_remove(i);
            assert_eq!(Some(name), current(&s, SelectKind::Repeat, 0.0));
        }
        assert_eq!(
            opts(&["Off", "Songs", "Albums"]),
            options(&s, SelectKind::Shuffle)
        );
        assert_eq!(
            opts(&["Off", "All", "One"]),
            options(&s, SelectKind::Repeat)
        );
        // A mode that is not in the list is shown as off.
        s.shuffle = Some(ShuffleMode::Unknown);
        s.repeat = Some(RepeatMode::Unknown);
        assert_eq!(
            Some(Cow::Borrowed("Off")),
            current(&s, SelectKind::Shuffle, 0.0)
        );
        assert_eq!(
            Some(Cow::Borrowed("Off")),
            current(&s, SelectKind::Repeat, 0.0)
        );
    }

    /// The command of the library for `cmd_id` and `params`, as the library parses it.
    fn library(cmd_id: &str, params: Value) -> Result<lib::SelectCommand, lib::CommandError> {
        use lib::EntityKind as _;
        lib::Select::parse_command(cmd_id, params.as_object().cloned().unwrap_or_default())
    }

    /// The operation of a command that the library takes.
    fn typed(cmd_id: &str, params: Value) -> Result<SelectOp, ServiceError> {
        op(library(cmd_id, params).expect("the library takes the command"))
    }

    /// The library checks `option`: absent or `null` is missing, another type is invalid.
    #[test]
    fn option_parameter_errors() {
        let missing = lib::CommandError::BadRequest("missing parameter: option".into());
        let invalid = lib::CommandError::BadRequest("invalid parameter: option".into());
        assert_eq!(Err(missing.clone()), library("select_option", json!({})));
        assert_eq!(
            Err(missing),
            library("select_option", json!({ "option": null }))
        );
        for value in [json!(1), json!(["a"])] {
            assert_eq!(
                Err(invalid.clone()),
                library("select_option", json!({ "option": value })),
                "{value}"
            );
        }
    }

    /// An absent or `null` cycle is `true`. The library refuses a cycle that is no bool.
    #[test]
    fn absent_cycle_parameter_uses_its_default() {
        for params in [json!({}), json!({ "cycle": null })] {
            assert_eq!(
                Ok(SelectOp::Next { cycle: true }),
                typed("select_next", params.clone()),
                "{params}"
            );
            assert_eq!(
                Ok(SelectOp::Previous { cycle: true }),
                typed("select_previous", params.clone()),
                "{params}"
            );
        }
        let invalid = lib::CommandError::BadRequest("invalid parameter: cycle".into());
        for value in [json!("no"), json!(0)] {
            for cmd_id in ["select_next", "select_previous"] {
                assert_eq!(
                    Err(invalid.clone()),
                    library(cmd_id, json!({ "cycle": value })),
                    "{cmd_id} {value}"
                );
            }
        }
    }

    #[test]
    fn select_commands() {
        assert_eq!(
            Ok(SelectOp::Option("b".into())),
            typed("select_option", json!({ "option": "b" }))
        );
        assert_eq!(
            Ok(SelectOp::Next { cycle: false }),
            typed("select_next", json!({ "cycle": false }))
        );
        assert_eq!(
            Ok(SelectOp::Previous { cycle: true }),
            typed("select_previous", json!({}))
        );
        assert_eq!(Ok(SelectOp::First), typed("select_first", json!({})));
        assert_eq!(Ok(SelectOp::Last), typed("select_last", json!({})));
    }

    /// Each command of the library gives the same operation as the JSON command with the same
    /// id and parameters, and its name is the command id.
    #[test]
    fn typed_commands_match_the_json_commands() {
        use strum::VariantNames;
        let params = json!({ "option": "b", "cycle": false });
        let map = params.as_object().cloned();
        for name in SelectCommand::VARIANTS {
            let cmd = library(name, params.clone()).expect("the library takes the command");
            assert_eq!(*name, command_name(&cmd));
            assert_eq!(command(name, map.as_ref()), op(cmd), "{name}");
        }
    }

    #[test]
    fn json_option_parameter_errors() {
        let bad = |text: &str| Err(ServiceError::BadRequest(text.into()));
        assert_eq!(
            bad("Missing parameter: option"),
            command("select_option", None)
        );
        let p = json!({}).as_object().cloned();
        assert_eq!(
            bad("Missing parameter: option"),
            command("select_option", p.as_ref())
        );
        for value in [json!(null), json!(1), json!(["a"])] {
            let p = json!({ "option": value }).as_object().cloned();
            assert_eq!(
                bad("Invalid parameter: option"),
                command("select_option", p.as_ref()),
                "{value}"
            );
        }
    }

    #[test]
    fn json_bad_cycle_parameter_uses_its_default() {
        for value in [json!("no"), json!(null), json!(0)] {
            let p = json!({ "cycle": value }).as_object().cloned();
            assert_eq!(
                Ok(SelectOp::Next { cycle: true }),
                command("select_next", p.as_ref()),
                "{value}"
            );
            assert_eq!(
                Ok(SelectOp::Previous { cycle: true }),
                command("select_previous", p.as_ref()),
                "{value}"
            );
        }
    }

    #[test]
    fn json_select_commands() {
        let p = json!({ "option": "b" }).as_object().cloned();
        assert_eq!(
            SelectOp::Option("b".into()),
            command("select_option", p.as_ref()).expect("ok")
        );
        let p = json!({ "cycle": false }).as_object().cloned();
        assert_eq!(
            SelectOp::Next { cycle: false },
            command("select_next", p.as_ref()).expect("ok")
        );
        assert_eq!(
            SelectOp::Previous { cycle: true },
            command("select_previous", None).expect("ok")
        );
    }

    #[test]
    fn typed_update_of_a_select() {
        let attrs = json!({ "state": "ON", "current_option": "b", "options": ["a", "b"] });
        let attrs = attrs.as_object().cloned().expect("object");
        let expected = lib::SelectUpdate::new()
            .state(lib::SelectState::On)
            .current_option("b")
            .options(["a", "b"]);
        assert_eq!(Some(expected), update(attrs));
    }
}
