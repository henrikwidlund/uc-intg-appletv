# Tasks

Backfill: the code exists at `3ba1d3e`. The tasks record what was checked.

## 1. config.json

- [x] 1.1 Check the requirements on the file, the key, the lenient read, unknown fields, the moved file and the duplicate key against `src/config_store.rs` and the store of the UC Rust integration library (`ucr-integration`); verify with the unit tests in `src/config_store.rs`
- [x] 1.2 Check the remote-sim log text `The file was moved to` against `open_devices`; verify with the source check of remote-sim
- [x] 1.3 Covered by the remote-sim steps `config_file`, `broken_config` (they need a real Apple TV)

## 2. Cache files and found values

- [x] 2.1 Check the cache requirements (lists, load at start, location, writer, flush at stop, move at start, delete on remove) against `src/config_store.rs`, `src/main.rs`, `src/device/actor/mod.rs` and `src/driver/manager.rs`; verify with the store tests in `src/driver/manager.rs`
- [x] 2.2 Check the found-value and entered-address requirements against `Learned`, `keep_learned` and `Manager::config_changed`; verify with the manager tests `found_values_*`, `a_setup_write_keeps_the_found_values` and `a_found_address_stays_in_memory_with_a_manual_address`
- [x] 2.3 Check the requirement on the check of a device against `DeviceConfig::check` and `checked` in `src/setup/mod.rs`; verify with `found_values_that_fail_the_check_are_dropped` in `src/driver/manager.rs` and `search_and_store_errors_have_kind_and_text` in `src/setup/tests.rs`

## 3. Records

- [x] 3.1 Copy the specs to `openspec/specs/<capability>/spec.md` and run `openspec validate --specs --strict`; it passes
- [x] 3.2 No new `CHANGELOG.md` entry: the behavior shipped before; the existing entries describe it.

## Workflow follow-up

- Archived on adoption day as part of the backfill (ADR 0001 point 6); no pull request implements it.
