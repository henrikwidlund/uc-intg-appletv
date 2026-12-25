// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Remote entity: buttons, UI page and commands. Commands use the media player mapping.

use crate::config_store::DeviceConfig;
use crate::device::Seek;
use crate::device::state::{Power, Snapshot};
use crate::entities::media_player::{self, Action, SimpleCommand};
use crate::entities::{EntityKind, Parsed, Refusal, entity_name, no_command, not_supported};
use crate::errors::ServiceError;
use crate::logging::RemoteText;
use ratv::Key;
use std::borrow::Cow;
use std::time::Duration;
use ucr_integration::entity as lib;
use ucr_integration::entity::ui::{ButtonMapping, Item, Page, PhysicalButton, UiCommand};

/// Highest repeat count of a command.
const MAX_REPEAT: u64 = 20;
/// Most presses of a command sequence: the number of commands in the sequence times the
/// repeat count that is used. Each command counts, also one that is no key. The device command
/// lock is held for the whole run. A new command for the device ends the run.
const MAX_PRESSES: u64 = 200;
/// Longest pause between commands.
const MAX_DELAY: Duration = Duration::from_secs(5);
/// Pause after each volume step while a volume button is held.
const HOLD_VOLUME_PAUSE: Duration = Duration::from_millis(300);
/// Pause after each skip while a skip button is held. While playing, the Apple TV takes skips at
/// any pace, but the position moves about 0.8 s after a skip, so a shorter pause skips further past
/// the point where the user lets go. Measured with the `hold_pace` step of remote-sim.
const HOLD_SKIP_PAUSE: Duration = Duration::from_millis(200);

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

/// The remote entity of a device. With `press_and_hold`, it has the press-and-hold feature of
/// the library: a held button comes as one hold and one release, see [`parse_held`].
pub fn entity(cfg: &DeviceConfig, press_and_hold: bool) -> lib::Entity<lib::Remote> {
    let kind = EntityKind::Remote;
    let entity = lib::Remote::entity(kind.entity_id(&cfg.key), entity_name(&cfg.name, kind))
        .with_features([
            lib::RemoteFeature::SendCmd,
            lib::RemoteFeature::OnOff,
            lib::RemoteFeature::Toggle,
        ])
        .with_simple_commands(simple_commands())
        .with_button_mapping(button_mapping())
        .with_user_interface(lib::ui::UserInterface::new().page(main_page()));
    if press_and_hold {
        entity.with_press_and_hold()
    } else {
        entity
    }
}

/// Entity state of the remote.
pub fn state(s: &Snapshot) -> lib::RemoteState {
    if !s.connected {
        lib::RemoteState::Unavailable
    } else if s.power == Power::Off {
        lib::RemoteState::Off
    } else {
        lib::RemoteState::On
    }
}

