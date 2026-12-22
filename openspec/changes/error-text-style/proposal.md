# Proposal

## Why

The Remote shows the text of an error to the user. The texts of the driver do not follow one
style: some end with a period, one starts with a small letter, one has two sentences, and a 501
answer for a command id has only the bare id as its text, for example `stop_send`, which tells the
user nothing. The Denon AVR driver of the same maintainer has one rule for its texts.

## What Changes

- Every error text that the driver writes for the Remote starts with a capital letter and has no
  period at the end. A text of a library (ratv, `ucr-integration`) is passed on as it is. The pages
  of the setup are not part of this change.
- New texts: `The Apple TV is not available`,
  `The connection to the Apple TV closed before Siri started`, `No audio from the Remote`,
  `Siri is off on the Apple TV: Settings > General > Siri` and
  `Apple TV did not start listening, check that Siri is on: Settings > General > Siri`.
- A 501 answer for a command id has the text `Unknown command: <command id>`, for example
  `Unknown command: stop_send`.
- The log lines keep their texts.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `command-execution`: the style rule of the error texts, the text of a stopped device and the
  text of a 501 answer for a command id.
- `siri-voice`: the texts of a session that ends with an error.

## Impact

- Integration API messages: the error text in the `result` of `entity_command` and in the error
  event of a voice session.
- Apple TV protocols: none.
- No tvOS version dependency.
- Code: `src/entities/mod.rs`, `src/entities/media_player.rs` (tests), `src/errors.rs`,
  `src/device/mod.rs`, `src/device/actor/siri.rs` and their tests, `docs/ARCHITECTURE.md`,
  `CHANGELOG.md`.
- No work needed in ratv or in the UC Rust integration library (`ucr-integration`).
- No new dependencies.
