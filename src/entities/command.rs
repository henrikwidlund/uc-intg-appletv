// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Parse of entity commands, before they go to the device actor.

use crate::device::CommandOp;
use crate::entities::remote::RemoteRun;
use crate::entities::{EntityKind, media_player, remote, select, voice};
use crate::errors::ServiceError;
use crate::logging::RemoteText;
use serde_json::{Map, Value};
use std::time::Duration;

/// Check the parameters of an entity command. Needs no device state.
pub fn parse(
    kind: EntityKind,
    cmd_id: &str,
    params: Option<&Map<String, Value>>,
) -> Result<CommandOp, ServiceError> {
    let single = |action| {
        CommandOp::Run(RemoteRun {
            actions: vec![action],
            repeat: 1,
            delay: Duration::ZERO,
        })
    };
    Ok(match kind {
        EntityKind::MediaPlayer => single(media_player::command(cmd_id, params)?),
        EntityKind::Remote => CommandOp::Run(remote::command(cmd_id, params)?),
        EntityKind::Select(kind) => single(media_player::Action::Select(
            kind,
            select::command(cmd_id, params)?,
        )),
        EntityKind::VoiceAssistant if cmd_id == "voice_start" => CommandOp::VoiceStart {
            session_id: voice::session_id(params)?,
        },
        EntityKind::Sensor(_) | EntityKind::VoiceAssistant => {
            return Err(ServiceError::NotSupported(RemoteText(cmd_id).to_string()));
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entities::SensorKind;
    use serde_json::json;

    fn parse_json(
        kind: EntityKind,
        cmd_id: &str,
        params: Value,
    ) -> Result<CommandOp, ServiceError> {
        parse(kind, cmd_id, params.as_object())
    }

    /// The run of a parsed command.
    fn run(op: Result<CommandOp, ServiceError>) -> RemoteRun {
        match op {
            Ok(CommandOp::Run(run)) => run,
            other => panic!("not a run: {other:?}"),
        }
    }

    #[test]
    fn parse_checks_parameters_without_state() {
        let repeat = json!({ "command": "CURSOR_UP", "repeat": 3 });
        let r = run(parse_json(EntityKind::Remote, "send_cmd", repeat));
        assert_eq!(3, r.repeat);
        assert!(matches!(
            parse_json(
                EntityKind::Remote,
                "send_cmd",
                json!({ "command": "NOT_A_COMMAND" })
            ),
            Err(ServiceError::BadRequest(_))
        ));
        assert!(matches!(
            parse_json(EntityKind::Sensor(SensorKind::App), "x", Value::Null),
            Err(ServiceError::NotSupported(_))
        ));
    }

    /// A media player or select command is a run of one action, once, without a delay.
    #[test]
    fn media_player_and_select_commands_run_once() {
        let r = run(parse_json(
            EntityKind::MediaPlayer,
            "play_pause",
            Value::Null,
        ));
        assert_eq!(vec![media_player::Action::PlayPause], r.actions);
        assert_eq!((1, Duration::ZERO), (r.repeat, r.delay));
        let kind = crate::entities::SelectKind::App;
        let r = run(parse_json(
            EntityKind::Select(kind),
            "select_first",
            Value::Null,
        ));
        assert_eq!(
            vec![media_player::Action::Select(
                kind,
                media_player::SelectOp::First
            )],
            r.actions
        );
        assert_eq!((1, Duration::ZERO), (r.repeat, r.delay));
        assert!(matches!(
            parse_json(EntityKind::MediaPlayer, "not_a_command", Value::Null),
            Err(ServiceError::BadRequest(_))
        ));
        assert!(matches!(
            parse_json(EntityKind::Select(kind), "not_a_command", Value::Null),
            Err(ServiceError::BadRequest(_))
        ));
    }

    /// The remote entity offers no `stop_send`: a new command ends a long run.
    #[test]
    fn stop_send_is_not_supported() {
        assert_eq!(
            Err(ServiceError::NotSupported("stop_send".into())),
            parse_json(EntityKind::Remote, "stop_send", Value::Null)
        );
    }

    #[test]
    fn voice_start_takes_the_session_id() {
        let voice = EntityKind::VoiceAssistant;
        assert_eq!(
            Ok(CommandOp::VoiceStart { session_id: 5 }),
            parse_json(voice, "voice_start", json!({ "session_id": 5 }))
        );
        assert_eq!(
            Err(ServiceError::BadRequest(
                "Missing parameter: session_id".into()
            )),
            parse_json(voice, "voice_start", Value::Null)
        );
        assert_eq!(
            Err(ServiceError::NotSupported(
                RemoteText("voice_end").to_string()
            )),
            parse_json(voice, "voice_end", json!({ "session_id": 5 }))
        );
    }

    // The `#[proptest]` macro writes paths that the lint finds too long.
    #[allow(unused_qualifications)]
    mod props {
        use super::super::parse;
        use crate::entities::EntityKind;
        use proptest::prelude::*;
        use serde_json::{Map, Value};
        use test_strategy::proptest;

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
            "voice_start",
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

        /// Mostly a known command id, or any text.
        fn cmd_id() -> impl Strategy<Value = String> {
            prop_oneof![
                4 => prop::sample::select(CMD_IDS).prop_map(str::to_owned),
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
        /// text, list of text), for each entity: no panic.
        #[proptest]
        fn parse_never_panics(
            #[strategy(cmd_id())] cmd_id: String,
            #[strategy(params())] map: Map<String, Value>,
        ) {
            for kind in EntityKind::all() {
                let _ = parse(kind, &cmd_id, Some(&map));
            }
        }
    }
}
