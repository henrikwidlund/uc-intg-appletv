// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Entity commands as the library parses them, and their parse to a run of the device actor.

use crate::entities::remote::RemoteRun;
use crate::entities::{EntityKind, SelectKind, media_player, remote, select};
use crate::errors::ServiceError;
use ucr_integration::entity as lib;

/// A library command of an entity whose commands go to the device actor.
#[derive(Debug, Clone)]
pub enum EntityCommand {
    /// A command of the media player entity.
    MediaPlayer(lib::MediaPlayerCommand),
    /// A command of the remote entity.
    Remote(lib::RemoteCommand),
    /// A command of the select entity of this kind.
    Select(SelectKind, lib::SelectCommand),
}

impl EntityCommand {
    /// The entity kind of the command.
    pub const fn kind(&self) -> EntityKind {
        match self {
            Self::MediaPlayer(_) => EntityKind::MediaPlayer,
            Self::Remote(_) => EntityKind::Remote,
            Self::Select(kind, _) => EntityKind::Select(*kind),
        }
    }

    /// The log name and the parse of the command. A media player or select command is a run of
    /// one action.
    pub fn parse(self) -> (&'static str, Result<RemoteRun, ServiceError>) {
        match self {
            Self::MediaPlayer(cmd) => {
                let (name, action) = media_player::parse(cmd);
                (name, action.map(RemoteRun::once))
            }
            Self::Remote(cmd) => remote::parse(cmd),
            Self::Select(kind, cmd) => {
                let (name, op) = select::parse(cmd);
                let run = op.map(|op| RemoteRun::once(media_player::Action::Select(kind, op)));
                (name, run)
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
