// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Remote entity: buttons, UI page and commands. Commands use the media player mapping.

use crate::config_store::DeviceConfig;
use crate::device::state::{Power, Snapshot};
use crate::entities::media_player::{self, Action, SimpleCommand};
use crate::entities::{EntityKind, entity_name};
use crate::errors::ServiceError;
use crate::logging::RemoteText;
use serde_json::{Map, Value, json};
use std::str::FromStr;
use std::time::Duration;
use uc_api::intg::{
    AvailableIntgEntity, IntgRemoteCommand, IntgRemoteFeature, IntgRemoteOptionField,
};
use ucr_integration::entity as lib;
use ucr_integration::entity::ui::{ButtonMapping, Item, Page, PhysicalButton, UiCommand};

/// Highest repeat count of a command.
const MAX_REPEAT: u64 = 20;
/// Most presses of a command sequence: the number of commands in the sequence times the
/// repeat count that is used. Each command counts, also one that is no key. The device command
/// lock is held for the whole run. A new command for the device ends the run.
const MAX_PRESSES: u64 = 200;
/// Longest hold time of a key in milliseconds. The device command lock is held for this time.
/// A new command for the device ends the hold.
const MAX_HOLD_MS: u64 = 10_000;
/// [`MAX_HOLD_MS`] as a duration.
const MAX_HOLD: Duration = Duration::from_millis(MAX_HOLD_MS);
/// Longest pause between commands in milliseconds.
const MAX_DELAY_MS: u64 = 5_000;
/// [`MAX_DELAY_MS`] as a duration.
const MAX_DELAY: Duration = Duration::from_millis(MAX_DELAY_MS);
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

/// Simple commands of the remote: [`MEDIA_PLAYER_COMMANDS`], then the [`SimpleCommand`] names.
fn simple_commands() -> impl Iterator<Item = &'static str> {
    use strum::VariantArray;

    MEDIA_PLAYER_COMMANDS
        .iter()
        .copied()
        .chain(SimpleCommand::VARIANTS.iter().map(AsRef::as_ref))
}

