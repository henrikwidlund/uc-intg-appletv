# Tasks

Backfill: the code exists at `3ba1d3e`. The tasks record what was checked.
Group 3 depends on groups 1 and 2.

## 1. Command answer, lane and limits

- [x] 1.1 `src/driver/handlers.rs`, `src/errors.rs`, `src/entities/command/mod.rs`: parse in the handler, answer at acceptance, error codes, error texts in the log; verified by the tests in `src/driver/handlers.rs` and `src/errors.rs`
- [x] 1.2 `src/device/actor/run.rs`, `src/device/actor/mod.rs`: command lock, 10 s wait limit, cap of 8 waiting commands, send again after 200 ms, skip after a disconnect, log texts of a command that is not sent, refusal of unlisted shuffle and repeat; verified by the tests in `src/device/actor/run.rs`
- [x] 1.3 `src/device/commands.rs`: plan with the power and mute of the commands before, wake the Apple TV first, end an active seek; verified by its plan tests
- [x] 1.4 Covered by the remote-sim steps `remote_commands`, `simple_commands`, `unlisted`, `wake_command`, `unreachable` (they need a real Apple TV)

## 2. Remote entity

- [x] 2.1 `src/entities/remote.rs`: features, simple commands, 18 buttons, page `Main`, state, command names, limits, repeat 4 rule, hold parameter; verified by the tests in `src/entities/remote.rs`

## 3. Press-and-hold

- [x] 3.1 `src/configuration.rs`: `UC_PRESS_AND_HOLD` read once, `1` or `true` only; verified by `env_switch_is_on_for_1_and_true_only`
- [x] 3.2 `src/device/actor/run.rs`: hold kinds, release, `stop_send`, every exit through `end_hold`, lost ends with the wake rule for Back and Home, ends at the stop; verified by the hold tests in `src/device/actor/run.rs` and `src/driver/handlers.rs`
- [x] 3.3 Covered by the remote-sim steps `hold`, `hold_lost`, `key_up_standby`, `hold_pace` (they need a real Apple TV). The steps `hold` and `hold_lost` also need the driver started with `UC_PRESS_AND_HOLD=1`.

## 4. Records

- [x] 4.1 Copy the specs to `openspec/specs/<capability>/spec.md` and run `openspec validate --specs --strict`; it passes
- [x] 4.2 No new `CHANGELOG.md` entry: the behavior shipped before; the existing entries describe it.

## Workflow follow-up

- Archived on adoption day as part of the backfill (ADR 0001 point 6); no pull request implements it.
