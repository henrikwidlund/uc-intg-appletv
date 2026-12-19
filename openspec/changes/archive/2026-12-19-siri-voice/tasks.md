# Tasks

Backfill: the code exists at `3ba1d3e`. The tasks record what was checked.
Group 3 depends on groups 1 and 2.

## 1. Entity and Siri mode

- [x] 1.1 `src/entities/voice.rs`: entity with the Siri audio format and the state; verified by `off_without_siri_unavailable_without_connection` (state) and `entities_are_accepted` in `src/entities/mod.rs` (audio format)
- [x] 1.2 `src/config_store.rs`: `SiriMode` Auto and MRP only, Auto by default; verified by `siri_mode_ids` in `src/config_store.rs`

## 2. Session

- [x] 2.1 `src/driver/voice.rs`: format check, ready after the Siri start, audio queue without drops, drop guard, error map; verified by the tests in `src/driver/voice.rs`
- [x] 2.2 `src/device/actor/siri.rs`: connect, protocol check, one session, 15 s wait, 10 s audio timeout, replace and abort, error texts; verified by the tests in `src/device/actor/siri.rs`
- [x] 2.3 Covered by the remote-sim steps `siri_wake`, `siri_direct`, `siri_cases` (they need a real Apple TV). They are meant for the Siri mode Auto.

## 3. Records

- [x] 3.1 Copy the specs to `openspec/specs/<capability>/spec.md` and run `openspec validate --specs --strict`; it passes
- [x] 3.2 No new `CHANGELOG.md` entry: the behavior shipped before; the existing entries describe it.

## Workflow follow-up

- Archived on adoption day as part of the backfill (ADR 0001 point 6); no pull request implements it.
