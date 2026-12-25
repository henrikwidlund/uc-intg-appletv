# Proposal

## Why

A button press that wakes the Remote can be lost. The driver on the Remote is suspended with it.
When it goes on, it reads `enter_standby`, `exit_standby` and the command of the press at once.
The press reaches the device actor before the standby does, and the standby then stops it: a
`send_cmd` with `repeat`, or a held button with `UC_PRESS_AND_HOLD`, sends nothing. The user has
to press again.

The remote-sim step `suspended_wake` showed this on 2026-12-25 against a real Apple TV: the log
has `not used by an awake Remote, disconnecting`, `connect asked: reading the state again` and
then `send_cmd not sent: stopped`. The change `sdk-bump-ae9b67e` named this case as accepted until
a device shows it (ADR 0019). Now a device run shows it. The cut exists only in code that is not
released yet: before `sdk-bump-ae9b67e`, the driver missed such a standby, and the press ran.

## What Changes

- When the link finds a standby of the last Remote together with its end, it sends one message
  to the actor that says so, in place of `Disconnect` and then `Connect`.
- The actor then ends only what began to send before: a long remote run that sends, and a kept
  hold whose run started. A command, a long run or a hold begin that waits is kept and sent, so
  the press that woke the Remote runs.
- The actor does not close the connection and does not stop a running connect for it. It reads
  the state again when connected, as `Connect` does.
- A standby that the link sees before its end works as today: `Disconnect`, and later `Connect`.
- tools/remote-sim: `suspended_wake` and `siri_suspended` look for the new log line of the link.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `command-execution`: a standby that the driver finds together with its end keeps the commands
  that wait and ends only the runs that began to send.
- `remote-presence`: the requirement for a standby found together with its end (added by the open
  change `sdk-bump-ae9b67e`) keeps the commands that wait and does not close or stop a connect.
- `press-and-hold`: "Every exit ends a kept hold" points to the rule for a standby found together
  with its end.
- `device-connection` and the `remote-presence` requirement "A device that no Remote uses is
  disconnected": a pointer to the rule for a standby found together with its end.

## Impact

- Integration API messages: `enter_standby`, `exit_standby` and `entity_command` (`send_cmd`,
  `send_cmd_sequence`, the press-and-hold commands of the remote entity and the media player).
  No new message, no change on the wire.
- Apple TV protocols: none change. Companion and MRP calls of a run are the same.
- No tvOS version dependency.
- Code: `src/driver/link.rs`, `src/device/mod.rs` (a new `DeviceMsg` variant),
  `src/device/actor/mod.rs`, `src/device/actor/run.rs`, `src/device/actor/holds.rs`,
  `src/entities/remote.rs` (a doc), their tests, and tests in `src/device/actor/siri.rs` and
  `src/device/actor/tests.rs` or `connect.rs`; `tools/remote-sim/src/checks.rs` and
  `tools/remote-sim/README.md`.
- Docs: `docs/ARCHITECTURE.md`. `CHANGELOG.md` only if a release with `sdk-bump-ae9b67e` comes out
  first (tasks.md, 3.4).
- Library: no library work needed. The library gives no order between a release and a command
  (`Wanted::released`, `Wanted::woken`). The driver does not ask for one now; it asks only if a
  device shows a problem with the commands that wait from before the standby (design.md,
  Decision 4). No ratv change. No new dependencies.
