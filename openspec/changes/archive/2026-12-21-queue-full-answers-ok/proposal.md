# Proposal

## Why

When too many commands wait for an Apple TV, the driver drops the next command and answers it with
code 503 `Too many commands are waiting for the Apple TV`. The Remote shows each answer that is not
OK as an error that the user must close. This happens when the user presses buttons fast while the
Apple TV connects. The user cannot act on the error: a new press does what the dropped press should
have done. The Denon AVR driver of the same maintainer uses the same rule: a full queue answers OK
and logs a warning.

## What Changes

- A command that comes while 8 commands wait is answered with code 200. It is still dropped: it
  is not queued, ends no run, starts no connect and does not start a hold.
- The driver logs the warning `[<name>] <command> not sent: Too many commands are waiting for the
  Apple TV` for it.
- All other answers stay as they are, for example 501 for a command that is not supported and
  503 for a pairing that is not valid or a device that has stopped.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `command-execution`: a command for a full queue is answered with code 200 and logged as a
  warning.
- `press-and-hold`: a new hold for a full queue is answered with code 200.

## Impact

- Integration API messages: the `result` of `entity_command`, for each entity of a device.
- Apple TV protocols: none. The dropped command sends nothing.
- No tvOS version dependency.
- Code: `src/errors.rs`, `src/device/actor/holds.rs`, `src/device/actor/run.rs`,
  `src/device/actor/mod.rs`, `src/driver/handlers.rs`, `src/driver/voice.rs` and their tests,
  `docs/ARCHITECTURE.md`, `CHANGELOG.md`, new ADR 0024.
- No work needed in ratv or in the UC Rust integration library (`ucr-integration`).
- No new dependencies.
