# Design

## Context

Current State Analysis, measured at commit `3ba1d3e` (`main`). See proposal.md for the why.

Path of a command:

- The library parses the parameters and calls the handler of the entity in the lane of the
  device. `MediaPlayerHandler`, `RemoteHandler` and `SelectHandler` (`src/driver/handlers.rs:28`,
  `:72`, `:103`) map the command with `EntityCommand::parse` (`src/entities/command/mod.rs:33`)
  and send it to the device actor; `send_parsed` (`src/driver/handlers.rs:138`) awaits only the
  accept answer of the actor. `answer` (`:177`) turns `ServiceError::answers_ok` errors into OK
  and logs them; `error_level` (`:204`) logs refusals at info.
- `ServiceError` (`src/errors.rs:51`) has 6 variants. `is_refusal` (`:83`), `answers_ok`
  (`:103`), the map to `CommandError` (`:123`, `NotSupported` is 501) and the map from ratv
  errors (`:137`, `NotListed` gives `The app does not support shuffle` or `repeat`, `:146`).
- The actor checks and queues in `queue_command` (`src/device/actor/run.rs:81`):
  `refuse_unlisted` (`:495`, with `check_listed` in `src/device/commands.rs:307`),
  `refuse_full_queue` (`:515`, text `QUEUE_FULL` at `:54`), `connect_for_command` (`:528`),
  then `start_run` (`:545`). `start_run` ends long runs (`stop_runs`, `:108`), takes the command
  lock at once when connected and nothing waits (`:577`), else counts the command in
  `waiting_cmds` and waits for the connect (`connect_ended`,
  `src/device/actor/connect.rs:1169`) and the lock. `skip_reason` (`:630`) drops a command after
  a stop, a dropped hold, a disconnect or 10 s. `send_again` (`:649`) sends a command once more.
  `run_command` (`:1526`) plans with `Planner::plan` (`src/device/commands.rs:91`), sends the
  kept lost ends first, and runs the calls with `exec_run` (`:1411`).
- Bounds in `src/device/actor/mod.rs`: `DISCONNECT_WAIT` 2 s (`:61`), `COMMAND_MAX_WAIT` 10 s
  (`:64`), `MAX_WAITING_CMDS` 8 (`:68`), `SEND_AGAIN_DELAY` 200 ms (`:71`), `CONNECT_WAIT` 10 s
  (`:74`), `MRP_JOIN_WAIT` 500 ms (`:84`), and the text `PAIRING_INVALID` (`:90`). The actor
  dispatches `Command` and `Hold` at `:733` and `:736`; `disconnect_asked` (`:844`) ends a kept hold
  at `:862` and waits for a running command at `:869`.
- Remote entity (`src/entities/remote.rs`): limits `MAX_REPEAT` 20 (`:20`), `MAX_PRESSES` 200
  (`:24`), `MAX_DELAY` 5 s (`:26`), hold pauses 300 ms and 200 ms (`:28`, `:32`); 21 media
  player names (`:35`) and 21 `SimpleCommand` names (`src/entities/media_player.rs:32`);
  `entity` (`:71`), `state` (`:90`), 18 buttons (`:102`), page `Main` (`:128`), `is_long`
  (`:176`), `HoldKind::of` (`:200`), `parse_held` (`:254`), `parse` (`:275`), `send_sequence`
  (`:321`), `map_command` (`:348`), `limit_repeat` (`:360`), `with_hold` (`:371`). Names map
  through `media_player::named` (`src/entities/media_player.rs:527`); the library limits
  `repeat` to 100 and `delay` and `hold` to 10 s before the driver.
- Press-and-hold: `ENV_PRESS_AND_HOLD` (`src/configuration.rs:21`) read by `env_switch` (`:92`);
  the hold path is `hold_command` (`src/device/actor/run.rs:113`), `hold` (`:136`), `hold_key`
  (`:176`), `end_hold` (`:261`), `queue_seek_end` (`:308`). Lost ends: `LostEnds` (`:837`, the
  sent order at `:842`, the wake bits at `:900`), `WakeEnds` (`:946`), `take_lost_ends`
  (`:423`), `send_each_lost_end` (`:1134`), `send_lost_ends_at_stop` (`:1160`), `may_go_on`
  (`:1210`).
