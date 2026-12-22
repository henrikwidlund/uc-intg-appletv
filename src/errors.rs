// Copyright (c) 2022 Unfolded Circle ApS, Markus Zehnder <markus.z@unfoldedcircle.com>
// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Service error, its conversion from ratv errors and to the `CommandError` of the library.

use crate::device::{DEVICE_STOPPED, DeviceStopped};
use crate::logging::{RemoteError, error_text};
use ratv::mrp::Command;
use std::fmt;
use std::io::ErrorKind;
use ucr_integration::entity::CommandError;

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

/// Errors of the device actors and the handlers. The handlers answer the Remote with the
/// [`CommandError`] of each.
///
/// A text can hold text from the Remote. `Display` and `Debug` write each text through
/// [`RemoteError`], so a log line with the error is short and on one line.
///
/// A text of the driver starts with a capital letter and has no period at the end. An error text
/// of a library is passed on as it is.
#[derive(PartialEq, Eq, thiserror::Error, strum::IntoStaticStr)]
#[cfg_attr(test, derive(strum::EnumIter))]
pub enum ServiceError {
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
    /// Too many commands wait for the Apple TV, so the command was dropped.
    #[error("Too many commands are waiting for the Apple TV")]
    TooManyWaiting,
    /// The command is not supported (501). For a command name that the driver does not know,
    /// and a hold, release or stop for an entity without press-and-hold, the text is
    /// `Unknown command: ` and the name.
    #[error("Not supported: {}", RemoteError(.0))]
    NotSupported(String),
}

impl fmt::Debug for ServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The name of the variant.
        let name: &'static str = self.into();
        // No `_` arm, so a new variant must be added to one of the arms.
        match self {
            Self::BadRequest(e)
            | Self::NotFound(e)
            | Self::ServiceUnavailable(e)
            | Self::NotSupported(e) => write!(f, "{name}({})", RemoteError(e)),
            Self::NotConnected | Self::Timeout | Self::TooManyWaiting => f.write_str(name),
        }
    }
}

impl ServiceError {
    /// A refusal or bad input that the user cannot fix on the Remote. Logged at info.
    pub const fn is_refusal(&self) -> bool {
        // No `_` arm, so a new variant must be added to one of the arms.
        match self {
            Self::NotSupported(_) | Self::BadRequest(_) | Self::NotFound(_) => true,
            Self::NotConnected
            | Self::ServiceUnavailable(_)
            | Self::Timeout
            | Self::TooManyWaiting => false,
        }
    }

    /// True if the command was not done and the user can send it again: the Apple TV is not
    /// connected, the time was over, or too many commands were waiting for the Apple TV. The Remote
    /// shows an error for each answer that is not OK, and the user must close it. So the answer to
    /// such a command is OK, and the log says why it was not done.
    ///
    /// An entity command is answered when the device actor accepts it. Two `ServiceUnavailable`
    /// errors come before that answer and are answered as an error: the pairing is not valid, and
    /// the user must pair again; or the actor has stopped ([`Self::from_device_stopped`]). The
    /// others come from the run after the answer and are only logged: a protocol that is not
    /// connected, a command that was not sent ([`NOT_SENT`]), an output id that is not known, and a
    /// ratv error that has no other variant here. The error of a Siri start is not answered through
    /// this function.
    pub const fn answers_ok(&self) -> bool {
        // No `_` arm, so a new variant must be added to one of the arms.
        match self {
            Self::NotConnected | Self::Timeout | Self::TooManyWaiting => true,
            Self::NotSupported(_)
            | Self::BadRequest(_)
            | Self::NotFound(_)
            | Self::ServiceUnavailable(_) => false,
        }
    }

    /// Error for a message to a device actor that was not handled.
    pub fn from_device_stopped(_: DeviceStopped) -> Self {
        // The device actor has stopped, see `crate::panics`.
        Self::ServiceUnavailable(DEVICE_STOPPED.into())
    }
}

