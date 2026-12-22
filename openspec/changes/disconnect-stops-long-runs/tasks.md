# Tasks

## 1. End long runs at a requested disconnect

- [x] 1.1 Call `stop_runs` at the start of `disconnect_asked` (`src/device/actor/mod.rs`); update the docs of `stop_runs`, `stopped` and `end_hold` (`src/device/actor/run.rs`), `HoldBook::end` (`src/device/actor/holds.rs`) and `DeviceMsg::Disconnect` (`src/device/mod.rs`)
- [x] 1.2 Tests in `src/device/actor/run.rs`: add `disconnect_ends_a_long_run_and_waits_for_a_single_command`, `connect_in_the_disconnect_wait_does_not_bring_back_a_long_run`, `disconnect_without_a_connection_ends_a_run_that_waits_to_be_sent_again` and `close_does_not_end_a_long_run_that_waits_to_be_sent_again`
- [x] 1.3 No remote-sim test: no sim check goes to standby during a long run

## 2. Records

Phase 2 depends on phase 1: it describes its behavior. No shared files.

- [x] 2.1 Update `docs/ARCHITECTURE.md` and `README.md`
- [x] 2.2 Add the `CHANGELOG.md` entry
- [x] 2.3 Write the `command-execution` deltas (one ADDED, two MODIFIED) and the `device-connection` delta (one MODIFIED) and run `openspec validate --changes --strict`; the archive merges them into `openspec/specs/`
