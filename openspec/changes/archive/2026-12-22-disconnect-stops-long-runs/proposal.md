# Proposal

## Why

A long remote run, for example a `send_cmd_sequence` with a delay or a `send_cmd` with a repeat,
goes on after the Remote asks to disconnect the device. The run holds the command lock and a
clone of the connection handle, so it keeps sending key presses to the Apple TV while the Remote
sleeps, and the connection stays open until the run ends. The user does not expect presses after
the Remote went to standby.

## What Changes

- A disconnect that a Remote asks for ends each long remote run that runs or waits, also when a
  connect during the disconnect wait keeps the connection.
- A single command, for example power off before standby, is not ended: the disconnect still
  waits up to 2 s for it.
- A lost connection does not end a long run: a run of which nothing was sent is still sent once
  more after the reconnect.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `command-execution`: a disconnect that a Remote asks for ends the long remote runs (a new
  requirement). Two requirements get a small change so that they do not disagree with it:
  "Commands before a disconnect are not sent" and "Log texts of a command that is not sent".
- `device-connection`: the disconnect wait is for a single command; a long run is ended.

## Impact

- Integration API messages: none change. The trigger is the `Disconnect` that the library sends
  when no Remote uses the device anymore (standby, `disconnect`, last unsubscribe).
- Apple TV protocols: none. The run stops sending.
- No tvOS version dependency.
- Code: `src/device/actor/mod.rs`, `src/device/actor/run.rs` and their tests, doc comments in
  `src/device/actor/holds.rs` and `src/device/mod.rs`, `docs/ARCHITECTURE.md`, `README.md`,
  `CHANGELOG.md`.
- No work needed in ratv or in the UC Rust integration library (`ucr-integration`).
- No new dependencies.
