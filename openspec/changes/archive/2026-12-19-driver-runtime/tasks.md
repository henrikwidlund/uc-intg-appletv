# Tasks

Backfill: the code exists at `3ba1d3e`. The tasks record what was checked.

## 1. Start, settings and stop

- [x] 1.1 `src/main.rs`, `src/startup.rs`, `src/configuration.rs`: start order, log lines, start errors, `UC_CLIENT_NAME`, `UC_PRESS_AND_HOLD`, folders, stop; verified by the 4 tests (0 property tests) in `configuration.rs` and the stop tests in `src/driver/manager.rs` (`the_driver_stop_stops_each_actor`, `the_wait_for_the_actors_is_bounded`)
- [x] 1.2 Covered by the remote-sim step `driver_restart` (it needs a real Apple TV)

## 2. Device lifecycle and panics

- [x] 2.1 `src/driver/manager.rs`, `src/panics.rs`, `src/device/actor/ctx.rs`: one actor and link per device, store changes, restarts after a panic, abort of shared tasks; verified by the 32 tests (0 property tests) in `manager.rs`, the 7 tests (0 property tests) in `panics.rs` and the 18 tests (1 property test) in `ctx.rs`
- [x] 2.2 No remote-sim step covers store changes or panics; the unit tests cover them

## 3. Records

- [x] 3.1 Copy the specs to `openspec/specs/<capability>/spec.md` and run `openspec validate --specs --strict`; it passes
- [x] 3.2 No new `CHANGELOG.md` entry: the behavior shipped before; the existing entries describe it.

## Workflow follow-up

- Archived on adoption day as part of the backfill (ADR 0001 point 6); no pull request implements it.