/// The commands of the physical buttons. POWER sends the `toggle` command of the entity: a
/// button can only send a simple command or a command of the entity.
fn button_mapping() -> [ButtonMapping; 18] {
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

/// The page of the remote entity in the Remote UI.
fn main_page() -> Page {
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

/// The actions of one command of the media player, the remote or a select entity, and how the
/// device actor runs them.
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteRun {
    /// Actions to run in order.
    pub actions: Vec<Action>,
    /// How many times the whole list of actions is sent.
    pub repeat: u64,
    /// Pause between commands.
    pub delay: Duration,
    /// With a pause, the run has a repeat after its actions: the last call of the run is sent
    /// again and again, with this pause before each time, until the repeat is stopped or a call
    /// fails. For the run of a held button, see [`HoldKind::Repeat`]. A stop ends only the
    /// repeat: the actions before it run as without a pause.
    pub repeat_pause: Option<Duration>,
}

impl RemoteRun {
    /// A run of one action, once, without a delay.
    pub fn once(action: Action) -> Self {
        Self {
            actions: vec![action],
            repeat: 1,
            delay: Duration::ZERO,
            repeat_pause: None,
        }
    }

    /// A run that takes time: more than one command, a repeat count above 1 or a key that is
    /// held for a set time ([`Action::Hold`]). The delay is only used between commands, so it
    /// alone does not make a run long.
    /// A new command for the device, a `Stop` of the Remote, the release of a key or repeat
    /// hold, a `Disconnect`, and a close of the connection with a key or repeat hold kept stop
    /// only such runs, the repeat of a run with a [`Self::repeat_pause`], and the held key of a run
    /// with an [`Action::KeyDown`]. A `StandbyEnded` stops them only when their run has started to
    /// send.
    pub fn is_long(&self) -> bool {
        self.actions.len() > 1
            || self.repeat > 1
            || self.actions.iter().any(|a| matches!(a, Action::Hold(..)))
    }
}

/// What a held button does with the action of its command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldKind {
    /// The action runs once at the hold, as a tap. The release does nothing.
    Once,
    /// A key of the Apple TV remote that has a long press: the cursor keys, Select, Back, Home
    /// and the key of `PLAY_PAUSE_KEY`. The key goes down at the hold and up at the release.
    Key(Key),
    /// Fast forward or rewind begins at the hold. The release ends it.
    Seek(Seek),
    /// The action runs at the hold and then again and again until the release, with `pause`
    /// after each time: a volume step or a skip.
    Repeat { pause: Duration },
}

impl HoldKind {
    /// The kind of hold for `action`.
    pub const fn of(action: &Action) -> Self {
        match action {
            Action::Press(
                key @ (Key::Up
                | Key::Down
                | Key::Left
                | Key::Right
                | Key::Select
                | Key::Menu
                | Key::Home),
            ) => Self::Key(*key),
            Action::PlayPauseKey => Self::Key(Key::PlayPause),
            Action::FastForwardBegin => Self::Seek(Seek::FastForward),
            Action::RewindBegin => Self::Seek(Seek::Rewind),
            Action::VolumeUp | Action::VolumeDown => Self::Repeat {
                pause: HOLD_VOLUME_PAUSE,
            },
            Action::Skip(_) => Self::Repeat {
                pause: HOLD_SKIP_PAUSE,
            },
            _ => Self::Once,
        }
    }
}

/// The key that each advertised command keeps down at a hold, see [`HoldKind::Key`]. For the
/// tests of the device actor.
#[cfg(test)]
pub(crate) fn held_keys() -> impl Iterator<Item = Key> {
    simple_commands().filter_map(|name| match HoldKind::of(&map_command(name).ok()?) {
        HoldKind::Key(key) => Some(key),
        _ => None,
    })
}

/// A command that the library sends only to a remote entity or a media player with the
/// press-and-hold feature.
#[derive(Debug, Clone, PartialEq)]
pub enum PressAndHold {
    /// A button is held, with the action of its command. One [`Self::Release`] follows.
    Hold(Action),
    /// The hold ended, for any reason: end what the hold started.
    Release,
    /// The Remote asks the remote entity to stop sending while no button is held: end the long
    /// run of the entity that runs or waits. The media player does not send it.
    Stop,
}

/// Map a press-and-hold command of the library to its name for the log and its
/// [`PressAndHold`]. Another command is given back in `Err`: [`parse`] maps it.
///
/// The command name of a hold is mapped as the name of `send_cmd`, with the same refusal for a
/// name that is not run. The release and the stop do not use their command name: the device actor
/// knows what runs.
pub fn parse_held(cmd: lib::RemoteCommand) -> Result<Parsed<PressAndHold>, lib::RemoteCommand> {
    use lib::RemoteCommand as C;
    let name = cmd.name();
    let held = match cmd {
        C::Hold { command, .. } => match map_command(&command) {
            Ok(action) => PressAndHold::Hold(action),
            Err(e) => return Ok(Err((Cow::Borrowed(name), e))),
        },
        C::Release { .. } => PressAndHold::Release,
        C::Stop { .. } => PressAndHold::Stop,
        cmd => return Err(cmd),
    };
    Ok(Ok((name, held)))
}

/// Map a remote command of the library to its name for the log and its run. The library has
/// checked the parameters and limits them to its own maximums. This applies the limits of this
/// driver and the `repeat: 4` rule, see [`limit_repeat`]. The hold time is used as the library
/// gives it, at most 10 s: the device command lock is held for this time, and a new command for
/// the device ends the hold. The name is the command id. A name in `send_cmd` or
/// `send_cmd_sequence` that the Apple TV has no command for, also the names `stop_send`,
/// `send_cmd` and `send_cmd_sequence`, is a [`Refusal::NoCommand`], and the whole command is not
/// run. A command that this driver does not know is a [`Refusal::NoCommand`] too. A hold, release
/// or stop for an entity without press-and-hold is not supported (501).
pub(super) fn parse(cmd: lib::RemoteCommand) -> Parsed<RemoteRun> {
    use lib::RemoteCommand as C;
    let name = cmd.name();
    let single = |action| Ok(RemoteRun::once(action));
    let run = match cmd {
        C::On => single(Action::On),
        C::Off => single(Action::Off),
        C::Toggle => single(Action::Toggle),
        C::Send {
            command,
            repeat,
            delay,
            hold,
            ..
        } => send(&command, repeat, delay, hold),
        C::SendSequence {
            sequence,
            repeat,
            delay,
            hold,
            ..
        } => send_sequence(&sequence, repeat, delay, hold),
        C::Hold { .. } | C::Release { .. } | C::Stop { .. } => return Err(not_supported(name)),
        _ => return Err(no_command(name)),
    };
    match run {
        Ok(run) => Ok((name, run)),
        Err(e) => Err((Cow::Borrowed(name), e)),
    }
}

/// The run of `send_cmd`.
fn send(
    command: &str,
    repeat: u32,
    delay: Option<Duration>,
    hold: Duration,
) -> Result<RemoteRun, Refusal> {
    Ok(RemoteRun {
        actions: vec![with_hold(map_command(command)?, hold)],
        repeat: limit_repeat(u64::from(repeat)),
        delay: delay.unwrap_or_default().min(MAX_DELAY),
        repeat_pause: None,
    })
}

/// The run of `send_cmd_sequence`, with at most [`MAX_PRESSES`] presses. All names are checked:
/// the first name with an error decides, else the first name that the Apple TV has no command for.
fn send_sequence(
    sequence: &[String],
    repeat: u32,
    delay: Option<Duration>,
    hold: Duration,
) -> Result<RemoteRun, Refusal> {
    let repeat = limit_repeat(u64::from(repeat));
    let presses = (sequence.len() as u64).saturating_mul(repeat);
    if presses > MAX_PRESSES {
        return Err(ServiceError::BadRequest(format!(
            "Sequence too long: {presses} presses, the limit is {MAX_PRESSES}"
        ))
        .into());
    }
    let mut actions = Vec::with_capacity(sequence.len());
    let mut no_command = None;
    for command in sequence {
        match map_command(command) {
            Ok(action) if no_command.is_none() => actions.push(with_hold(action, hold)),
            Ok(_) => {}
            Err(e @ Refusal::Error(_)) => return Err(e),
            Err(e) => {
                no_command.get_or_insert(e);
            }
        }
    }
    if let Some(e) = no_command {
        return Err(e);
    }
    Ok(RemoteRun {
        actions,
        repeat,
        delay: delay.unwrap_or_default().min(MAX_DELAY),
        repeat_pause: None,
    })
}

/// Map a command name: a simple command, or a media player command in any case, see
/// [`media_player::named`].
fn map_command(command: &str) -> Result<Action, Refusal> {
    if command.starts_with("remote.") {
        return Err(ServiceError::BadRequest(format!(
            "Unsupported command: {}",
            RemoteText(command)
        ))
        .into());
    }
    media_player::named(command)
}

/// The repeat count that is used: at most [`MAX_REPEAT`]. The library gives at least 1. The
/// Remote sends 4 for a held button: this is changed to 1 until the Remote is fixed.
const fn limit_repeat(repeat: u64) -> u64 {
    match repeat {
        4 => 1,
        r if r > MAX_REPEAT => MAX_REPEAT,
        r => r,
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Map, Value, json};

    fn params(v: Value) -> Map<String, Value> {
        v.as_object().cloned().expect("object")
    }

    /// The command of the library for `cmd_id` and `params`, as the library parses it.
    fn library(cmd_id: &str, params: Value) -> Result<lib::RemoteCommand, lib::CommandError> {
        use lib::EntityKind as _;
        lib::Remote::parse_command(cmd_id, params.as_object().cloned().unwrap_or_default())
    }

    /// The run of a command that the library takes.
    fn typed(cmd_id: &str, params: Value) -> Result<RemoteRun, Refusal> {
        parse(library(cmd_id, params).expect("the library takes the command"))
            .map(|(_, run)| run)
            .map_err(|(_, e)| e)
    }

    /// The run of a command of a button or a page item: a command of the entity (`remote.` and
    /// its id) with its parameters, or a simple command, which comes as `send_cmd`.
    fn ui_command_run(command: &Value) -> Result<RemoteRun, Refusal> {
        let cmd_id = command["cmd_id"].as_str().expect("cmd_id");
        cmd_id.strip_prefix("remote.").map_or_else(
            || typed("send_cmd", json!({ "command": cmd_id })),
            |id| typed(id, command.get("params").cloned().unwrap_or_default()),
        )
    }

    /// The definition of the remote entity, as a Remote gets it.
    async fn definition() -> Value {
        let cfg = crate::config_store::tests::device();
        let available = crate::entities::tests::available_entities(&cfg).await;
        available
            .into_iter()
            .find(|e| e["entity_type"] == "remote")
            .expect("the remote entity")
    }

    /// The commands of the page, the simple commands and the button mapping of the definition
    /// are known.
    #[tokio::test]
    async fn advertised_commands_are_known() {
        let entity = definition().await;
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
        let shown: Vec<(&str, &str)> = items
            .iter()
            .map(|i| {
                let cmd = i["command"]["cmd_id"].as_str().expect("cmd_id");
                (cmd, i["text"].as_str().expect("text"))
            })
            .collect();
        let expected = [
            ("APP_SWITCHER", "App Switcher"),
            ("SCREENSAVER", "Screensaver"),
            ("CONTROL_CENTER", "Control Center"),
            ("GUIDE", "Guide"),
        ];
        assert_eq!(expected.as_slice(), shown.as_slice());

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
        let buttons: Vec<(&str, &str)> = mapping
            .iter()
            .map(|e| {
                let button = e["button"].as_str().expect("button");
                (button, e["short_press"]["cmd_id"].as_str().expect("cmd_id"))
            })
            .collect();
        let expected = [
            ("BACK", "BACK"),
            ("DPAD_DOWN", "CURSOR_DOWN"),
            ("DPAD_LEFT", "CURSOR_LEFT"),
            ("DPAD_RIGHT", "CURSOR_RIGHT"),
            ("DPAD_MIDDLE", "CURSOR_ENTER"),
            ("DPAD_UP", "CURSOR_UP"),
            ("VOLUME_UP", "VOLUME_UP"),
            ("VOLUME_DOWN", "VOLUME_DOWN"),
            ("MUTE", "MUTE_TOGGLE"),
            ("POWER", "remote.toggle"),
            ("PREV", "REWIND_BEGIN"),
            ("PLAY", "PLAY_PAUSE"),
            ("NEXT", "FAST_FORWARD_BEGIN"),
            ("STOP", "STOP"),
            ("MENU", "CONTEXT_MENU"),
            ("CHANNEL_UP", "CHANNEL_UP"),
            ("CHANNEL_DOWN", "CHANNEL_DOWN"),
            ("HOME", "HOME"),
        ];
        assert_eq!(expected.as_slice(), buttons.as_slice());
    }

    /// The press-and-hold commands as the library gives them to a handler.
    fn held_commands() -> [lib::RemoteCommand; 3] {
        use lib::EntityKind as _;
        let held = |release| lib::Remote::held("VOLUME_UP".into(), release).expect("a command");
        [
            held(None),
            held(Some(lib::ReleaseReason::Released)),
            library("stop_send", json!({})).expect("stop_send"),
        ]
    }

    /// The entity has the press-and-hold feature only when it is asked for. The rest of the
    /// definition is the same.
    #[test]
    fn press_and_hold_feature_follows_the_switch() {
        let cfg = crate::config_store::tests::device();
        let mut off = entity(&cfg, false).definition();
        let mut on = entity(&cfg, true).definition();
        assert_eq!(json!(["send_cmd", "on_off", "toggle"]), off["features"]);
        assert_eq!(
            json!(["send_cmd", "on_off", "toggle", "press_and_hold"]),
            on["features"]
        );
        off["features"].take();
        on["features"].take();
        assert_eq!(off, on);
    }

    /// Without the press-and-hold feature, the handler gives each command to [`parse`]: the
    /// press-and-hold commands are not supported, with the text `Unknown command: ` and the
    /// command id.
    #[test]
    fn parse_does_not_support_press_and_hold() {
        for cmd in held_commands() {
            let name = cmd.name();
            assert_eq!(Err(not_supported(name)), parse(cmd), "{name}");
        }
        let stop = ServiceError::NotSupported("Unknown command: stop_send".into());
        assert_eq!(Refusal::Error(stop), not_supported("stop_send").1);
    }

    #[test]
    fn parse_held_maps_hold_release_and_stop() {
        use lib::EntityKind as _;
        use lib::ReleaseReason as R;
        let [hold, release, stop] = held_commands();
        assert_eq!(
            Ok(Ok(("send_cmd", PressAndHold::Hold(Action::VolumeUp)))),
            parse_held(hold)
        );
        assert_eq!(
            Ok(Ok(("stop_send", PressAndHold::Release))),
            parse_held(release)
        );
        assert_eq!(Ok(Ok(("stop_send", PressAndHold::Stop))), parse_held(stop));
        // Each reason of a release is a release.
        for reason in [
            R::KeepAliveTimeout,
            R::RemoteGone,
            R::Replaced,
            R::Removed,
            R::Shutdown,
        ] {
            let cmd = lib::Remote::held("HOME".into(), Some(reason)).expect("a command");
            assert_eq!(
                Ok(Ok(("stop_send", PressAndHold::Release))),
                parse_held(cmd),
                "{reason:?}"
            );
        }
    }

    /// A command that is no press-and-hold command comes back as it is.
    #[test]
    fn parse_held_gives_other_commands_back() {
        for (cmd_id, params) in [
            ("on", json!({})),
            ("send_cmd", json!({ "command": "HOME", "repeat": 4 })),
            ("send_cmd_sequence", json!({ "sequence": ["HOME"] })),
        ] {
            let cmd = library(cmd_id, params).expect("the library takes the command");
            assert_eq!(Err(cmd.clone()), parse_held(cmd), "{cmd_id}");
        }
    }

    /// A hold of a command name that is not run has the refusal of a tap of it.
    #[test]
    fn hold_of_an_unknown_command_fails_as_its_tap() {
        use lib::EntityKind as _;
        for name in ["NOT_A_COMMAND", "remote.on", "DIGIT_1"] {
            let tap = typed("send_cmd", json!({ "command": name })).expect_err("unknown");
            let hold = lib::Remote::held(name.into(), None).expect("a command");
            assert_eq!(
                Ok(Err((Cow::Borrowed("send_cmd"), tap))),
                parse_held(hold),
                "{name}"
            );
        }
    }

    /// What a held button does, for each command name that is not a tap.
    #[test]
    fn hold_kinds_by_command_name() {
        let kind = |name: &str| HoldKind::of(&map_command(name).expect(name));
        for (name, key) in [
            ("CURSOR_UP", Key::Up),
            ("CURSOR_DOWN", Key::Down),
            ("CURSOR_LEFT", Key::Left),
            ("CURSOR_RIGHT", Key::Right),
            ("CURSOR_ENTER", Key::Select),
            ("BACK", Key::Menu),
            ("HOME", Key::Home),
            ("PLAY_PAUSE_KEY", Key::PlayPause),
        ] {
            assert_eq!(HoldKind::Key(key), kind(name), "{name}");
        }
        // The device does not answer the key down of the screensaver key, so it runs as a tap.
        assert_eq!(HoldKind::Once, kind("SCREENSAVER"));
        for (name, seek) in [
            ("FAST_FORWARD", Seek::FastForward),
            ("FAST_FORWARD_BEGIN", Seek::FastForward),
            ("REWIND", Seek::Rewind),
            ("REWIND_BEGIN", Seek::Rewind),
        ] {
            assert_eq!(HoldKind::Seek(seek), kind(name), "{name}");
        }
        for (name, pause) in [
            ("VOLUME_UP", HOLD_VOLUME_PAUSE),
            ("VOLUME_DOWN", HOLD_VOLUME_PAUSE),
            ("SKIP_FORWARD", HOLD_SKIP_PAUSE),
            ("SKIP_BACKWARD", HOLD_SKIP_PAUSE),
        ] {
            assert_eq!(HoldKind::Repeat { pause }, kind(name), "{name}");
        }
    }

    /// Each other advertised command runs once when its button is held.
    #[test]
    fn other_commands_run_once_when_held() {
        const NOT_ONCE: &[&str] = &[
            "CURSOR_UP",
            "CURSOR_DOWN",
            "CURSOR_LEFT",
            "CURSOR_RIGHT",
            "CURSOR_ENTER",
            "BACK",
            "HOME",
            "PLAY_PAUSE_KEY",
            "FAST_FORWARD_BEGIN",
            "REWIND_BEGIN",
            "VOLUME_UP",
            "VOLUME_DOWN",
            "SKIP_FORWARD",
            "SKIP_BACKWARD",
        ];
        let more = [
            "ON",
            "OFF",
            "TOGGLE",
            "PLAY_PAUSE",
            "AUDIO_TRACK",
            "SUBTITLE",
        ];
        for name in simple_commands().chain(more) {
            let once = HoldKind::of(&map_command(name).expect(name)) == HoldKind::Once;
            assert_eq!(!NOT_ONCE.contains(&name), once, "{name}");
        }
    }

    /// A repeat pause does not make a run long: a stop ends only its repeat.
    #[test]
    fn run_with_a_repeat_pause_is_not_long() {
        let mut run = RemoteRun::once(Action::VolumeUp);
        run.repeat_pause = Some(Duration::from_millis(300));
        assert!(!run.is_long());
    }

    /// A key down does not make a run long: a stop ends only the hold of the key.
    #[test]
    fn run_with_a_key_down_is_not_long() {
        assert!(!RemoteRun::once(Action::KeyDown(Key::Select)).is_long());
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
            assert_eq!(cmd_id, parse(cmd).expect(cmd_id).0);
        }
        // A refused command keeps its command id.
        let cmd = library("send_cmd", json!({ "command": "NOT_OURS" })).expect("send_cmd");
        let (name, _) = parse(cmd).expect_err("an unknown command");
        assert!(matches!(name, Cow::Borrowed("send_cmd")), "{name}");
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
                repeat_pause: None,
            };
            assert_eq!(Ok(expected), typed(cmd_id, json!({})), "{cmd_id}");
        }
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

    /// This driver limits the delay to [`MAX_DELAY`]. The hold time is used as the library
    /// gives it.
    #[test]
    fn delay_is_limited() {
        let hold = Duration::from_secs(9);
        let p = json!({ "command": "CURSOR_ENTER", "hold": 9_000, "delay": 10_000 });
        let run = typed("send_cmd", p).expect("ok");
        assert_eq!(vec![Action::Hold(Key::Select, hold)], run.actions);
        assert_eq!(MAX_DELAY, run.delay);

        let p = json!({ "sequence": ["HOME"], "delay": 5_001, "hold": 9_000 });
        let run = typed("send_cmd_sequence", p).expect("ok");
        assert_eq!(MAX_DELAY, run.delay);
        assert_eq!(vec![Action::Hold(Key::Home, hold)], run.actions);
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
            Err(Refusal::Error(ServiceError::BadRequest(format!(
                "Sequence too long: {presses} presses, the limit is 200"
            ))))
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

    /// This driver checks the command names.
    #[test]
    fn unknown_command_names() {
        // An unknown name keeps its own text, in lowercase, and is not supported.
        let p = json!({ "sequence": ["HOME", "no_command"] });
        assert_eq!(
            Err(ServiceError::NotSupported("Unknown command: \"no_command\"".into()).into()),
            typed("send_cmd_sequence", p)
        );
        assert_eq!(
            Err(ServiceError::NotSupported("Unknown command: \"not_a_command\"".into()).into()),
            typed("send_cmd", json!({ "command": "NOT_A_COMMAND" }))
        );
    }

    /// A media player command id that the Apple TV has no command for, and the name of a remote
    /// entity command, is refused as such, in any case, alone and in a sequence. In a sequence, a
    /// name with an error decides, before or after such a name: an unknown name is not supported, a
    /// `remote.` name is a bad request. Without an error, the first such name decides.
    #[test]
    fn names_without_an_apple_tv_command() {
        let no_command = Err(Refusal::NoCommand("digit_1"));
        assert_eq!(
            no_command,
            typed("send_cmd", json!({ "command": "DIGIT_1" }))
        );
        let p = json!({ "sequence": ["HOME", "digit_1", "record", "HOME"] });
        assert_eq!(no_command, typed("send_cmd_sequence", p));
        let unknown = ServiceError::NotSupported("Unknown command: \"no_command\"".into());
        let unknown = Err(Refusal::Error(unknown));
        for sequence in [
            ["HOME", "digit_1", "no_command"],
            ["no_command", "digit_1", "HOME"],
            ["digit_1", "no_command", "remote.on"],
        ] {
            let p = json!({ "sequence": sequence });
            assert_eq!(unknown, typed("send_cmd_sequence", p), "{sequence:?}");
        }
        // The names of the remote entity commands have no Apple TV command.
        for name in ["send_cmd", "SEND_CMD_SEQUENCE"] {
            let lower = name.to_ascii_lowercase();
            let result = typed("send_cmd", json!({ "command": name }));
            assert!(
                matches!(result, Err(Refusal::NoCommand(id)) if id == lower),
                "{name}"
            );
        }
        let stop_send = Err(Refusal::NoCommand("stop_send"));
        for name in ["stop_send", "STOP_SEND"] {
            assert_eq!(stop_send, typed("send_cmd", json!({ "command": name })));
        }
        let p = json!({ "sequence": ["HOME", "stop_send"] });
        assert_eq!(stop_send, typed("send_cmd_sequence", p));
        for sequence in [["stop_send", "no_command"], ["no_command", "stop_send"]] {
            let p = json!({ "sequence": sequence });
            assert_eq!(unknown, typed("send_cmd_sequence", p), "{sequence:?}");
        }
        let p = json!({ "sequence": ["digit_1", "remote.on", "no_command"] });
        assert!(matches!(
            typed("send_cmd_sequence", p),
            Err(Refusal::Error(ServiceError::BadRequest(_)))
        ));
    }

    /// Absent optional parameters use their defaults.
    #[test]
    fn absent_optional_parameters_use_their_defaults() {
        let expected = Ok(RemoteRun::once(Action::Press(Key::Select)));
        let p = json!({ "command": "CURSOR_ENTER" });
        assert_eq!(expected, typed("send_cmd", p));
        let p = json!({ "sequence": ["CURSOR_ENTER"] });
        assert_eq!(expected, typed("send_cmd_sequence", p));
    }

    #[test]
    fn rejects_remote_prefix() {
        assert!(typed("send_cmd", json!({ "command": "remote.on" })).is_err());
        let p = json!({ "sequence": ["HOME", "remote.off"] });
        assert!(typed("send_cmd_sequence", p).is_err());
    }

    #[test]
    fn state_follows_connection_and_power() {
        use crate::device::state::{Power, Snapshot};
        let mut s = Snapshot::default();
        assert_eq!(lib::RemoteState::Unavailable, state(&s));
        s.connected = true;
        assert_eq!(lib::RemoteState::On, state(&s));
        s.power = Power::Off;
        assert_eq!(lib::RemoteState::Off, state(&s));
    }

    // The `#[proptest]` macro writes full paths that the lint finds not needed.
    #[allow(unused_qualifications)]
    mod props {
        use super::super::{MAX_DELAY, MAX_REPEAT, PressAndHold, parse, parse_held};
        use super::{library, params};
        use crate::entities::media_player::SimpleCommand;
        use proptest::prelude::*;
        use serde_json::{Value, json};
        use strum::VariantArray;
        use test_strategy::proptest;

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

        /// Any command names, repeat, delay and hold for both send commands of the library: no
        /// panic, and the repeat count and the delay stay in the limits of this driver.
        /// `send_cmd` takes the first name, `send_cmd_sequence` takes all.
        #[proptest]
        fn send_limits(
            #[strategy(prop::collection::vec(name(), 1..6))] names: Vec<String>,
            #[strategy(value())] repeat: Value,
            #[strategy(value())] delay: Value,
            #[strategy(value())] hold: Value,
            sequence: bool,
        ) {
            let (cmd_id, p) = if sequence {
                ("send_cmd_sequence", json!({ "sequence": names }))
            } else {
                ("send_cmd", json!({ "command": names[0] }))
            };
            let mut p = params(p);
            p.insert("repeat".into(), repeat);
            p.insert("delay".into(), delay);
            p.insert("hold".into(), hold);
            if let Ok(Ok((_, run))) = library(cmd_id, Value::from(p)).map(parse) {
                prop_assert!((1..=MAX_REPEAT).contains(&run.repeat));
                prop_assert!(run.delay <= MAX_DELAY);
            }
        }

        /// A hold of any command name gives the action of its tap, or the error of its tap.
        /// A name that the library refuses for a tap gives no panic.
        #[proptest]
        fn hold_maps_the_name_as_its_tap(#[strategy(name())] name: String) {
            use ucr_integration::entity::{EntityKind as _, Remote};
            let hold = Remote::held(name.clone(), None).expect("a hold");
            let hold = parse_held(hold);
            let Ok(tap) = library("send_cmd", json!({ "command": name })) else {
                return Ok(());
            };
            let expected = match parse(tap) {
                Ok((_, mut run)) => {
                    prop_assert_eq!(1, run.actions.len());
                    Ok(("send_cmd", PressAndHold::Hold(run.actions.remove(0))))
                }
                Err((_, e)) => Err((std::borrow::Cow::Borrowed("send_cmd"), e)),
            };
            prop_assert_eq!(Ok(expected), hold);
        }

        /// A sequence of simple commands gives one action for each command.
        #[proptest]
        fn sequence_of_simple_commands(
            #[strategy(prop::collection::vec(prop::sample::select(SimpleCommand::VARIANTS), 1..8))]
            commands: Vec<SimpleCommand>,
        ) {
            let names: Vec<&str> = commands.iter().map(AsRef::as_ref).collect();
            let cmd = library("send_cmd_sequence", json!({ "sequence": names })).expect("sequence");
            let (_, run) = parse(cmd).expect("sequence");
            prop_assert_eq!(names.len(), run.actions.len());
        }
    }
}
