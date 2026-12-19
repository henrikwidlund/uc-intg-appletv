# Tasks

Backfill: the code exists at `3ba1d3e`. The tasks record what was checked.

## 1. Update flow and reads

- [x] 1.1 `src/device/actor/mod.rs` (`emit`), `src/entities/mod.rs` (`change`), `src/device/actor/connect.rs` (first state wait): only changed groups are sent, in a row; verified by the unit tests in `src/device/state.rs` and `src/driver/link.rs` (`changes_reach_their_entity`)
- [x] 1.2 `src/device/actor/playing.rs`: reads again when a Remote starts to use the device or the Apple TV wakes, power reads, list polls, AirPlay scan, wake and Home Screen clear; verified by the 11 tests (0 property tests) in `playing.rs`
- [x] 1.3 Covered by the remote-sim steps `states`, `wake_flicker`, `wake_home`, `sleep_clear`, `home_playing`, `home_source`, `app_select` (they need a real Apple TV)

## 2. Records

- [x] 2.1 Copy the specs to `openspec/specs/<capability>/spec.md` and run `openspec validate --specs --strict`; it passes
- [x] 2.2 No new `CHANGELOG.md` entry: the behavior shipped before; the existing entries describe it.

## Workflow follow-up

- Archived on adoption day as part of the backfill (ADR 0001 point 6); no pull request implements it.