/// The answer to the Remote. Each text goes through [`error_text`], so it is short and on one
/// line. [`ServiceError::NotSupported`] is 501, as the library answers an unknown command.
impl From<ServiceError> for CommandError {
    fn from(e: ServiceError) -> Self {
        // No `_` arm, so a new variant must be added to one of the arms.
        match e {
            ServiceError::BadRequest(text) => Self::BadRequest(error_text(text)),
            ServiceError::NotFound(text) => Self::NotFound(error_text(text)),
            ServiceError::NotConnected | ServiceError::TooManyWaiting => {
                Self::ServiceUnavailable(e.to_string())
            }
            ServiceError::ServiceUnavailable(text) => Self::ServiceUnavailable(error_text(text)),
            ServiceError::Timeout => Self::Timeout,
            ServiceError::NotSupported(text) => Self::NotImplemented(error_text(text)),
        }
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
            // From a call: nothing was sent, the input is too large for one message.
            e if e.is_too_large() => {
                Self::BadRequest("The input is too large to send to the Apple TV".into())
            }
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
                ServiceError::BadRequest(_) => ServiceError::BadRequest(long.clone()),
                ServiceError::NotFound(_) => ServiceError::NotFound(long.clone()),
                ServiceError::ServiceUnavailable(_) => {
                    ServiceError::ServiceUnavailable(long.clone())
                }
                ServiceError::NotSupported(_) => ServiceError::NotSupported(long.clone()),
                e @ (ServiceError::NotConnected
                | ServiceError::Timeout
                | ServiceError::TooManyWaiting) => {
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
    fn timed_out_covers_timeouts_and_not_read() {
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
            assert!(timed_out(e), "{e}");
        }
        for e in [
            ratv::Error::Timeout,
            ratv::Error::NoAnswer("x"),
            io(ErrorKind::TimedOut),
        ] {
            assert!(timed_out(&e), "{e}");
        }
        for e in [
            ratv::Error::Closed,
            ratv::Error::Disconnected,
            ratv::Error::NotConnected(ratv::Protocol::Mrp),
        ] {
            assert!(!timed_out(&e), "{e}");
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
            ServiceError::NotConnected,
            ServiceError::TooManyWaiting,
            ServiceError::ServiceUnavailable(String::new()),
            ServiceError::Timeout,
        ] {
            assert!(!e.is_refusal(), "{e}");
        }
    }

    #[test]
    fn device_stopped_error() {
        assert_eq!(
            ServiceError::ServiceUnavailable("The Apple TV is not available".into()),
            ServiceError::from_device_stopped(DeviceStopped)
        );
    }

    /// Each error keeps its kind and its text, short and on one line.
    #[test]
    fn command_errors() {
        let long = format!("a\nb{}", "x".repeat(400));
        let cut = error_text(long.clone());
        assert!(cut.len() < long.len() && !cut.contains('\n'), "{cut}");
        for e in ServiceError::iter() {
            // No `_` arm, so a new variant must be added here.
            let (e, expected) = match e {
                ServiceError::BadRequest(_) => (
                    ServiceError::BadRequest(long.clone()),
                    CommandError::BadRequest(cut.clone()),
                ),
                ServiceError::NotFound(_) => (
                    ServiceError::NotFound(long.clone()),
                    CommandError::NotFound(cut.clone()),
                ),
                ServiceError::NotConnected => (
                    ServiceError::NotConnected,
                    CommandError::ServiceUnavailable("Apple TV is not connected".into()),
                ),
                ServiceError::ServiceUnavailable(_) => (
                    ServiceError::ServiceUnavailable(long.clone()),
                    CommandError::ServiceUnavailable(cut.clone()),
                ),
                ServiceError::Timeout => (ServiceError::Timeout, CommandError::Timeout),
                ServiceError::TooManyWaiting => (
                    ServiceError::TooManyWaiting,
                    CommandError::ServiceUnavailable(
                        "Too many commands are waiting for the Apple TV".into(),
                    ),
                ),
                ServiceError::NotSupported(_) => (
                    ServiceError::NotSupported(long.clone()),
                    CommandError::NotImplemented(cut.clone()),
                ),
            };
            assert_eq!(expected, CommandError::from(e));
        }
    }

    #[test]
    fn invalid_argument_text() {
        assert_eq!(
            ServiceError::BadRequest("invalid rate".into()),
            ratv::Error::InvalidArgument(ratv::Argument::Rate).into()
        );
    }

    #[test]
    fn too_large_text() {
        assert_eq!(
            ServiceError::BadRequest("The input is too large to send to the Apple TV".into()),
            ratv::Error::InvalidArgument(ratv::Argument::MessageSize).into()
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
