# Tasks

## 1. Start request from the setup to the device manager

- [x] 1.1 Add `src/driver/host.rs`: `HostRequest::StartAgain`, `ManagerHost::start_again`, `HostRequests` and `host()`; rename the test handle of the manager to `Reader` and `Reads`
- [x] 1.2 In `src/driver/manager.rs`, serve the requests in `Manager::serve`, add `Manager::start_again` and use it in `Manager::updated`; `Manager::spawn` takes the requests
- [x] 1.3 In `src/setup/mod.rs`, give `AppleTvSetup` the host and send the request in `to_store` (pair, pair again, configure a device) and in `apply_settings`; wire the host in `src/main.rs`
- [x] 1.4 Tests: add `a_start_request_starts_a_device_without_an_actor`, which fails without the change, `a_start_request_for_a_running_device_does_nothing` and `a_start_request_and_a_store_change_start_the_device_once` (`src/driver/manager.rs`); `configure_with_the_same_values_starts_a_device_without_an_actor`, `pairing_again_starts_a_device_without_an_actor_once` and `a_first_setup_starts_a_device_without_an_actor_at_each_step` (`src/setup/tests.rs`); `a_start_request_has_the_key` and `the_requests_end_without_a_host` (`src/driver/host.rs`)
- [x] 1.5 No remote-sim test: remote-sim cannot make a device actor panic, and the unit tests drive the setup pages as a Remote against fake actors

## 2. Records

Phase 2 depends on phase 1: it describes its behavior. It shares `src/driver/manager.rs` with
phase 1: run it after phase 1.

- [x] 2.1 Update the log text and the docs in `src/driver/manager.rs` and `src/panics.rs`, and `docs/ARCHITECTURE.md`
- [x] 2.2 Add the `CHANGELOG.md` entry
- [x] 2.3 Write the `driver-runtime` delta (one MODIFIED and two ADDED requirements) and run `openspec validate --changes --strict`; the archive merges it into `openspec/specs/`