pub fn definition(mut entity: AvailableIntgEntity) -> AvailableIntgEntity {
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
    let simple: Vec<&str> = simple_commands().collect();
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

/// The remote entity of a device, for `ucr-integration`.
#[cfg_attr(not(test), allow(dead_code))]
pub fn entity(cfg: &DeviceConfig) -> lib::Entity<lib::Remote> {
    let kind = EntityKind::Remote;
    lib::Remote::entity(kind.entity_id(&cfg.key), entity_name(&cfg.name, kind))
        .with_features([
            lib::RemoteFeature::SendCmd,
            lib::RemoteFeature::OnOff,
            lib::RemoteFeature::Toggle,
        ])
        .with_simple_commands(simple_commands())
        .with_button_mapping(typed_button_mapping())
        .with_user_interface(lib::ui::UserInterface::new().page(typed_main_page()))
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

/// [`button_mapping`] for `ucr-integration`. POWER sends the `toggle` command of the entity: a
/// button can only send a simple command or a command of the entity.
fn typed_button_mapping() -> [ButtonMapping; 18] {
    use PhysicalButton as B;
    let short = |button, cmd: &str| ButtonMapping::new(button).short_press(cmd);
    [
        short(B::Back, "BACK"),
        short(B::DpadDown, "CURSOR_DOWN"),
        short(B::DpadLeft, "CURSOR_LEFT"),
        short(B::DpadRight, "CURSOR_RIGHT"),
        short(B::DpadMiddle, "CURSOR_ENTER"),
        short(B::DpadUp, "CURSOR_UP"),
        short(B::VolumeUp, "VOLUME_UP"),
        short(B::VolumeDown, "VOLUME_DOWN"),
        short(B::Mute, "MUTE_TOGGLE"),
        ButtonMapping::new(B::Power).short_press(UiCommand::toggle()),
        short(B::Prev, SimpleCommand::RewindBegin.as_ref()),
        short(B::Play, "PLAY_PAUSE"),
        short(B::Next, SimpleCommand::FastForwardBegin.as_ref()),
        short(B::Stop, "STOP"),
        short(B::Menu, "CONTEXT_MENU"),
        short(B::ChannelUp, "CHANNEL_UP"),
        short(B::ChannelDown, "CHANNEL_DOWN"),
        short(B::Home, "HOME"),
    ]
}

/// [`main_page`] for `ucr-integration`.
fn typed_main_page() -> Page {
    let item = |y: u32, cmd: &str, text: &str| Item::text(text).command(cmd).at(0, y).size(1, 1);
    Page::new("apple_tv_commands_main", "Main")
        .grid(1, 4)
        .item(item(0, SimpleCommand::AppSwitcher.as_ref(), "App Switcher"))
        .item(item(1, SimpleCommand::Screensaver.as_ref(), "Screensaver"))
        .item(item(
            2,
            SimpleCommand::ControlCenter.as_ref(),
            "Control Center",
        ))
        .item(item(3, "GUIDE", "Guide"))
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
    /// A run of one action, once, without a delay.
    pub fn once(action: Action) -> Self {
        Self {
            actions: vec![action],
            repeat: 1,
            delay: Duration::ZERO,
        }
    }

    /// A run that takes time: more than one command, a repeat or a held key. The delay is only
    /// used between commands, so it alone does not make a run long.
    /// A new command for the device stops only such runs.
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
    let single = RemoteRun::once;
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
        // Not offered: a new command for the device ends a long run.
        IntgRemoteCommand::StopSend => Err(ServiceError::NotSupported(cmd_id.into())),
    }
}

/// Map a remote command of the library. The library has checked the parameters and limits them
/// to its own maximums. This applies the limits of this driver and the `repeat: 4` rule, see
/// [`limit_repeat`].
#[cfg_attr(not(test), allow(dead_code))]
pub fn run(cmd: lib::RemoteCommand) -> Result<RemoteRun, ServiceError> {
    use lib::RemoteCommand as C;
    let single = RemoteRun::once;
    match cmd {
        C::On => Ok(single(Action::On)),
        C::Off => Ok(single(Action::Off)),
        C::Toggle => Ok(single(Action::Toggle)),
        C::Send {
            command,
            repeat,
            delay,
            hold,
            ..
        } => Ok(RemoteRun {
            actions: vec![with_hold(map_command(&command)?, hold.min(MAX_HOLD))],
            repeat: limit_repeat(u64::from(repeat)),
            delay: delay.unwrap_or_default().min(MAX_DELAY),
        }),
        C::SendSequence {
            sequence,
            repeat,
            delay,
            hold,
            ..
        } => {
            let repeat = limit_repeat(u64::from(repeat));
            let presses = (sequence.len() as u64).saturating_mul(repeat);
            if presses > MAX_PRESSES {
                return Err(ServiceError::BadRequest(format!(
                    "Sequence too long: {presses} presses, the limit is {MAX_PRESSES}"
                )));
            }
            let hold = hold.min(MAX_HOLD);
            let actions = sequence
                .iter()
                .map(|c| map_command(c).map(|a| with_hold(a, hold)))
                .collect::<Result<_, _>>()?;
            Ok(RemoteRun {
                actions,
                repeat,
                delay: delay.unwrap_or_default().min(MAX_DELAY),
            })
        }
        other => Err(ServiceError::NotSupported(command_name(&other).into())),
    }
}

/// Name of a remote command of the library, for the log: the command id. `"unknown"` for a
/// command that this driver does not know.
#[cfg_attr(not(test), allow(dead_code))]
pub fn command_name(cmd: &lib::RemoteCommand) -> &'static str {
    use lib::RemoteCommand as C;
    let wire: &'static IntgRemoteCommand = match cmd {
        C::On => &IntgRemoteCommand::On,
        C::Off => &IntgRemoteCommand::Off,
        C::Toggle => &IntgRemoteCommand::Toggle,
        C::Send { .. } => &IntgRemoteCommand::SendCmd,
        C::SendSequence { .. } => &IntgRemoteCommand::SendCmdSequence,
        _ => return "unknown",
    };
    wire.as_ref()
}

