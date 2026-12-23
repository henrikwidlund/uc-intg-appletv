# Tasks

## 1. Start request from the restore

- [x] 1.1 In `src/setup/mod.rs`, implement `DeviceSetup::check_restore` for `AppleTvSetup`: one `ManagerHost::start_again` for each device of the backup, then accept the backup
- [x] 1.2 Test: add `a_restore_starts_a_device_without_an_actor` (`src/setup/tests.rs`), which fails without the change
- [x] 1.3 No remote-sim test: remote-sim cannot make a device actor panic

## 2. Records

Phase 2 depends on phase 1: it describes its behavior.

- [x] 2.1 Update the docs in `src/setup/mod.rs`, `src/panics.rs`, `src/driver/host.rs` and `docs/ARCHITECTURE.md`
- [x] 2.2 Add the `CHANGELOG.md` entry
- [x] 2.3 Write the `driver-runtime` delta (one ADDED requirement) and run `openspec validate --changes --strict`; the archive merges it into `openspec/specs/`
