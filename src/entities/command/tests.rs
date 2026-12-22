// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Test helpers and tests of the parse of entity commands, as the handlers do it before the
//! device actor.

use super::EntityCommand;
use crate::entities::remote::RemoteRun;
use crate::entities::{EntityKind, Parsed};
use serde_json::Value;
use ucr_integration::entity::{self as lib, EntityKind as _};

/// Panics with the error of a command that the library refused.
fn refused<T>(cmd_id: &str) -> impl FnOnce(lib::CommandError) -> T + '_ {
    move |e| panic!("{cmd_id}: {e}")
}

impl EntityCommand {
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
}

/// The log name and the parse of a command that the library takes, see [`EntityCommand::of`].
pub(crate) fn typed(kind: EntityKind, cmd_id: &str, params: Value) -> Parsed<RemoteRun> {
    EntityCommand::of(kind, cmd_id, params).parse()
}

// The `#[proptest]` macro writes full paths that the lint finds not needed.
#[allow(unused_qualifications)]
mod props {
    use super::EntityCommand;
    use crate::entities::media_player::SimpleCommand;
    use crate::entities::{EntityKind, SelectKind};
    use proptest::prelude::*;
    use serde_json::json;
    use std::borrow::Cow;
    use std::time::Duration;
    use strum::{VariantArray, VariantNames};
    use test_strategy::proptest;
    use ucr_integration::entity as lib;

    /// A command name: a simple command, a media player command id, a `remote.` name or any
    /// text.
    fn name() -> impl Strategy<Value = String> {
        prop_oneof![
            prop::sample::select(SimpleCommand::VARIANTS).prop_map(|c| c.as_ref().to_owned()),
            prop::sample::select(uc_api::MediaPlayerCommand::VARIANTS).prop_map(str::to_owned),
            "remote\\.[a-z_]{0,10}",
            any::<String>(),
        ]
    }

    /// A small number, a number near the limits of the library, or any number.
    fn number() -> impl Strategy<Value = u32> {
        prop_oneof![0u32..30, 0u32..20_000, any::<u32>()]
    }

    /// Each command id of the Integration API with valid values, any digit and any simple
    /// command. The commands with fields that only the library can set are made by
    /// [`EntityCommand::of`].
    fn media_player() -> impl Strategy<Value = EntityCommand> {
        use lib::MediaPlayerCommand as C;
        let api = (
            // Not `stop_send`: the library refuses it, and `EntityCommand::of` panics on a
            // refused command.
            prop::sample::select(uc_api::MediaPlayerCommand::VARIANTS)
                .prop_filter("stop_send", |id| *id != "stop_send"),
            any::<u32>(),
            0u8..=100,
            prop::sample::select(["OFF", "ALL", "ONE"].as_slice()),
            any::<bool>(),
            any::<String>(),
        )
            .prop_map(|(cmd_id, position, volume, repeat, shuffle, text)| {
                let params = json!({
                    "media_position": position,
                    "volume": volume,
                    "repeat": repeat,
                    "shuffle": shuffle,
                    "source": text,
                    "mode": text,
                    "media_id": text,
                });
                EntityCommand::of(EntityKind::MediaPlayer, cmd_id, params)
            });
        prop_oneof![
            4 => api,
            1 => any::<u8>().prop_map(|digit| EntityCommand::MediaPlayer(C::Digit(digit))),
            1 => name().prop_map(|name| EntityCommand::MediaPlayer(C::Simple(name))),
        ]
    }

    /// The power commands, and both send commands with any names, repeat, delay and hold. The
    /// send commands have fields that only the library can set, so [`EntityCommand::of`] makes
    /// them.
    fn remote() -> impl Strategy<Value = EntityCommand> {
        use lib::RemoteCommand as C;
        let send = (
            prop::collection::vec(name(), 1..16),
            number(),
            prop::option::of(number()),
            number(),
            any::<bool>(),
        )
            .prop_map(|(names, repeat, delay, hold, sequence)| {
                let cmd_id = if sequence {
                    "send_cmd_sequence"
                } else {
                    "send_cmd"
                };
                let params = json!({
                    "command": names[0],
                    "sequence": names,
                    "repeat": repeat,
                    "delay": delay,
                    "hold": hold,
                });
                EntityCommand::of(EntityKind::Remote, cmd_id, params)
            });
        prop_oneof![
            1 => prop::sample::select([C::On, C::Off, C::Toggle].as_slice())
                .prop_map(EntityCommand::Remote),
            4 => send,
        ]
    }

    /// Each select command for any select kind. The commands with fields that only the library
    /// can set are made by [`EntityCommand::of`].
    fn select() -> impl Strategy<Value = EntityCommand> {
        use lib::SelectCommand as C;
        let kind = || prop::sample::select(SelectKind::VARIANTS);
        let direct = prop_oneof![
            any::<String>().prop_map(C::Option),
            Just(C::First),
            Just(C::Last),
        ];
        let step = (
            kind(),
            prop::sample::select(["select_next", "select_previous"].as_slice()),
            any::<bool>(),
        )
            .prop_map(|(kind, cmd_id, cycle)| {
                EntityCommand::of(EntityKind::Select(kind), cmd_id, json!({ "cycle": cycle }))
            });
        prop_oneof![
            (kind(), direct).prop_map(|(kind, cmd)| EntityCommand::Select(kind, cmd)),
            step,
        ]
    }

    /// Any command of each entity kind with commands: no panic and a name for the log. A media
    /// player or select command is a run of one action, once, without a delay.
    #[proptest]
    fn parse_never_panics(
        #[strategy(prop_oneof![media_player(), remote(), select()])] cmd: EntityCommand,
    ) {
        let remote = cmd.kind() == EntityKind::Remote;
        let (name, run) = match cmd.parse() {
            Ok(parsed) => parsed,
            // The name of a refused simple command is any text from the Remote, also an empty text.
            Err((name, _)) => {
                prop_assert!(matches!(name, Cow::Owned(_)) || !name.is_empty());
                return Ok(());
            }
        };
        prop_assert!(!name.is_empty());
        if !remote {
            let shape = (run.actions.len(), run.repeat, run.delay);
            prop_assert_eq!((1, 1, Duration::ZERO), shape);
        }
    }
}