/// Typed update from the attributes of the remote: its state. `None` without a known state.
#[cfg_attr(not(test), allow(dead_code))]
pub fn update(attrs: Map<String, Value>) -> Option<lib::RemoteUpdate> {
    use lib::RemoteState as S;
    let state = match attrs.get("state")?.as_str()? {
        "ON" => S::On,
        "OFF" => S::Off,
        "UNAVAILABLE" => S::Unavailable,
        "UNKNOWN" => S::Unknown,
        _ => return None,
    };
    Some(lib::RemoteUpdate::new().state(state))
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

/// Repeat count of the JSON command, see [`limit_repeat`].
fn repeat(params: Option<&Map<String, Value>>) -> u64 {
    limit_repeat(param_u64(params, "repeat"))
}

/// The repeat count that is used: 0 is 1, at most [`MAX_REPEAT`]. The Remote sends 4 for a held
/// button: this is changed to 1 until the Remote is fixed.
const fn limit_repeat(repeat: u64) -> u64 {
    match repeat {
        0 | 4 => 1,
        r if r > MAX_REPEAT => MAX_REPEAT,
        r => r,
    }
}

/// Time before a key is released. 0 is a normal press.
fn hold(params: Option<&Map<String, Value>>) -> Duration {
    Duration::from_millis(param_u64(params, "hold")).min(MAX_HOLD)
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
    Duration::from_millis(param_u64(params, "delay")).min(MAX_DELAY)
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

    /// The command of the library for `cmd_id` and `params`, as the library parses it.
    fn library(cmd_id: &str, params: Value) -> Result<lib::RemoteCommand, lib::CommandError> {
        use lib::EntityKind as _;
        lib::Remote::parse_command(cmd_id, params.as_object().cloned().unwrap_or_default())
    }

    /// The run of a command that the library takes.
    fn typed(cmd_id: &str, params: Value) -> Result<RemoteRun, ServiceError> {
        run(library(cmd_id, params).expect("the library takes the command"))
    }

    /// The error of the library for a command that it refuses.
    fn refused(cmd_id: &str, params: Value) -> lib::CommandError {
        library(cmd_id, params).expect_err("the library refuses the command")
    }

    /// The run of a command of a button or a page item: a command of the entity (`remote.` and
    /// its id) with its parameters, or a simple command, which comes as `send_cmd`.
    fn ui_command_run(command: &Value) -> Result<RemoteRun, ServiceError> {
        let cmd_id = command["cmd_id"].as_str().expect("cmd_id");
        cmd_id.strip_prefix("remote.").map_or_else(
            || typed("send_cmd", json!({ "command": cmd_id })),
            |id| typed(id, command.get("params").cloned().unwrap_or_default()),
        )
    }

    /// The definition of the typed remote entity, as a Remote gets it.
    async fn typed_definition() -> Value {
        let cfg = crate::config_store::tests::device();
        let available = crate::entities::tests::available_entities(&cfg).await;
        available
            .into_iter()
            .find(|e| e["entity_type"] == "remote")
            .expect("the remote entity")
    }

    #[tokio::test]
    async fn ui_page_commands_are_known() {
        let entity = typed_definition().await;
        let pages = entity["options"]["user_interface"]["pages"]
            .as_array()
            .expect("pages");
        assert_eq!(1, pages.len());
        let items = pages[0]["items"].as_array().expect("items");
        assert_eq!(
            pages[0]["grid"]["height"].as_u64(),
            Some(items.len() as u64)
        );
        for item in items {
            let run = ui_command_run(&item["command"]);
            assert!(run.is_ok(), "{item}: {run:?}");
        }
    }

    #[tokio::test]
    async fn advertised_commands_are_known() {
        let entity = typed_definition().await;
        let options = &entity["options"];
        let simple = options["simple_commands"]
            .as_array()
            .expect("simple_commands");
        let mut names: Vec<&str> = simple.iter().map(|c| c.as_str().expect("name")).collect();
        for cmd in &names {
            let run = typed("send_cmd", json!({ "command": cmd }));
            assert!(run.is_ok(), "{cmd}: {run:?}");
        }
        assert!(names.contains(&"UNMUTE"));
        names.sort_unstable();
        let count = names.len();
        names.dedup();
        assert_eq!(count, names.len(), "repeated simple command");
        assert_eq!(Action::Mute(false), map_command("UNMUTE").expect("ok"));
        let mapping = options["button_mapping"].as_array().expect("mapping");
        for entry in mapping {
            let run = ui_command_run(&entry["short_press"]);
            assert!(run.is_ok(), "{entry}: {run:?}");
            if entry["button"] == "POWER" {
                assert_eq!(vec![Action::Toggle], run.expect("ok").actions);
            }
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
    fn command_names_are_the_command_ids() {
        for (cmd_id, params) in [
            ("on", json!({})),
            ("off", json!({})),
            ("toggle", json!({})),
            ("send_cmd", json!({ "command": "HOME" })),
            ("send_cmd_sequence", json!({ "sequence": ["HOME"] })),
        ] {
            let cmd = library(cmd_id, params).expect("the library takes the command");
            assert_eq!(cmd_id, command_name(&cmd));
        }
    }

    #[test]
    fn on_off_and_toggle_run_once() {
        for (cmd_id, action) in [
            ("on", Action::On),
            ("off", Action::Off),
            ("toggle", Action::Toggle),
        ] {
            let expected = RemoteRun {
                actions: vec![action],
                repeat: 1,
                delay: Duration::ZERO,
            };
            assert_eq!(Ok(expected), typed(cmd_id, json!({})), "{cmd_id}");
        }
    }

    /// The remote entity offers no `stop_send`: a new command ends a long run.
    #[test]
    fn stop_send_is_refused_by_the_library() {
        assert_eq!(
            lib::CommandError::NotImplemented("unknown command: stop_send".into()),
            refused("stop_send", json!({}))
        );
    }

    #[test]
    fn send_cmd() {
        let p = json!({ "command": "CURSOR_UP", "repeat": 3, "delay": 100 });
        let run = typed("send_cmd", p).expect("ok");
        assert_eq!(vec![Action::Press(Key::Up)], run.actions);
        assert_eq!(3, run.repeat);
        assert_eq!(Duration::from_millis(100), run.delay);
    }

    #[test]
    fn long_runs() {
        let send = |v: Value| typed("send_cmd", v).expect("ok");
        assert!(!send(json!({ "command": "HOME" })).is_long());
        assert!(send(json!({ "command": "HOME", "repeat": 2 })).is_long());
        assert!(!send(json!({ "command": "HOME", "delay": 100 })).is_long());
        assert!(send(json!({ "command": "HOME", "hold": 1000 })).is_long());
        let sequence = |v: Value| typed("send_cmd_sequence", v).expect("ok");
        assert!(sequence(json!({ "sequence": ["HOME", "BACK"] })).is_long());
        assert!(!sequence(json!({ "sequence": ["HOME"] })).is_long());
    }

    /// The repeat count that is used: the library makes 0 into 1 and limits it to 100, then
    /// this driver makes 4 into 1 and limits it to [`MAX_REPEAT`].
    #[test]
    fn repeat_quirk() {
        for (value, expected) in [
            (0, 1),
            (1, 1),
            (4, 1),
            (5, 5),
            (20, MAX_REPEAT),
            (21, MAX_REPEAT),
            (50, MAX_REPEAT),
            (100, MAX_REPEAT),
            (1000, MAX_REPEAT),
        ] {
            let p = json!({ "command": "HOME", "repeat": value });
            assert_eq!(
                expected,
                typed("send_cmd", p).expect("ok").repeat,
                "repeat {value}"
            );
        }
    }

    #[test]
    fn hold_turns_key_into_long_press() {
        let p = json!({ "command": "CURSOR_ENTER", "hold": 2000 });
        let run = typed("send_cmd", p).expect("ok");
        assert_eq!(
            vec![Action::Hold(Key::Select, Duration::from_secs(2))],
            run.actions
        );

        let run = typed("send_cmd", json!({ "command": "CONTEXT_MENU" })).expect("ok");
        assert_eq!(vec![Action::ContextMenu], run.actions);
    }

    #[test]
    fn play_pause_hold() {
        let run = typed("send_cmd", json!({ "command": "PLAY_PAUSE_HOLD" })).expect("ok");
        assert_eq!(
            vec![Action::Hold(Key::PlayPause, Duration::from_secs(1))],
            run.actions
        );
        assert!(run.is_long());
        // `hold` sets another time.
        let p = json!({ "command": "PLAY_PAUSE_HOLD", "hold": 2000 });
        assert_eq!(
            vec![Action::Hold(Key::PlayPause, Duration::from_secs(2))],
            typed("send_cmd", p).expect("ok").actions
        );
    }

    /// The library limits hold and delay to 10 s. This driver limits the delay to
    /// [`MAX_DELAY_MS`].
    #[test]
    fn hold_and_delay_are_limited() {
        let p = json!({ "command": "CURSOR_ENTER", "hold": 60_000, "delay": 60_000 });
        let run = typed("send_cmd", p).expect("ok");
        assert_eq!(vec![Action::Hold(Key::Select, MAX_HOLD)], run.actions);
        assert_eq!(MAX_DELAY, run.delay);

        let p = json!({ "sequence": ["HOME"], "delay": 5_001, "hold": 10_000 });
        let run = typed("send_cmd_sequence", p).expect("ok");
        assert_eq!(MAX_DELAY, run.delay);
        assert_eq!(vec![Action::Hold(Key::Home, MAX_HOLD)], run.actions);
    }

    #[test]
    fn sequence() {
        let p = json!({ "sequence": ["HOME", "APP_SWITCHER", "cursor_down"] });
        let run = typed("send_cmd_sequence", p).expect("ok");
        assert_eq!(
            vec![
                Action::Press(Key::Home),
                Action::AppSwitcher,
                Action::Press(Key::Down)
            ],
            run.actions
        );

        // `hold` is used for each key. Actions without a key stay as they are.
        let p = json!({ "sequence": ["HOME", "APP_SWITCHER"], "hold": 500 });
        let run = typed("send_cmd_sequence", p).expect("ok");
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
            let run = typed("send_cmd", json!({ "command": name, "hold": 1000 })).expect("ok");
            assert_eq!(vec![action], run.actions, "{name}");
            assert!(!run.is_long(), "{name}");
        }
    }

    #[test]
    fn sequence_press_limit() {
        let send = |len: usize, repeat: u64| {
            typed(
                "send_cmd_sequence",
                json!({ "sequence": vec!["HOME"; len], "repeat": repeat }),
            )
        };
        let too_long = |presses: u64| {
            Err(ServiceError::BadRequest(format!(
                "Sequence too long: {presses} presses, the limit is 200"
            )))
        };
        assert_eq!(200, send(200, 1).expect("ok").actions.len());
        assert_eq!(too_long(201), send(201, 1));
        assert_eq!(10, send(10, 20).expect("ok").actions.len());
        assert_eq!(too_long(220), send(11, 20));
        // The repeat count that is used counts: 0 and 4 are 1, and 20 is the highest.
        assert!(send(200, 0).is_ok());
        assert!(send(200, 4).is_ok());
        assert_eq!(too_long(400), send(200, 2));
        assert_eq!(too_long(220), send(11, 50));
        // Each command counts, also one that is no key.
        let p = json!({ "sequence": vec!["APP_SWITCHER"; 201] });
        assert_eq!(too_long(201), typed("send_cmd_sequence", p));
        // The limit is checked before the command names.
        let p = json!({ "sequence": vec!["no_command"; 201] });
        assert_eq!(too_long(201), typed("send_cmd_sequence", p));
        // `send_cmd` has no such limit: its repeat limit is lower.
        assert!(typed("send_cmd", json!({ "command": "HOME", "repeat": 20 })).is_ok());
    }

    /// The library checks the parameters: an absent or `null` parameter is missing, a wrong type
    /// is invalid, and an empty sequence is missing. This driver checks the command names.
    #[test]
    fn parameter_errors() {
        let missing =
            |name: &str| lib::CommandError::BadRequest(format!("missing parameter: {name}"));
        let invalid =
            |name: &str| lib::CommandError::BadRequest(format!("invalid parameter: {name}"));
        for (cmd, name) in [("send_cmd", "command"), ("send_cmd_sequence", "sequence")] {
            assert_eq!(missing(name), refused(cmd, json!({})), "{cmd}");
            assert_eq!(missing(name), refused(cmd, json!({ "repeat": 2 })), "{cmd}");
            assert_eq!(missing(name), refused(cmd, json!({ name: null })), "{cmd}");
            for value in [json!(1), json!({})] {
                assert_eq!(
                    invalid(name),
                    refused(cmd, json!({ name: value })),
                    "{cmd} {value}"
                );
            }
        }
        assert_eq!(
            missing("sequence"),
            refused("send_cmd_sequence", json!({ "sequence": [] }))
        );
        // A sequence entry that is no text.
        for entry in [json!(null), json!(1)] {
            let p = json!({ "sequence": ["HOME", entry] });
            assert_eq!(invalid("sequence"), refused("send_cmd_sequence", p));
        }
        // An unknown name keeps its own text.
        let p = json!({ "sequence": ["HOME", "no_command"] });
        assert_eq!(
            Err(ServiceError::BadRequest(
                "Unknown command: \"no_command\"".into()
            )),
            typed("send_cmd_sequence", p)
        );
    }

    /// Optional parameters that are absent or `null` use their defaults.
    #[test]
    fn absent_optional_parameters_use_their_defaults() {
        let expected = RemoteRun {
            actions: vec![Action::Press(Key::Select)],
            repeat: 1,
            delay: Duration::ZERO,
        };
        for optional in [
            json!({}),
            json!({ "repeat": null, "hold": null, "delay": null }),
        ] {
            let mut p = params(optional.clone());
            p.insert("command".into(), "CURSOR_ENTER".into());
            assert_eq!(
                Ok(expected.clone()),
                typed("send_cmd", Value::from(p.clone())),
                "{optional}"
            );
            p.insert("sequence".into(), json!(["CURSOR_ENTER"]));
            assert_eq!(
                Ok(expected.clone()),
                typed("send_cmd_sequence", Value::from(p)),
                "{optional}"
            );
        }
    }

    /// The library refuses an optional parameter that is no whole number from 0.
    #[test]
    fn bad_optional_parameters_are_refused() {
        for name in ["repeat", "hold", "delay"] {
            for value in [
                json!("x"),
                json!("1"),
                json!(-1),
                json!(1.5),
                json!([1]),
                json!({}),
            ] {
                for (cmd, mut p) in [
                    ("send_cmd", json!({ "command": "CURSOR_ENTER" })),
                    ("send_cmd_sequence", json!({ "sequence": ["CURSOR_ENTER"] })),
                ] {
                    p[name] = value.clone();
                    assert_eq!(
                        lib::CommandError::BadRequest(format!("invalid parameter: {name}")),
                        refused(cmd, p),
                        "{cmd} {name} {value}"
                    );
                }
            }
        }
    }

    #[test]
    fn rejects_remote_prefix() {
        assert!(typed("send_cmd", json!({ "command": "remote.on" })).is_err());
        let p = json!({ "sequence": ["HOME", "remote.off"] });
        assert!(typed("send_cmd_sequence", p).is_err());
    }

    #[test]
    fn json_send_cmd() {
        let p = params(json!({ "command": "CURSOR_UP", "repeat": 3, "delay": 100 }));
        let run = command("send_cmd", Some(&p)).expect("ok");
        assert_eq!(vec![Action::Press(Key::Up)], run.actions);
        assert_eq!(3, run.repeat);
        assert_eq!(Duration::from_millis(100), run.delay);
    }

    #[test]
    fn json_long_runs() {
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
    fn json_repeat_quirk() {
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
    fn json_hold_turns_key_into_long_press() {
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
    fn json_play_pause_hold() {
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
    fn json_hold_and_delay_are_limited() {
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
    fn json_sequence() {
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
    fn json_hold_does_not_apply_to_volume_and_play_pause_key() {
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
    fn json_sequence_press_limit() {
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
    fn json_parameter_error_texts() {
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
    fn json_bad_optional_parameters_use_their_defaults() {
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
    fn json_rejects_remote_prefix() {
        let p = params(json!({ "command": "remote.on" }));
        assert!(command("send_cmd", Some(&p)).is_err());
    }

    #[test]
    fn json_ui_page_commands_are_known() {
        let page = main_page();
        let items = page["items"].as_array().expect("items");
        assert_eq!(page["grid"]["height"].as_u64(), Some(items.len() as u64));
        for item in items {
            let cmd = item["command"]["cmd_id"].as_str().expect("cmd_id");
            assert!(map_command(cmd).is_ok(), "{cmd}");
        }
    }

    #[test]
    fn json_advertised_commands_are_known() {
        let cfg = crate::config_store::tests::device();
        let entity = crate::entities::definition(&cfg, EntityKind::Remote);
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
    fn typed_update_has_the_state() {
        for (s, state) in [
            ("ON", lib::RemoteState::On),
            ("OFF", lib::RemoteState::Off),
            ("UNAVAILABLE", lib::RemoteState::Unavailable),
            ("UNKNOWN", lib::RemoteState::Unknown),
        ] {
            assert_eq!(
                Some(lib::RemoteUpdate::new().state(state)),
                update(params(json!({ "state": s })))
            );
        }
        assert_eq!(None, update(params(json!({ "state": null }))));
    }

    // The `#[proptest]` macro writes paths that the lint finds too long.
    #[allow(unused_qualifications)]
    mod props {
        use super::super::{Action, MAX_DELAY, MAX_HOLD, MAX_REPEAT, command, run};
        use super::{library, params};
        use crate::entities::media_player::SimpleCommand;
        use proptest::prelude::*;
        use serde_json::{Value, json};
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

        /// Null, a number or text, also small numbers, numbers near the limits and numbers as
        /// text.
        fn value() -> impl Strategy<Value = Value> {
            prop_oneof![
                Just(Value::Null),
                (0u64..30).prop_map(Value::from),
                (0u64..20_000).prop_map(Value::from),
                any::<u64>().prop_map(Value::from),
                any::<i64>().prop_map(Value::from),
                any::<f64>().prop_map(Value::from),
                (" ?", any::<u64>(), " ?").prop_map(|(a, n, b)| Value::from(format!("{a}{n}{b}"))),
                any::<String>().prop_map(Value::from),
            ]
        }

        /// Any command name, repeat, delay and hold for both send commands, as JSON commands and
        /// as commands of the library: no panic, and the values stay in the limits of this
        /// driver.
        #[proptest]
        fn send_limits(
            #[strategy(name())] name: String,
            #[strategy(value())] repeat: Value,
            #[strategy(value())] delay: Value,
            #[strategy(value())] hold: Value,
            sequence: bool,
        ) {
            let (cmd_id, p) = if sequence {
                ("send_cmd_sequence", json!({ "sequence": [name] }))
            } else {
                ("send_cmd", json!({ "command": name }))
            };
            let mut p = params(p);
            p.insert("repeat".into(), repeat);
            p.insert("delay".into(), delay);
            p.insert("hold".into(), hold);
            let json = command(cmd_id, Some(&p));
            let typed = library(cmd_id, Value::from(p)).map(run);
            for run in [json.ok(), typed.ok().and_then(Result::ok)]
                .into_iter()
                .flatten()
            {
                prop_assert!((1..=MAX_REPEAT).contains(&run.repeat));
                prop_assert!(run.delay <= MAX_DELAY);
                for action in &run.actions {
                    if let Action::Hold(_, hold) = action {
                        prop_assert!(*hold <= MAX_HOLD);
                    }
                }
            }
        }

        /// Any command id, with or without parameters, a `command` of any kind, and a `sequence`
        /// that is a list of names and other values or no list: no panic, for the JSON command
        /// and for the command of the library.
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
            let p = if with_params {
                Value::from(p)
            } else {
                Value::Null
            };
            if let Ok(cmd) = library(&cmd_id, p) {
                let _ = run(cmd);
            }
        }

        /// A sequence of simple commands gives one action for each command.
        #[proptest]
        fn sequence_of_simple_commands(
            #[strategy(prop::collection::vec(prop::sample::select(SimpleCommand::VARIANTS), 1..8))]
            commands: Vec<SimpleCommand>,
        ) {
            let names: Vec<&str> = commands.iter().map(AsRef::as_ref).collect();
            let cmd = library("send_cmd_sequence", json!({ "sequence": names })).expect("sequence");
            let run = run(cmd).expect("sequence");
            prop_assert_eq!(names.len(), run.actions.len());
            let p = params(json!({ "sequence": names }));
            let json_run = command("send_cmd_sequence", Some(&p)).expect("sequence");
            prop_assert_eq!(run, json_run);
        }
    }
}
