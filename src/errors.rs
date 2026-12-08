// Copyright (c) 2022 Unfolded Circle ApS, Markus Zehnder <markus.z@unfoldedcircle.com>
// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Service error with conversions from common errors.

use crate::logging::RemoteError;
use actix::MailboxError;
use log::error;
use ratv::mrp::Command;
use std::fmt;
use std::io::ErrorKind;

/// Text for a request that was not sent because the Apple TV does not read.
pub const NOT_SENT: &str = "Apple TV does not read, not sent";

/// The network of this computer is down. False when only the Apple TV cannot be reached, so a
/// scan can still find it at a new address. [`ratv::Error::is_network_down`] is true for both.
pub fn network_down(e: &ratv::Error) -> bool {
    let ratv::Error::Io(io) = e.root_cause() else {
        return false;
    };
    matches!(
        io.kind(),
        ErrorKind::NetworkDown | ErrorKind::NetworkUnreachable
    )
}

/// No answer, or the Apple TV does not read. Counts toward a reconnect.
pub fn timed_out(e: &ratv::Error) -> bool {
    e.is_timeout() || e.is_not_reading()
}

/// Name of a command in a user text.
const fn command_name(command: Command) -> &'static str {
    match command {
        Command::ChangeShuffleMode | Command::AdvanceShuffleMode => "shuffle",
        Command::ChangeRepeatMode | Command::AdvanceRepeatMode => "repeat",
        Command::ChangePlaybackRate => "playback speed",
        _ => "this command",
    }
}

/// Errors returned to the Remote as WebSocket error responses.
///
/// A text can hold text from the Remote. `Display` and `Debug` write each text through
/// [`RemoteError`], so a log line with the error is short and on one line.
#[derive(PartialEq, Eq, thiserror::Error, strum::IntoStaticStr)]
#[cfg_attr(test, derive(strum::EnumIter))]
pub enum ServiceError {
    #[error("Internal server error: {}", RemoteError(.0))]
    InternalServerError(String),
    #[error("Serialization error: {}", RemoteError(.0))]
    SerializationError(String),
    #[error("Bad request: {}", RemoteError(.0))]
    BadRequest(String),
    #[error("Not found: {}", RemoteError(.0))]
    NotFound(String),
    #[error("Apple TV is not connected")]
    NotConnected,
    #[error("Service unavailable: {}", RemoteError(.0))]
    ServiceUnavailable(String),
    #[error("Timeout")]
    Timeout,
    #[error("Not supported: {}", RemoteError(.0))]
    NotSupported(String),
}

impl fmt::Debug for ServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The name of the variant.
        let name: &'static str = self.into();
        // No `_` arm, so a new variant must be added to one of the arms.
        match self {
            Self::InternalServerError(e)
            | Self::SerializationError(e)
            | Self::BadRequest(e)
            | Self::NotFound(e)
            | Self::ServiceUnavailable(e)
            | Self::NotSupported(e) => write!(f, "{name}({})", RemoteError(e)),
            Self::NotConnected | Self::Timeout => f.write_str(name),
        }
    }
}

impl From<std::io::Error> for ServiceError {
    fn from(error: std::io::Error) -> Self {
        match error.kind() {
            ErrorKind::NotFound => Self::NotFound(error.to_string()),
            ErrorKind::AlreadyExists | ErrorKind::InvalidInput | ErrorKind::InvalidData => {
                Self::BadRequest(error.to_string())
            }
            ErrorKind::ConnectionRefused
            | ErrorKind::ConnectionReset
            | ErrorKind::ConnectionAborted
            | ErrorKind::NotConnected
            | ErrorKind::AddrInUse
            | ErrorKind::AddrNotAvailable => Self::ServiceUnavailable(error.to_string()),
            ErrorKind::TimedOut => Self::Timeout,
            _ => {
                error!("Internal error: {error:?}");
                Self::InternalServerError(error.to_string())
            }
        }
    }
}

/// For a message to a device actor, use [`ServiceError::from_device_mailbox`].
impl From<MailboxError> for ServiceError {
    fn from(e: MailboxError) -> Self {
        Self::InternalServerError(format!("Internal message error: {e}"))
    }
}

impl ServiceError {
    /// A refusal or bad input that the user cannot fix on the Remote. Logged at info.
    pub const fn is_refusal(&self) -> bool {
        // No `_` arm, so a new variant must be added to one of the arms.
        match self {
            Self::NotSupported(_) | Self::BadRequest(_) | Self::NotFound(_) => true,
            Self::InternalServerError(_)
            | Self::SerializationError(_)
            | Self::NotConnected
            | Self::ServiceUnavailable(_)
            | Self::Timeout => false,
        }
    }

    /// True if the command was not done and the user can send it again: the Apple TV is not
    /// connected, or the time was over. The Remote shows an error for each answer that is not
    /// OK, and the user must close it. So the answer to such a command is OK, and the log says
    /// why it was not done. `ServiceUnavailable` stays an error: the pairing is not valid and
    /// the user must pair again.
    pub const fn answers_ok(&self) -> bool {
        // No `_` arm, so a new variant must be added to one of the arms.
        match self {
            Self::NotConnected | Self::Timeout => true,
            Self::NotSupported(_)
            | Self::BadRequest(_)
            | Self::NotFound(_)
            | Self::InternalServerError(_)
            | Self::SerializationError(_)
            | Self::ServiceUnavailable(_) => false,
        }
    }

