# Proposal

## Why

The Integration API has command ids that the Apple TV has no command for, for example `digit_1`,
the color keys, `info` and `record`. The driver answers them with code 501. The Remote shows each
answer that is not OK as an error that the user must close. The user can do nothing about this
error: the Apple TV has no such command. The Denon AVR driver of the same maintainer uses the same
rule: such a command answers OK and is logged.

## What Changes

- A known command id of the Integration API that the Apple TV has no command for is answered with
  code 200 and is not run: `digit_0` to `digit_9`, the color keys, `info`, `record`,
  `my_recordings`, `live`, `eject`, `open_close`, `settings` and `clear_playlist`. This holds for
  the media player, for a name in `send_cmd` and `send_cmd_sequence` of the remote entity, and for a
  select command that the driver does not know. A repeat mode that the driver does not know gets the
  same answer, and so does the name `stop_send` in `send_cmd` and `send_cmd_sequence`.
- The driver logs the debug line
  `<command> for <entity_id> ignored: The Apple TV has no command for <command id>` for it.
- A `send_cmd_sequence` with such a name is not run at all. An unknown name at any place in the
  sequence still gives 501.
- These answers stay 501: a simple command or a name in `send_cmd` that the driver does not know,
  the command `stop_send` of the remote entity while press-and-hold is off, and shuffle or repeat
  that the app does not list. The 400 answers stay.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `command-execution`: a command id without an Apple TV command is answered with code 200 and
  logged at debug level.
- `media-player`: the media player commands without an Apple TV command are answered with code 200.
- `remote-entity`: such a name in `send_cmd` or `send_cmd_sequence`, and the name `stop_send`, is
  answered with code 200.

## Impact

- Integration API messages: the `result` of `entity_command`, for the media player, the remote and
  the select entities.
- Apple TV protocols: none. The command sends nothing.
- No tvOS version dependency.
- Code: `src/entities/mod.rs`, `src/entities/media_player.rs`, `src/entities/remote.rs`,
  `src/entities/select.rs`, `src/driver/handlers.rs` and their tests, `docs/ARCHITECTURE.md`,
  `CHANGELOG.md`, new ADR 0028.
- No work needed in ratv or in the UC Rust integration library (`ucr-integration`).
- No new dependencies.
