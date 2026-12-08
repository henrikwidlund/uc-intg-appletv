// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Remote entity: buttons, UI page and commands. Commands use the media player mapping.

use crate::device::state::{Power, Snapshot};
use crate::entities::media_player::{self, Action, SimpleCommand};
use crate::errors::ServiceError;
use crate::logging::RemoteText;
use serde_json::{Map, Value, json};
use std::str::FromStr;
use std::time::Duration;
use uc_api::intg::{
    AvailableIntgEntity, IntgRemoteCommand, IntgRemoteFeature, IntgRemoteOptionField,
};

/// Highest repeat count of a command.
const MAX_REPEAT: u64 = 20;
/// Most presses of a command sequence: the number of commands in the sequence times the
/// repeat count that is used. Each command counts, also one that is no key. The device command
/// lock is held for the whole run. A `stop_send` or a new command for the device ends the run.
const MAX_PRESSES: u64 = 200;
/// Longest hold time of a key in milliseconds. The device command lock is held for this time.
/// A `stop_send` or a new command for the device ends the hold.
const MAX_HOLD_MS: u64 = 10_000;
/// Longest pause between commands in milliseconds.
const MAX_DELAY_MS: u64 = 5_000;
/// Longest command name that is made lowercase. All media player command names fit.
const MAX_COMMAND_LEN: usize = 32;

/// Media player commands offered as simple commands of the remote.
const MEDIA_PLAYER_COMMANDS: &[&str] = &[
    "BACK",
    "HOME",
    "VOLUME_UP",
    "VOLUME_DOWN",
    "MUTE",
    "UNMUTE",
    "MUTE_TOGGLE",
    "CURSOR_UP",
    "CURSOR_DOWN",
    "CURSOR_LEFT",
    "CURSOR_RIGHT",
    "CURSOR_ENTER",
    "CHANNEL_UP",
    "CHANNEL_DOWN",
    "PREVIOUS",
    "PLAY_PAUSE",
    "NEXT",
    "MENU",
    "STOP",
    "GUIDE",
    "CONTEXT_MENU",
];

pub fn definition(mut entity: AvailableIntgEntity) -> AvailableIntgEntity {
    use strum::VariantArray;

    entity.features = Some(
        [
            IntgRemoteFeature::SendCmd,
            IntgRemoteFeature::OnOff,
            IntgRemoteFeature::Toggle,
        ]
        .iter()
        .map(|f| f.as_ref().to_string())
        .collect(),
    );
    let simple: Vec<&str> = MEDIA_PLAYER_COMMANDS
        .iter()
        .copied()
        .chain(SimpleCommand::VARIANTS.iter().map(AsRef::as_ref))
        .collect();
    let mut options = Map::new();
    options.insert(
        IntgRemoteOptionField::SimpleCommands.as_ref().into(),
        json!(simple),
    );
    options.insert(
        IntgRemoteOptionField::ButtonMapping.as_ref().into(),
        button_mapping(),
    );
    options.insert(
        IntgRemoteOptionField::UserInterface.as_ref().into(),
        json!({ "pages": [main_page()] }),
    );
    entity.options = Some(options);
    entity
}

/// Entity state of the remote.
pub fn state(s: &Snapshot) -> &'static str {
    if !s.connected {
        "UNAVAILABLE"
    } else if s.power == Power::Off {
        "OFF"
    } else {
        "ON"
    }
}

fn button_mapping() -> Value {
    let short =
        |button: &str, cmd: &str| json!({ "button": button, "short_press": { "cmd_id": cmd } });
    json!([
        short("BACK", "BACK"),
        short("DPAD_DOWN", "CURSOR_DOWN"),
        short("DPAD_LEFT", "CURSOR_LEFT"),
        short("DPAD_RIGHT", "CURSOR_RIGHT"),
        short("DPAD_MIDDLE", "CURSOR_ENTER"),
        short("DPAD_UP", "CURSOR_UP"),
        short("VOLUME_UP", "VOLUME_UP"),
        short("VOLUME_DOWN", "VOLUME_DOWN"),
        short("MUTE", "MUTE_TOGGLE"),
        short("POWER", "TOGGLE"),
        short("PREV", SimpleCommand::RewindBegin.as_ref()),
        short("PLAY", "PLAY_PAUSE"),
        short("NEXT", SimpleCommand::FastForwardBegin.as_ref()),
        short("STOP", "STOP"),
        short("MENU", "CONTEXT_MENU"),
        short("CHANNEL_UP", "CHANNEL_UP"),
        short("CHANNEL_DOWN", "CHANNEL_DOWN"),
        short("HOME", "HOME"),
    ])
}

