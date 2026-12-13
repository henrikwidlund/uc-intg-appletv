// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Parse of entity commands, before they go to the device actor.

use crate::entities::remote::RemoteRun;
use crate::entities::{SelectKind, media_player, remote, select};
use crate::errors::ServiceError;
use ucr_integration::entity as lib;

/// A run of one action, once, without a delay.
fn single(action: media_player::Action) -> RemoteRun {
    RemoteRun::once(action)
}

/// Check a media player command of the library. Needs no device state.
pub fn parse_media_player(cmd: lib::MediaPlayerCommand) -> Result<RemoteRun, ServiceError> {
    media_player::action(cmd).map(single)
}

/// Check a remote command of the library. Needs no device state.
pub fn parse_remote(cmd: lib::RemoteCommand) -> Result<RemoteRun, ServiceError> {
    remote::run(cmd)
}

/// Check a command of the library for the select entity `kind`. Needs no device state.
pub fn parse_select(kind: SelectKind, cmd: lib::SelectCommand) -> Result<RemoteRun, ServiceError> {
    select::op(cmd).map(|op| single(media_player::Action::Select(kind, op)))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::entities::EntityKind;
    use serde_json::{Map, Value, json};
    use std::time::Duration;
    use ucr_integration::entity::EntityKind as _;

    /// A command as the library parses it.
    #[derive(Debug, Clone)]
    pub(crate) enum Library {
        MediaPlayer(lib::MediaPlayerCommand),
        Remote(lib::RemoteCommand),
        Select(SelectKind, lib::SelectCommand),
    }

    /// Panics with the error of a command that the library refused.
    fn refused<T>(cmd_id: &str) -> impl FnOnce(lib::CommandError) -> T + '_ {
        move |e| panic!("{cmd_id}: {e}")
    }

    impl Library {
        /// The command of `kind` for `cmd_id` and `params`, as the library parses it. Panics
        /// when the library refuses it, or for a kind whose commands do not go to the actor.
        pub(crate) fn of(kind: EntityKind, cmd_id: &str, params: Value) -> Self {
            let map = params.as_object().cloned().unwrap_or_default();
            match kind {
                EntityKind::MediaPlayer => Self::MediaPlayer(
                    lib::MediaPlayer::parse_command(cmd_id, map).unwrap_or_else(refused(cmd_id)),
                ),
                EntityKind::Remote => Self::Remote(
                    lib::Remote::parse_command(cmd_id, map).unwrap_or_else(refused(cmd_id)),
                ),
                EntityKind::Select(kind) => Self::Select(
                    kind,
                    lib::Select::parse_command(cmd_id, map).unwrap_or_else(refused(cmd_id)),
                ),
                EntityKind::VoiceAssistant | EntityKind::Sensor(_) => {
                    panic!("{kind:?} has no commands for the actor")
                }
            }
        }

        /// The log name and the parse of the command, as the handlers do it.
        pub(crate) fn parse(self) -> (&'static str, Result<RemoteRun, ServiceError>) {
            match self {
                Self::MediaPlayer(cmd) => {
                    (media_player::command_name(&cmd), parse_media_player(cmd))
                }
                Self::Remote(cmd) => (remote::command_name(&cmd), parse_remote(cmd)),
                Self::Select(kind, cmd) => (select::command_name(&cmd), parse_select(kind, cmd)),
            }
        }
    }

    /// The log name and the parse of a command that the library takes, see [`Library`].
    pub(crate) fn typed(
        kind: EntityKind,
        cmd_id: &str,
        params: Value,
    ) -> (&'static str, Result<RemoteRun, ServiceError>) {
        Library::of(kind, cmd_id, params).parse()
    }

    /// The run of a parsed command.
    fn run(op: Result<RemoteRun, ServiceError>) -> RemoteRun {
        op.unwrap_or_else(|e| panic!("not a run: {e}"))
    }

    #[test]
    fn parse_checks_parameters_without_state() {
        let repeat = json!({ "command": "CURSOR_UP", "repeat": 3 });
        let r = run(typed(EntityKind::Remote, "send_cmd", repeat).1);
        assert_eq!(3, r.repeat);
        assert!(matches!(
            typed(
                EntityKind::Remote,
                "send_cmd",
                json!({ "command": "NOT_A_COMMAND" })
            )
            .1,
            Err(ServiceError::BadRequest(_))
        ));
    }

    /// A media player or select command is a run of one action, once, without a delay. A
    /// remote command is its run. The log name is the command id. A simple command that this
    /// driver does not have has the log name `simple` and is not supported.
    #[test]
    fn media_player_and_select_commands_run_once() {
        let (name, op) = typed(EntityKind::MediaPlayer, "play_pause", Value::Null);
        assert_eq!("play_pause", name);
        let r = run(op);
        assert_eq!(vec![media_player::Action::PlayPause], r.actions);
        assert_eq!((1, Duration::ZERO), (r.repeat, r.delay));

        let kind = SelectKind::App;
        let (name, op) = typed(EntityKind::Select(kind), "select_first", Value::Null);
        assert_eq!("select_first", name);
        let r = run(op);
        assert_eq!(
            vec![media_player::Action::Select(
                kind,
                media_player::SelectOp::First
            )],
            r.actions
        );
        assert_eq!((1, Duration::ZERO), (r.repeat, r.delay));

        let params = json!({ "command": "CURSOR_UP", "repeat": 3, "delay": 100 });
        let (name, op) = typed(EntityKind::Remote, "send_cmd", params);
        assert_eq!("send_cmd", name);
        assert_eq!(3, run(op).repeat);

        // A simple command that this driver does not have.
        let (name, op) = typed(EntityKind::MediaPlayer, "NOT_OURS", Value::Null);
        assert_eq!("simple", name);
        assert!(matches!(op, Err(ServiceError::NotSupported(_))));
    }

    /// The remote entity offers no `stop_send`: the library refuses it with 501 before the
    /// handler. A new command ends a long run.
    #[test]
    fn stop_send_is_not_supported() {
        assert!(matches!(
            lib::Remote::parse_command("stop_send", Map::new()),
            Err(lib::CommandError::NotImplemented(_))
        ));
    }

    // The `#[proptest]` macro writes paths that the lint finds too long.
    #[allow(unused_qualifications)]
    mod props {
        use super::super::{parse_media_player, parse_remote, parse_select};
        use crate::entities::media_player::SimpleCommand;
        use crate::entities::{SelectKind, media_player, remote, select};
        use proptest::prelude::*;
        use serde_json::{Map, Value};
        use test_strategy::proptest;
        use ucr_integration::entity::{self as lib, EntityKind as _};

        /// Command ids of the entities, with all ids that read parameters.
        const CMD_IDS: &[&str] = &[
            "on",
            "off",
            "toggle",
            "play_pause",
            "stop",
            "next",
            "previous",
            "seek",
            "volume",
            "volume_up",
            "volume_down",
            "mute_toggle",
            "mute",
            "unmute",
            "select_source",
            "select_sound_mode",
            "shuffle",
            "repeat",
            "play_media",
            "audio_track",
            "subtitle",
            "menu",
            "back",
            "send_cmd",
            "send_cmd_sequence",
            "stop_send",
            "select_option",
            "select_first",
            "select_last",
            "select_next",
            "select_previous",
            "fast_forward",
            "rewind",
        ];

        /// Parameter names of the commands.
        const PARAMS: &[&str] = &[
            "media_position",
            "volume",
            "source",
            "mode",
            "repeat",
            "shuffle",
            "command",
            "sequence",
            "hold",
            "delay",
            "option",
            "cycle",
            "media_id",
            "media_type",
            "session_id",
        ];

        /// Words that some parameters take.
        const WORDS: &[&str] = &["OFF", "ALL", "ONE", "CURSOR_UP", "play_pause", "true"];

        /// Mostly a known command id, a simple command or a digit, or any text.
        fn cmd_id() -> impl Strategy<Value = String> {
            use strum::VariantArray;
            prop_oneof![
                4 => prop::sample::select(CMD_IDS).prop_map(str::to_owned),
                1 => prop::sample::select(SimpleCommand::VARIANTS)
                    .prop_map(|c| AsRef::<str>::as_ref(&c).to_owned()),
                1 => (0u8..12).prop_map(|n| format!("digit_{n}")),
                1 => any::<String>(),
            ]
        }

        /// Null, a bool, a number, text or a list of text. Mostly values in the valid ranges and
        /// words that the parameters take.
        fn value() -> impl Strategy<Value = Value> {
            prop_oneof![
                1 => Just(Value::Null),
                3 => any::<bool>().prop_map(Value::from),
                3 => (-10i64..120).prop_map(Value::from),
                3 => (-10.0f64..120.0).prop_map(Value::from),
                1 => any::<u64>().prop_map(Value::from),
                1 => any::<f64>().prop_map(Value::from),
                1 => (" ?", -10.0f64..120.0, " ?")
                    .prop_map(|(a, n, b)| Value::from(format!("{a}{n}{b}"))),
                3 => prop::sample::select(WORDS).prop_map(Value::from),
                1 => any::<String>().prop_map(Value::from),
                1 => prop::collection::vec(any::<String>(), 0..4).prop_map(Value::from),
            ]
        }

        /// Each known parameter with a chance of one half, and one unknown parameter.
        fn params() -> impl Strategy<Value = Map<String, Value>> {
            (
                prop::collection::vec(prop::option::of(value()), PARAMS.len()),
                "[a-z_]{1,12}",
                value(),
            )
                .prop_map(|(values, other, other_value)| {
                    let mut map: Map<String, Value> = PARAMS
                        .iter()
                        .zip(values)
                        .filter_map(|(name, v)| Some(((*name).to_owned(), v?)))
                        .collect();
                    map.entry(other).or_insert(other_value);
                    map
                })
        }

        /// Known and unknown command ids with known and unknown parameters (null, bool, number,
        /// text, list of text), for each entity kind with commands: no panic for the commands
        /// that the library takes. The handlers take the name of each command first.
        #[proptest]
        fn parse_never_panics(
            #[strategy(cmd_id())] cmd_id: String,
            #[strategy(params())] map: Map<String, Value>,
        ) {
            if let Ok(cmd) = lib::MediaPlayer::parse_command(&cmd_id, map.clone()) {
                let _ = media_player::command_name(&cmd);
                let _ = parse_media_player(cmd);
            }
            if let Ok(cmd) = lib::Remote::parse_command(&cmd_id, map.clone()) {
                let _ = remote::command_name(&cmd);
                let _ = parse_remote(cmd);
            }
            if let Ok(cmd) = lib::Select::parse_command(&cmd_id, map) {
                let _ = select::command_name(&cmd);
                let _ = parse_select(SelectKind::App, cmd);
            }
        }
    }
}
