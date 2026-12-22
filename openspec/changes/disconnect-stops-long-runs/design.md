# Design

## Context

Current State Analysis, measured at commit `3b33e02` (`main`). See proposal.md - Why for the
motivation.

- `src/device/actor/run.rs:105`: `stop_runs` adds one to the stop counter. A long remote run
  (`RemoteRun::is_long`) reads the counter when it is queued (`start_run`, `:527-531`) and ends
  at the next change (`until_stopped`, `:990`). A single command has no epoch and is never ended.
- `src/device/actor/mod.rs:805`: `disconnect_asked` calls `end_hold(HoldExit::Disconnect)`, which
  stops runs only when a repeat hold or a key hold is kept. Then it waits up to `DISCONNECT_WAIT`
  (2 s) for the command lock and closes.
- A long run that runs keeps the command lock and a clone of the handle. After the 2 s the actor
  drops its handle, but the clone keeps the connection open, and the run goes on to its end.
- `src/device/actor/mod.rs:532`: `close` stops no run. A run of which nothing was sent waits for
  the reconnect and is sent once more (`send_again`, `run.rs:613`).

## Goals / Non-Goals

**Goals:**

- No long remote run sends anything after a Remote asked to disconnect the device.

**Non-Goals:**

- A lost connection: `close` still stops no run, so the send once more stays as it is.
- The wait for a single command at a disconnect, and the rule for commands that wait (they are
  not sent).

## Decisions

- **`disconnect_asked` calls `stop_runs` once, at its start**, before the status check, so both
  paths have it: the close at once when no connection is open, and the wait for the command lock
  when one is open. The stop also ends the repeat or the held key of the run of a kept hold, as
  a new command does; `HoldBook::end` then gives `stop_run: false`, and the end of a seek hold
  is still queued, because it has no epoch. The stop is not undone: a connect during the wait
  keeps the connection, and the run stays ended. Alternative: stop in `close`. Rejected: a lost
  connection would end a run that must be sent once more (capability `command-execution`).
- **A run that waits to be sent again is ended too.** It holds the command lock, and a connect
  right after the disconnect would send it. The stop frees the lock.
- No new ADR: item 5 of ADR 0011 (a long run must not block the device) and ADR 0007 (the
  connection closes when no Remote uses the device) cover it.

## Risks / Trade-offs

Failure Mode Analysis (actor lifecycle, connection close):

- [A long run is in a call when the stop comes] → The call future is dropped. ratv releases a
  held key when the run is dropped. The device state after a partial run is not known, as after
  a stop by a new command; the log has `[<name>] <command> stopped`.
- [The stop comes between "got the lock" and the first send] → The run checks its epoch before
  it starts (`skip_reason`) and sends nothing.
- [A single command runs at the disconnect] → It has no epoch, so the stop does not end it. The
  disconnect waits up to 2 s for it, as today.
- [A kept repeat hold or key hold] → The stop ends the repeat, or lets the run send the key up.
  The run keeps the command lock until then, so the key up is sent before the close. A seek end
  that waits has no epoch and is still sent before the close.
- [A `send_cmd` with a hold time (`Call::Hold`) is in the hold when the stop comes] → The driver
  drops the future of `AppleTv::hold` of ratv (`exec_run`, `until_stopped`) and sends no key up
  itself. The run frees the command lock, and the close follows at once. Library behavior, as
  reported by the ratv maintainers and not read for this change: the drop of a `KeyHold` with
  the key down queues the key up at once and keeps the connection open until it is written, also
  when the last `AppleTv` handle is dropped right after; ratv has 1 s to write and close. The
  key up does not arrive when the Apple TV does not read in that time or the connection is
  already lost. No fallback in the driver: the lost ends hold only the key of a press-and-hold
  key hold (`run_end`), not the key of a `Call::Hold`. A stop by a new command has the same
  limit. See Open Questions.
- [A user starts a long sequence and puts the Remote down] → The sequence ends when the Remote
  goes to standby. This is the wanted behavior; the log line says that the run stopped.

Bounds: none new. The disconnect wait stays at most 2 s (`DISCONNECT_WAIT`).

## Migration Plan

- Verification: unit tests in `src/device/actor/run.rs`, default features:
  `disconnect_ends_a_long_run_and_waits_for_a_single_command` (fails without the change: the
  sequence keeps the lock), `connect_in_the_disconnect_wait_does_not_bring_back_a_long_run`,
  `disconnect_without_a_connection_ends_a_run_that_waits_to_be_sent_again`,
  `close_does_not_end_a_long_run_that_waits_to_be_sent_again`, and
  `disconnect_stops_the_repeat_or_key_of_a_hold`. No remote-sim test: the sim has no check that
  goes to standby during a long run; the unit tests drive the actor with the same messages.
- Nothing to migrate. A rollback reverts the commit.

## Open Questions

- The key up of a `send_cmd` hold that a disconnect stops, with the close right after it, was not
  run on a real Apple TV. ratv tests it against its fake devices (for example
  `button_hold_keeps_connection`). Whether `AppleTv::hold` keeps a `KeyHold` inside was not read
  for this change. A device test can show it: a `send_cmd` with a hold, then standby.
