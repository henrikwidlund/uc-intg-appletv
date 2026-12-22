# Proposal

## Why

The log has warnings for cases that are normal. A command for an Apple TV that is off or not
reachable is not sent and logs a warning, but an Apple TV that is off is the normal case. One
failed connect at the end of the 3 s network retry window logs two warnings:
`[<name>] network not ready` and `[<name>] connect failed: <error>`. A user who reads the log
with `journalctl -p warning` sees problems where there are none.

## What Changes

- A command that is not sent or fails with `Apple TV is not connected` is logged at info level.
  The texts stay. A timeout and all other errors stay at warning level. The warning for a full
  queue stays (ADR 0024).
- At the end of the network retry window only `[<name>] connect failed: <error>` is a warning.
  The `[<name>] network not ready` line is a debug line.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `command-execution`: the log level of a command that fails with `Apple TV is not connected`
  (one new requirement, two modified ones).
- `device-connection`: the log line at the end of the network retry window.

## Impact

- Integration API messages: none. Apple TV protocols: none. No tvOS version dependency.
- Code: `src/device/actor/run.rs`, `src/device/actor/connect.rs` and their tests,
  `CHANGELOG.md`.
- tools/remote-sim: `CONNECT_FAILED` in `tools/remote-sim/src/checks.rs` lists
  `] network not ready`; the text stays in the source, and `] connect failed: ` follows it.
- No work needed in ratv or in the UC Rust integration library (`ucr-integration`).
- No new dependencies.