fn main_page() -> Value {
    let item = |y: u8, cmd: &str, text: &str| {
        json!({
            "command": { "cmd_id": cmd },
            "location": { "x": 0, "y": y },
            "size": { "height": 1, "width": 1 },
            "text": text,
            "type": "text",
        })
    };
    json!({
        "page_id": "apple_tv_commands_main",
        "name": "Main",
        "grid": { "width": 1, "height": 4 },
        "items": [
            item(0, SimpleCommand::AppSwitcher.as_ref(), "App Switcher"),
            item(1, SimpleCommand::Screensaver.as_ref(), "Screensaver"),
            item(2, SimpleCommand::ControlCenter.as_ref(), "Control Center"),
            item(3, "GUIDE", "Guide"),
        ],
    })
}

/// Commands of the remote entity.
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteRun {
    /// Actions to run in order.
    pub actions: Vec<Action>,
    /// Number of runs of the whole list.
    pub repeat: u64,
    /// Pause between commands.
    pub delay: Duration,
}

impl RemoteRun {
    /// A run that takes time: more than one command, a repeat or a held key. The delay is only
    /// used between commands, so it alone does not make a run long.
    /// `stop_send` and a new command for the device stop only such runs.
    pub fn is_long(&self) -> bool {
        self.actions.len() > 1
            || self.repeat > 1
            || self.actions.iter().any(|a| matches!(a, Action::Hold(..)))
    }
}

/// Map a remote entity command.
pub fn command(
    cmd_id: &str,
    params: Option<&Map<String, Value>>,
) -> Result<RemoteRun, ServiceError> {
    let cmd = IntgRemoteCommand::from_str(cmd_id).map_err(|_| {
        ServiceError::BadRequest(format!("Unknown command: {}", RemoteText(cmd_id)))
    })?;
    let single = |action| RemoteRun {
        actions: vec![action],
        repeat: 1,
        delay: Duration::ZERO,
    };
    match cmd {
        IntgRemoteCommand::On => Ok(single(Action::On)),
        IntgRemoteCommand::Off => Ok(single(Action::Off)),
        IntgRemoteCommand::Toggle => Ok(single(Action::Toggle)),
        IntgRemoteCommand::SendCmd => {
            let command = media_player::param_str(params, "command")?;
            let action = with_hold(map_command(command)?, hold(params));
            Ok(RemoteRun {
                actions: vec![action],
                repeat: repeat(params),
                delay: delay(params),
            })
        }
        IntgRemoteCommand::SendCmdSequence => {
            let sequence = media_player::param(params, "sequence")?
                .as_array()
                .ok_or_else(|| media_player::invalid_param("sequence"))?;
            let repeat = repeat(params);
            let presses = (sequence.len() as u64).saturating_mul(repeat);
            if presses > MAX_PRESSES {
                return Err(ServiceError::BadRequest(format!(
                    "Sequence too long: {presses} presses, the limit is {MAX_PRESSES}"
                )));
            }
            let hold = hold(params);
            let actions = sequence
                .iter()
                .map(|c| {
                    c.as_str()
                        .ok_or_else(|| media_player::invalid_param("sequence"))
                        .and_then(map_command)
                        .map(|a| with_hold(a, hold))
                })
                .collect::<Result<_, _>>()?;
            Ok(RemoteRun {
                actions,
                repeat,
                delay: delay(params),
            })
        }
        // The device actor handles it before the parameters are checked.
        IntgRemoteCommand::StopSend => Err(ServiceError::NotSupported(cmd_id.into())),
    }
}

/// Map a command name: simple commands as they are, media player commands in lower case.
fn map_command(command: &str) -> Result<Action, ServiceError> {
    if command.starts_with("remote.") {
        return Err(ServiceError::BadRequest(format!(
            "Unsupported command: {}",
            RemoteText(command)
        )));
    }
    if SimpleCommand::from_str(command).is_ok() {
        return media_player::command(command, None);
    }
    // Lowercase on the stack. A longer name is not a known command.
    let mut buf = [0u8; MAX_COMMAND_LEN];
    let Some(lower) = buf.get_mut(..command.len()) else {
        return media_player::command(command, None);
    };
    lower.copy_from_slice(command.as_bytes());
    lower.make_ascii_lowercase();
    // Only ASCII letters changed, so the bytes are still UTF-8.
    media_player::command(std::str::from_utf8(lower).unwrap_or(command), None)
}

