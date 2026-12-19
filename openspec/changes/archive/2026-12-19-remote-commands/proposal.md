# Proposal

## Why

The commands of the Remote are what a user does with the driver many times a day: a d-pad key,
play and pause, a sequence in an activity, a held button. Their behavior (when the Remote gets
its answer, what waits, what is dropped, what a held key does) was only written in the code,
the README and the architecture notes. This change records it as specs, as part of the
OpenSpec backfill (ADR 0001), measured at `3ba1d3e`.

## What Changes

- Records how an entity command of the media player, the remote entity and the selects is
  checked, answered and run: the answer at acceptance, one lane per device, the 10 s wait
  limit, at most 8 waiting commands, the send again after 200 ms, the error codes, and the log
  texts of a command that is not sent or that fails.
- Records the remote entity: features, simple commands, physical buttons, UI page, state, the
  command names of `send_cmd`, and the limits of a run (repeat 20, delay 5 s, hold 10 s, 200
  presses, repeat 4 runs once).
- Records press-and-hold behind `UC_PRESS_AND_HOLD`: the hold kinds, `stop_send`, and the ends
  that are sent later after a lost connection.
- No code changes. This is a backfill of behavior that exists.

## Capabilities

### New Capabilities

- `command-execution`: how an entity command is answered, queued, run, sent again and refused.
- `remote-entity`: the remote entity, its buttons and page, and the rules of `send_cmd` and
  `send_cmd_sequence`.
- `press-and-hold`: held buttons of the remote entity and the ends of held keys and seeks.

### Modified Capabilities

None.

## Impact

- Integration API messages: `entity_command` and its `result` for the entity types
  `media_player`, `remote` and `select`; the remote commands `on`, `off`, `toggle`, `send_cmd`,
  `send_cmd_sequence` and `stop_send`, and the press-and-hold form of `send_cmd` and
  `stop_send` that the library turns into a hold and a release.
- Apple TV protocol messages, as ratv sends them: Companion button events and the wake and
  sleep requests; MRP `SendCommandMessage` and MRP button events. The command list in the MRP
  now playing state decides the refusal of shuffle and repeat.
- No behavior here depends on a tvOS version.
- No new dependencies. No work in ratv or `ucr-integration` is needed; press-and-hold uses the
  library feature that `649f583` (PR #34) adopted, and `AppleTv::key_down` of ratv.
- Code: `src/driver/handlers.rs`, `src/device/actor/run.rs`, `src/device/actor/mod.rs`,
  `src/errors.rs`, `src/entities/command/`, `src/entities/remote.rs`, `src/device/commands.rs`,
  `src/configuration.rs`.
