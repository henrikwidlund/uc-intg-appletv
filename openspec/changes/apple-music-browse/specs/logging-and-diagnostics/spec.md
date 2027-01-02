# Spec Delta

## MODIFIED Requirements

### Requirement: WebSocket lines below info need RUST_LOG
Lines of the WebSocket crates `tungstenite` and `tokio_tungstenite` below info SHALL be logged
only when `RUST_LOG` has a level for the crate, whatever the level of the driver. At trace,
`tungstenite` logs each message between the Remote and the driver in full, with the PIN, the
AirPlay password, the Apple Music developer token and the backup with the Music User Tokens in
clear text.

#### Scenario: Trace for the whole log
- **WHEN** the level trace is chosen for the whole log and `RUST_LOG` is not set
- **THEN** the driver logs its own trace lines and no debug or trace lines of `tungstenite` or
  `tokio_tungstenite`

#### Scenario: RUST_LOG names the crate
- **WHEN** the driver runs with `RUST_LOG=info,tungstenite=trace`
- **THEN** the log has the trace lines of `tungstenite`

## ADDED Requirements

### Requirement: The driver does not log the Apple Music tokens
The driver SHALL NOT log the developer token or a Music User Token in its own lines, at any log
level. A log line about a request to Apple SHALL name the kind of request and the status, not
the headers. Message tracing with `UC_API_MSG_TRACING` SHALL show `***` in place of the value of
the developer token field. The trace lines of `tungstenite` are the one exception (see
`WebSocket lines below info need RUST_LOG`).

#### Scenario: A refused request at trace level
- **WHEN** Apple refuses a library request while the log level is trace
- **THEN** the warning names the request and the status, and no log line has a token

#### Scenario: The developer token page with message tracing on
- **WHEN** the user enters the developer token while `UC_API_MSG_TRACING=all` and the debug level
  are on
- **THEN** the traced setup message shows `***` in place of the token