/// Repeat count. The Remote sends 4 for a held button: this is changed to 1 until the
/// Remote is fixed.
fn repeat(params: Option<&Map<String, Value>>) -> u64 {
    match param_u64(params, "repeat") {
        0 | 4 => 1,
        r => r.min(MAX_REPEAT),
    }
}

/// Time before a key is released. 0 is a normal press.
fn hold(params: Option<&Map<String, Value>>) -> Duration {
    Duration::from_millis(param_u64(params, "hold").min(MAX_HOLD_MS))
}

/// Hold the key of `action` for `hold`. Actions without a key are not changed. `hold` does not
/// apply to the volume keys and `PLAY_PAUSE_KEY`: see [`Action::key`]. For a hold action, `hold`
/// replaces its time.
fn with_hold(action: Action, hold: Duration) -> Action {
    match action.key() {
        Some(key) if !hold.is_zero() => Action::Hold(key, hold),
        _ => action,
    }
}

fn delay(params: Option<&Map<String, Value>>) -> Duration {
    Duration::from_millis(param_u64(params, "delay").min(MAX_DELAY_MS))
}

/// Optional number parameter. 0 if it is absent or has a bad value.
fn param_u64(params: Option<&Map<String, Value>>, name: &str) -> u64 {
    params
        .and_then(|p| p.get(name))
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        })
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratv::Key;

    fn params(v: Value) -> Map<String, Value> {
        v.as_object().cloned().expect("object")
    }

    #[test]
    fn ui_page_commands_are_known() {
        let page = main_page();
        let items = page["items"].as_array().expect("items");
        assert_eq!(page["grid"]["height"].as_u64(), Some(items.len() as u64));
        for item in items {
            let cmd = item["command"]["cmd_id"].as_str().expect("cmd_id");
            assert!(map_command(cmd).is_ok(), "{cmd}");
        }
    }

    #[test]
    fn advertised_commands_are_known() {
        let cfg = crate::config_store::tests::device();
        let entity = crate::entities::definition(&cfg, crate::entities::EntityKind::Remote);
        let options = entity.options.expect("options");
        let simple = options["simple_commands"]
            .as_array()
            .expect("simple_commands");
        let mut names: Vec<&str> = simple.iter().map(|c| c.as_str().expect("name")).collect();
        for cmd in &names {
            assert!(map_command(cmd).is_ok(), "{cmd}");
        }
        assert!(names.contains(&"UNMUTE"));
        names.sort_unstable();
        let count = names.len();
        names.dedup();
        assert_eq!(count, names.len(), "repeated simple command");
        assert_eq!(Action::Mute(false), map_command("UNMUTE").expect("ok"));
        let mapping = button_mapping();
        for entry in mapping.as_array().expect("mapping") {
            let cmd = entry["short_press"]["cmd_id"].as_str().expect("cmd_id");
            assert!(map_command(cmd).is_ok(), "{cmd}");
        }
    }

    #[test]
    fn command_names_fit_the_lowercase_buffer() {
        use strum::VariantNames;
        let longest = uc_api::MediaPlayerCommand::VARIANTS
            .iter()
            .map(|n| n.len())
            .max();
        assert!(longest.is_some_and(|n| n <= MAX_COMMAND_LEN), "{longest:?}");
        assert!(map_command("CURSOR_UP").is_ok());
        assert!(map_command("Cursor_Up").is_ok());
        assert!(map_command(&"A".repeat(MAX_COMMAND_LEN + 1)).is_err());
        assert!(map_command("CURSOR_ÜP").is_err());
    }

    #[test]
    fn send_cmd() {
        let p = params(json!({ "command": "CURSOR_UP", "repeat": 3, "delay": 100 }));
        let run = command("send_cmd", Some(&p)).expect("ok");
        assert_eq!(vec![Action::Press(Key::Up)], run.actions);
        assert_eq!(3, run.repeat);
        assert_eq!(Duration::from_millis(100), run.delay);
    }

    #[test]
    fn long_runs() {
        let run = |v: Value| command("send_cmd", Some(&params(v))).expect("ok");
        assert!(!run(json!({ "command": "HOME" })).is_long());
        assert!(run(json!({ "command": "HOME", "repeat": 2 })).is_long());
        assert!(!run(json!({ "command": "HOME", "delay": 100 })).is_long());
        assert!(run(json!({ "command": "HOME", "hold": 1000 })).is_long());
        let p = params(json!({ "sequence": ["HOME", "BACK"] }));
        assert!(
            command("send_cmd_sequence", Some(&p))
                .expect("ok")
                .is_long()
        );
        let p = params(json!({ "sequence": ["HOME"] }));
        assert!(
            !command("send_cmd_sequence", Some(&p))
                .expect("ok")
                .is_long()
        );
    }

    #[test]
    fn repeat_quirk() {
        for (value, expected) in [(0, 1), (1, 1), (4, 1), (5, 5), (50, MAX_REPEAT)] {
            let p = params(json!({ "command": "HOME", "repeat": value }));
            assert_eq!(
                expected,
                command("send_cmd", Some(&p)).expect("ok").repeat,
                "repeat {value}"
            );
        }
    }

    #[test]
    fn hold_turns_key_into_long_press() {
        let p = params(json!({ "command": "CURSOR_ENTER", "hold": 2000 }));
        let run = command("send_cmd", Some(&p)).expect("ok");
        assert_eq!(
            vec![Action::Hold(Key::Select, Duration::from_secs(2))],
            run.actions
        );

        let p = params(json!({ "command": "CONTEXT_MENU" }));
        let run = command("send_cmd", Some(&p)).expect("ok");
        assert_eq!(vec![Action::ContextMenu], run.actions);
    }

    #[test]
    fn play_pause_hold() {
        let p = params(json!({ "command": "PLAY_PAUSE_HOLD" }));
        let run = command("send_cmd", Some(&p)).expect("ok");
        assert_eq!(
            vec![Action::Hold(Key::PlayPause, Duration::from_secs(1))],
            run.actions
        );
        assert!(run.is_long());
        // `hold` sets another time.
        let p = params(json!({ "command": "PLAY_PAUSE_HOLD", "hold": 2000 }));
        assert_eq!(
            vec![Action::Hold(Key::PlayPause, Duration::from_secs(2))],
            command("send_cmd", Some(&p)).expect("ok").actions
        );
    }

    #[test]
    fn hold_and_delay_are_limited() {
        let p = params(json!({ "command": "CURSOR_ENTER", "hold": u64::MAX, "delay": "999999" }));
        let run = command("send_cmd", Some(&p)).expect("ok");
        assert_eq!(
            vec![Action::Hold(
                Key::Select,
                Duration::from_millis(MAX_HOLD_MS)
            )],
            run.actions
        );
        assert_eq!(Duration::from_millis(MAX_DELAY_MS), run.delay);

        let p = params(json!({ "sequence": ["HOME"], "delay": 60_000 }));
        let run = command("send_cmd_sequence", Some(&p)).expect("ok");
        assert_eq!(Duration::from_millis(MAX_DELAY_MS), run.delay);
    }

    #[test]
    fn sequence() {
        let p = params(json!({ "sequence": ["HOME", "APP_SWITCHER", "cursor_down"] }));
        let run = command("send_cmd_sequence", Some(&p)).expect("ok");
        assert_eq!(
            vec![
                Action::Press(Key::Home),
                Action::AppSwitcher,
                Action::Press(Key::Down)
            ],
            run.actions
        );

        // `hold` is used for each key. Actions without a key stay as they are.
        let p = params(json!({ "sequence": ["HOME", "APP_SWITCHER"], "hold": 500 }));
        let run = command("send_cmd_sequence", Some(&p)).expect("ok");
        let hold = Duration::from_millis(500);
        assert_eq!(
            vec![Action::Hold(Key::Home, hold), Action::AppSwitcher],
            run.actions
        );
    }

    #[test]
    fn hold_does_not_apply_to_volume_and_play_pause_key() {
        for (name, action) in [
            ("VOLUME_UP", Action::VolumeUp),
            ("VOLUME_DOWN", Action::VolumeDown),
            ("PLAY_PAUSE_KEY", Action::PlayPauseKey),
        ] {
            let p = params(json!({ "command": name, "hold": 1000 }));
            let run = command("send_cmd", Some(&p)).expect("ok");
            assert_eq!(vec![action], run.actions, "{name}");
            assert!(!run.is_long(), "{name}");
        }
    }

    #[test]
    fn sequence_press_limit() {
        let run = |len: usize, repeat: u64| {
            let p = params(json!({ "sequence": vec!["HOME"; len], "repeat": repeat }));
            command("send_cmd_sequence", Some(&p))
        };
        let refused = |presses: u64| {
            Err(ServiceError::BadRequest(format!(
                "Sequence too long: {presses} presses, the limit is 200"
            )))
        };
        assert_eq!(200, run(200, 1).expect("ok").actions.len());
        assert_eq!(refused(201), run(201, 1));
        assert_eq!(10, run(10, 20).expect("ok").actions.len());
        assert_eq!(refused(220), run(11, 20));
        // The repeat count that is used counts: 0 and 4 are 1, and 20 is the highest.
        assert!(run(200, 0).is_ok());
        assert!(run(200, 4).is_ok());
        assert_eq!(refused(400), run(200, 2));
        assert_eq!(refused(220), run(11, 50));
        // Each command counts, also one that is no key.
        let p = params(json!({ "sequence": vec!["APP_SWITCHER"; 201] }));
        assert_eq!(refused(201), command("send_cmd_sequence", Some(&p)));
        // The limit is checked before the command names.
        let p = params(json!({ "sequence": vec!["no_command"; 201] }));
        assert_eq!(refused(201), command("send_cmd_sequence", Some(&p)));
        // `send_cmd` has no such limit: its repeat limit is lower.
        let p = params(json!({ "command": "HOME", "repeat": 20 }));
        assert!(command("send_cmd", Some(&p)).is_ok());
    }

    #[test]
    fn parameter_error_texts() {
        let bad = |text: &str| Err(ServiceError::BadRequest(text.into()));
        for (cmd, name) in [("send_cmd", "command"), ("send_cmd_sequence", "sequence")] {
            let missing = bad(&format!("Missing parameter: {name}"));
            assert_eq!(missing, command(cmd, None), "{cmd}");
            let p = params(json!({ "repeat": 2 }));
            assert_eq!(missing, command(cmd, Some(&p)), "{cmd}");
            // JSON `null` is present, so it is invalid. So is a wrong type.
            for value in [json!(null), json!(1), json!({})] {
                let p = params(json!({ name: value }));
                assert_eq!(
                    bad(&format!("Invalid parameter: {name}")),
                    command(cmd, Some(&p)),
                    "{cmd} {value}"
                );
            }
        }
        // A sequence entry that is no text.
        for entry in [json!(null), json!(1)] {
            let p = params(json!({ "sequence": ["HOME", entry] }));
            assert_eq!(
                bad("Invalid parameter: sequence"),
                command("send_cmd_sequence", Some(&p))
            );
        }
        // An unknown name keeps its own text.
        let p = params(json!({ "sequence": ["HOME", "no_command"] }));
        assert_eq!(
            bad("Unknown command: \"no_command\""),
            command("send_cmd_sequence", Some(&p))
        );
    }

    #[test]
    fn bad_optional_parameters_use_their_defaults() {
        let expected = RemoteRun {
            actions: vec![Action::Press(Key::Select)],
            repeat: 1,
            delay: Duration::ZERO,
        };
        for bad in [
            json!({ "repeat": "x", "hold": -1, "delay": null }),
            json!({ "repeat": null, "hold": "x", "delay": -1 }),
            json!({ "repeat": -1, "hold": null, "delay": "x" }),
            json!({ "repeat": 1.5, "hold": [1], "delay": {} }),
        ] {
            let mut p = params(bad.clone());
            p.insert("command".into(), "CURSOR_ENTER".into());
            assert_eq!(Ok(expected.clone()), command("send_cmd", Some(&p)), "{bad}");
            p.insert("sequence".into(), json!(["CURSOR_ENTER"]));
            assert_eq!(
                Ok(expected.clone()),
                command("send_cmd_sequence", Some(&p)),
                "{bad}"
            );
        }
    }

    #[test]
    fn rejects_remote_prefix() {
        let p = params(json!({ "command": "remote.on" }));
        assert!(command("send_cmd", Some(&p)).is_err());
    }

    // The `#[proptest]` macro writes paths that the lint finds too long.
    #[allow(unused_qualifications)]
    mod props {
        use super::super::{Action, MAX_DELAY_MS, MAX_HOLD_MS, MAX_REPEAT, command};
        use super::params;
        use crate::entities::media_player::SimpleCommand;
        use proptest::prelude::*;
        use serde_json::{Value, json};
        use std::time::Duration;
        use strum::VariantArray;
        use test_strategy::proptest;

        /// Command ids of the remote entity.
        const REMOTE_IDS: &[&str] = &[
            "on",
            "off",
            "toggle",
            "send_cmd",
            "send_cmd_sequence",
            "stop_send",
        ];

        /// Media player command names that are also remote commands.
        const MEDIA_NAMES: &[&str] = &["play_pause", "cursor_up", "home", "volume_up"];

        /// A simple command, a media player command in any case, a `remote.` name, a name that is
        /// too long, or any text.
        fn name() -> impl Strategy<Value = String> {
            prop_oneof![
                prop::sample::select(SimpleCommand::VARIANTS).prop_map(|c| c.as_ref().to_owned()),
                (prop::sample::select(MEDIA_NAMES), any::<bool>()).prop_map(|(n, upper)| {
                    if upper {
                        n.to_ascii_uppercase()
                    } else {
                        n.to_owned()
                    }
                }),
                "remote\\.[a-z_]{0,10}",
                "[a-z_]{33,40}",
                any::<String>(),
            ]
        }

        /// Null, a number or text, also small numbers and numbers as text.
        fn value() -> impl Strategy<Value = Value> {
            prop_oneof![
                Just(Value::Null),
                (0u64..30).prop_map(Value::from),
                any::<u64>().prop_map(Value::from),
                any::<i64>().prop_map(Value::from),
                any::<f64>().prop_map(Value::from),
                (" ?", any::<u64>(), " ?").prop_map(|(a, n, b)| Value::from(format!("{a}{n}{b}"))),
                any::<String>().prop_map(Value::from),
            ]
        }

        /// Any command name, repeat, delay and hold: no panic, and the values stay in their
        /// limits.
        #[proptest]
        fn send_cmd_limits(
            #[strategy(name())] name: String,
            #[strategy(value())] repeat: Value,
            #[strategy(value())] delay: Value,
            #[strategy(value())] hold: Value,
        ) {
            let p = params(json!({
                "command": name, "repeat": repeat, "delay": delay, "hold": hold
            }));
            if let Ok(run) = command("send_cmd", Some(&p)) {
                prop_assert!((1..=MAX_REPEAT).contains(&run.repeat));
                prop_assert!(run.delay <= Duration::from_millis(MAX_DELAY_MS));
                for action in &run.actions {
                    if let Action::Hold(_, hold) = action {
                        prop_assert!(*hold <= Duration::from_millis(MAX_HOLD_MS));
                    }
                }
            }
        }

        /// Any command id, with or without parameters, a `command` of any kind, and a `sequence`
        /// that is a list of names and other values or no list: no panic.
        #[proptest]
        fn command_never_panics(
            #[strategy(prop_oneof![
                prop::sample::select(REMOTE_IDS).prop_map(str::to_owned),
                any::<String>(),
            ])]
            cmd_id: String,
            #[strategy(prop_oneof![name().prop_map(Value::from), value()])] cmd: Value,
            #[strategy(prop_oneof![
                prop::collection::vec(prop_oneof![name().prop_map(Value::from), value()], 0..6)
                    .prop_map(Value::from),
                value(),
            ])]
            sequence: Value,
            with_params: bool,
        ) {
            let p = params(json!({ "command": cmd, "sequence": sequence }));
            let _ = command(&cmd_id, with_params.then_some(&p));
        }

        /// A sequence of simple commands gives one action for each command.
        #[proptest]
        fn sequence_of_simple_commands(
            #[strategy(prop::collection::vec(prop::sample::select(SimpleCommand::VARIANTS), 1..8))]
            commands: Vec<SimpleCommand>,
        ) {
            let names: Vec<&str> = commands.iter().map(AsRef::as_ref).collect();
            let p = params(json!({ "sequence": names }));
            let run = command("send_cmd_sequence", Some(&p)).expect("sequence");
            prop_assert_eq!(names.len(), run.actions.len());
        }
    }
}
