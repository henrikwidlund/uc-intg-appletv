# Tasks

Backfill: the code exists at `3ba1d3e`. The tasks record what was checked.

## 1. Connection of the actor

- [x] 1.1 `src/device/actor/connect.rs`, `src/device/actor/mod.rs`, `src/device/mod.rs`: status, connect order, Companion first and MRP join, reconnect waits, connect at once, network-not-ready window, pairing error, missing protocols; verified by the 30 tests (0 property tests) in `connect.rs` and the disconnect wait tests in `src/device/actor/tests.rs`
- [x] 1.2 Covered by the remote-sim steps `quick_wake`, `unreachable`, `atv_restart` (they need a real Apple TV)

## 2. Link to the library

- [x] 2.1 `src/driver/link.rs`: Remote use to `Connect` and `Disconnect`, the status table, the hold of `Connected`; verified by the 12 tests (0 property tests) in `link.rs`
- [x] 2.2 Covered by the remote-sim steps `standby`, `remote_wake`, `wake_flicker`, `unsubscribe_all` (they need a real Apple TV)
- [x] 2.3 `src/device/actor/mod.rs`, `src/panics.rs`: a new actor sends its empty state at its start, so the entities are `UNAVAILABLE` until its first connect

## 3. Records

- [x] 3.1 Copy the specs to `openspec/specs/<capability>/spec.md` and run `openspec validate --specs --strict`; it passes
- [x] 3.2 No new `CHANGELOG.md` entry: the behavior shipped before; the existing entries describe it.

## Workflow follow-up

- Archived on adoption day as part of the backfill (ADR 0001 point 6); no pull request implements it.
