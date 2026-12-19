# Tasks

Backfill: the code exists at `3ba1d3e`. The tasks record what was checked.

## 1. Discovery

- [x] 1.1 Check the `device-discovery` requirements against `src/device/discovery.rs`, `Found` and `discover` in `src/setup/mod.rs` and the model filter of ratv; verify with the tests in `src/device/discovery.rs` and `add_shows_only_devices_that_are_not_configured`

## 2. Setup pages and actions

- [x] 2.1 Check the page, PIN, error, address-rule, menu and action requirements against `src/setup/mod.rs`, `src/setup/pages.rs`, `resources/driver.json` and `locales/en_US.json`; verify with the tests in `src/setup/tests.rs`
- [x] 2.2 Check the mark of a lost pairing against `src/driver/lost_pairing.rs` and `src/driver/link.rs`; verify with `attention_marks_only_a_lost_pairing` and `a_lost_pairing_is_marked_on_the_device_page`
- [x] 2.3 Covered by the remote-sim steps `setup_input`, `setup`, `abort_setup`, `configure` (they need a real Apple TV)

## 3. Backup and restore

- [x] 3.1 Check the `setup-backup-restore` requirements against `DeviceConfig` and the restore checks of the UC Rust integration library (`ucr-integration`); verify with `backup_page_has_the_devices`, `restore_page_restores_the_devices` and `a_first_setup_restores_a_backup`
- [x] 3.2 Covered by the remote-sim step `backup_restore` (it needs a real Apple TV)

## 4. Records

- [x] 4.1 Copy the specs to `openspec/specs/<capability>/spec.md` and run `openspec validate --specs --strict`; it passes
- [x] 4.2 No new `CHANGELOG.md` entry: the behavior shipped before; the existing entries describe it.

## Workflow follow-up

- Archived on adoption day as part of the backfill (ADR 0001 point 6); no pull request implements it.