- Tests at `3ba1d3e`: 84 tests (0 property tests) in `src/device/actor/run.rs`,
  28 tests (3 property tests) in `src/entities/remote.rs`, 9 tests (0 property tests) in
  `src/driver/handlers.rs`, 11 tests (0 property tests) in `src/errors.rs`. remote-sim steps:
  `remote_commands`, `simple_commands`, `unlisted`, `wake_command`, and the opt-in steps `hold`,
  `hold_lost`, `unreachable`, `key_up_standby`, `hold_pace`.

## Goals / Non-Goals

**Goals:**

- Record the behavior of commands as it is, with every bound and error code.

**Non-Goals:**

- Media player commands, select options and `play_media` ids as such: they are in the
  capabilities `media-player` and `selects-and-sensors`. This change covers only how each
  command is answered and run.
- The connect and its retries (`device-connection`) and when a Remote wants a device
  (`remote-presence`).

## Decisions

### Answer at acceptance, run in the background

See ADR 0011. The actor answers in the same mailbox turn in which it queues the command, so the
handler returns within milliseconds. Each later error goes to the log only.

### One command lock per device

A `tokio::sync::Mutex` (`cmd_lock`, `src/device/actor/mod.rs:340`) orders the runs. A command
takes it at once only when no command waits, so the order stays. A long run holds it to its
end; `stop_runs` adds one to a `watch` counter (`stop`, `:346`) that ends the wait or the run of
each long run. The same lock lets a `Disconnect` wait for the running command (`99b6e63`) and lets
a seek end wait behind its begin.

### Lost ends as a bit set

The kept key ups and seek ends are a `u16` set (`LostEnds`) with a fixed send order. Each end
can be in it once; an extra key up or seek end does nothing on the device. This needs no
allocation and no bound check.

### Bounds

| Bound | Value | When exceeded |
|---|---|---|
| Wait of a command for the connect and the command before | 10 s | not sent; the log line has `waited too long` |
| Waiting commands per device | 8 | the next command gets 503; seek ends are never refused |
| Wait before a command is sent once more | 200 ms, once | after that, the failure is logged |
| Wait of a disconnect for a running command (capability `device-connection`) | 2 s | the connection closes |
| Wait of a command for the MRP join | 500 ms | the command runs without MRP |
| `repeat` | 20 (library: 100) | lowered |
| `delay` | 5 s (library: 10 s) | lowered |
| `hold` | 10 s (library) | lowered |
| Presses of a sequence | 200 | refused with code 400 |
| Hold keep-alive (library) | 300 ms | release |
| Waits of a send of lost ends | one request timeout of ratv | the ends after the first timeout are kept |
| Driver stop wait for the lost ends of all devices | 1 s | the driver ends; the ends are lost |

## Risks / Trade-offs

Failure Mode Analysis (connection and reconnect, actor and task lifecycle, shutdown):

- [The connection is lost while a key is held] → the key goes into the lost ends and is sent
  at the next connect or command.
- [A key up of Back or Home wakes an Apple TV that is asleep] → these two ends wait while the
  Apple TV is asleep or its power state is read.
- [A command waits behind a slow connect] → dropped after 10 s, so old presses do not run later.
- [A burst of presses] → at most 8 wait; more get 503.
- [A first call fails because the connection just closed] → sent once more after a new
  connect, only within 10 s and only while a Remote uses the device.
- [The Remote goes to standby during a command] → the running command is sent, waiting ones
  are dropped, the disconnect waits up to 2 s (capability `device-connection`).
- [The device actor stops with a held key] → the kept ends go out once in their own task; the
  driver stop waits up to 1 s.
- [Over MRP a key up is only queued] → after a silent loss, a key can stay down when Companion
  is not open. Known limit (capability `press-and-hold`); ratv sends keys over Companion when it
  is open.
- [An error after the answer] → only in the log; the Remote showed OK.

## Migration Plan

Nothing to migrate: the behavior exists at `3ba1d3e`. Verification target: the unit tests
listed above, and remote-sim against a real Apple TV with default features. The remote-sim steps
`hold` and `hold_lost` need the driver started with `UC_PRESS_AND_HOLD=1`.

## Open Questions

- The default of `UC_PRESS_AND_HOLD` changes when unfoldedcircle/remote-ui#127 is fixed. That
  needs a new ADR that supersedes ADR 0012.