    /// Error for a message to a device actor that was not handled.
    pub fn from_device_mailbox(e: MailboxError) -> Self {
        match e {
            // The device actor is stopped: the device was removed or replaced.
            MailboxError::Closed => {
                Self::NotFound("The Apple TV was removed or reconfigured".into())
            }
            MailboxError::Timeout => Self::Timeout,
        }
    }
}

impl From<serde_json::Error> for ServiceError {
    fn from(e: serde_json::Error) -> Self {
        // The text can hold text from the Remote. `Display` cuts and escapes it.
        Self::SerializationError(e.to_string())
    }
}

impl From<ratv::Error> for ServiceError {
    fn from(e: ratv::Error) -> Self {
        match e {
            ratv::Error::NotConnected(p) => Self::ServiceUnavailable(format!("{p} not connected")),
            e if e.is_closed() => Self::NotConnected,
            e if e.is_not_reading() => Self::ServiceUnavailable(NOT_SENT.into()),
            e if e.is_timeout() => Self::Timeout,
            // The app's command list lacks the command. For a rate: lacks the rate, or there is
            // no list. Nothing was sent.
            ratv::Error::NotListed(command) => Self::NotSupported(format!(
                "The app does not support {}",
                command_name(command)
            )),
            ratv::Error::InvalidArgument(_) | ratv::Error::NoTextField | ratv::Error::NoChapter => {
                Self::BadRequest(e.to_string())
            }
            // Refusals, or no volume control on the device. Mapped to `NotSupported`, which is
            // logged at info.
            ratv::Error::VolumeNotAvailable => {
                Self::NotSupported("Volume control is not available on this Apple TV".into())
            }
            ratv::Error::CommandFailed { .. } => {
                Self::NotSupported("The app did not run the command".into())
            }
            e if e.is_rejected() => {
                Self::NotSupported(format!("The Apple TV refused the command: {e}"))
            }
            // From a call: nothing was sent, the input is too large for one message.
            e if e.is_too_large() => {
                Self::BadRequest("The input is too large to send to the Apple TV".into())
            }
            // Only connect and pair return `Io`. Never a bad request.
            ratv::Error::Io(io) => Self::ServiceUnavailable(io.to_string()),
            e => Self::ServiceUnavailable(e.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::logging::breaks_line;
    use strum::IntoEnumIterator;

    #[test]
    fn display_and_debug_are_short_and_on_one_line() {
        assert_eq!("NotConnected", format!("{:?}", ServiceError::NotConnected));
        assert_eq!(
            "BadRequest(a)",
            format!("{:?}", ServiceError::BadRequest("a".into()))
        );
        let long = format!("a\nb\u{2028}{}", "x".repeat(400));
        for e in ServiceError::iter() {
            // No `_` arm, so a new variant must be added here.
            let e = match e {
                ServiceError::InternalServerError(_) => {
                    ServiceError::InternalServerError(long.clone())
                }
                ServiceError::SerializationError(_) => {
                    ServiceError::SerializationError(long.clone())
                }
                ServiceError::BadRequest(_) => ServiceError::BadRequest(long.clone()),
                ServiceError::NotFound(_) => ServiceError::NotFound(long.clone()),
                ServiceError::ServiceUnavailable(_) => {
                    ServiceError::ServiceUnavailable(long.clone())
                }
                ServiceError::NotSupported(_) => ServiceError::NotSupported(long.clone()),
                e @ (ServiceError::NotConnected | ServiceError::Timeout) => {
                    assert_ne!("", e.to_string());
                    let name: &str = (&e).into();
                    assert_eq!(name, format!("{e:?}"));
                    continue;
                }
            };
            let text = e.to_string();
            assert!(!text.chars().any(breaks_line), "{text}");
            assert!(text.contains(": a\\nb\\u{2028}x"), "{text}");
            assert!(text.ends_with("x..."), "{text}");
            assert!(text.len() < long.len(), "{text}");
            let debug = format!("{e:?}");
            assert!(!debug.chars().any(breaks_line), "{debug}");
            let name: &str = (&e).into();
            assert!(
                debug.starts_with(&format!("{name}(a\\nb\\u{{2028}}x")),
                "{debug}"
            );
            assert!(debug.ends_with("x...)"), "{debug}");
            assert!(debug.len() < long.len(), "{debug}");
        }
    }

    #[test]
    fn timed_out_and_not_read() {
        let step = ratv::Error::PairingStep {
            step: "pair-setup M2",
            skipped: Vec::new(),
            source: Box::new(ratv::Error::QueueFull),
        };
        let not_read_errors = [
            ratv::Error::SendTimeout("press"),
            ratv::Error::QueueFull,
            step,
        ];
        for e in &not_read_errors {
            assert!(e.is_not_reading() && timed_out(e), "{e}");
        }
        for e in [
            ratv::Error::Timeout,
            ratv::Error::NoAnswer("x"),
            io(ErrorKind::TimedOut),
        ] {
            assert!(!e.is_not_reading() && timed_out(&e), "{e}");
        }
        for e in [
            ratv::Error::Closed,
            ratv::Error::Disconnected,
            ratv::Error::NotConnected(ratv::Protocol::Mrp),
        ] {
            assert!(!e.is_not_reading() && !timed_out(&e), "{e}");
        }
    }

    #[test]
    fn network_down_only_for_this_computer() {
        use std::io::Error as IoError;
        for kind in [ErrorKind::NetworkDown, ErrorKind::NetworkUnreachable] {
            let step = ratv::Error::PairingStep {
                step: "pair-setup M2",
                skipped: Vec::new(),
                source: Box::new(ratv::Error::Io(IoError::from(kind))),
            };
            assert!(
                network_down(&ratv::Error::Io(IoError::from(kind))),
                "{kind}"
            );
            assert!(network_down(&step), "{kind}");
        }
        for e in [
            ratv::Error::Io(IoError::from(ErrorKind::HostUnreachable)),
            ratv::Error::Io(IoError::from(ErrorKind::ConnectionRefused)),
            ratv::Error::Timeout,
        ] {
            assert!(!network_down(&e), "{e}");
        }
    }

    fn io(kind: ErrorKind) -> ratv::Error {
        ratv::Error::Io(std::io::Error::from(kind))
    }

    #[test]
    fn closed_and_send_timeout() {
        for e in [ratv::Error::Closed, ratv::Error::Disconnected] {
            assert_eq!(ServiceError::NotConnected, e.into());
        }
        assert_eq!(ServiceError::Timeout, ratv::Error::NoAnswer("x").into());
        for e in [ratv::Error::SendTimeout("press"), ratv::Error::QueueFull] {
            assert_eq!(ServiceError::ServiceUnavailable(NOT_SENT.into()), e.into());
        }
    }

    #[test]
    fn ratv_timeouts_and_io_errors() {
        assert_eq!(ServiceError::Timeout, io(ErrorKind::TimedOut).into());
        let step = ratv::Error::PairingStep {
            step: "pair-verify M2",
            skipped: Vec::new(),
            source: Box::new(ratv::Error::Timeout),
        };
        assert_eq!(ServiceError::Timeout, step.into());
        for kind in [
            ErrorKind::ConnectionRefused,
            ErrorKind::InvalidInput,
            ErrorKind::InvalidData,
            ErrorKind::NotFound,
            ErrorKind::Other,
        ] {
            assert!(
                matches!(io(kind).into(), ServiceError::ServiceUnavailable(_)),
                "{kind:?}"
            );
        }
    }

    #[test]
    fn refusals() {
        for e in [
            ServiceError::NotSupported(String::new()),
            ServiceError::BadRequest(String::new()),
            ServiceError::NotFound(String::new()),
        ] {
            assert!(e.is_refusal(), "{e}");
        }
        for e in [
            ServiceError::InternalServerError(String::new()),
            ServiceError::SerializationError(String::new()),
            ServiceError::NotConnected,
            ServiceError::ServiceUnavailable(String::new()),
            ServiceError::Timeout,
        ] {
            assert!(!e.is_refusal(), "{e}");
        }
    }

    #[test]
    fn mailbox_errors() {
        assert!(matches!(
            ServiceError::from(MailboxError::Closed),
            ServiceError::InternalServerError(_)
        ));
        assert_eq!(
            ServiceError::NotFound("The Apple TV was removed or reconfigured".into()),
            ServiceError::from_device_mailbox(MailboxError::Closed)
        );
        assert_eq!(
            ServiceError::Timeout,
            ServiceError::from_device_mailbox(MailboxError::Timeout)
        );
    }

    #[test]
    fn invalid_argument_text() {
        assert_eq!(
            ServiceError::BadRequest("invalid rate".into()),
            ratv::Error::InvalidArgument(ratv::Argument::Rate).into()
        );
    }

    #[test]
    fn not_listed_text() {
        for (command, what) in [
            (Command::ChangeShuffleMode, "shuffle"),
            (Command::AdvanceShuffleMode, "shuffle"),
            (Command::ChangeRepeatMode, "repeat"),
            (Command::AdvanceRepeatMode, "repeat"),
            (Command::ChangePlaybackRate, "playback speed"),
        ] {
            assert_eq!(
                ServiceError::NotSupported(format!("The app does not support {what}")),
                ratv::Error::NotListed(command).into()
            );
        }
    }

    #[test]
    fn refusals_are_not_supported() {
        assert!(matches!(
            ServiceError::from(ratv::Error::VolumeNotAvailable),
            ServiceError::NotSupported(_)
        ));
        let failed = ratv::Error::CommandFailed {
            send_error: 0,
            handler_status: 404,
        };
        assert!(failed.is_rejected());
        assert_eq!(
            ServiceError::NotSupported("The app did not run the command".into()),
            failed.into()
        );
    }
}
