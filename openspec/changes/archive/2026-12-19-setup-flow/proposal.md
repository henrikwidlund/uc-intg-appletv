# Proposal

## Why

The setup is the first thing a Remote user sees, and the only way to pair, fix and remove an
Apple TV. Its pages, its address rule, its error texts and its backup rules were only in code,
in `docs/ARCHITECTURE.md` and in the README. This backfill records them as capabilities,
measured at `3ba1d3e`, so that later changes are checked against them.

## What Changes

- Records the existing behavior; no code changes.
- `device-discovery`: the mDNS search, the model filter, the search at an address, the stored
  address of a found Apple TV, the key of a found configured Apple TV, and the search for a
  configured Apple TV.
- `setup-flow`: the normal and the advanced setup, the pairing with its progress page, time
  limit and PIN check, the device and options pages, the one rule for an entered address, the
  own actions `Configure a device` and `Pair a device again`, the mark of a device that must be
  paired again, the replacement in a first setup and a reset, the merge of found values, the
  error kinds and texts, and the abort.
- `setup-backup-restore`: the backup text, the checks of a restore, the refusal of old
  backups, and the rule that the backup is never logged.

## Capabilities

### New Capabilities

- `device-discovery`: finding Apple TVs on the network for the setup and for a configured device.
- `setup-flow`: the setup pages, the pairing and the setup actions of the driver.
- `setup-backup-restore`: the backup and the restore of the configured devices.

### Modified Capabilities

None.

## Impact

- Integration API messages: `setup_driver`, `driver_setup_change` (setup pages and the result
  with its error kind: `AUTHORIZATION_ERROR`, `TIMEOUT`, `CONNECTION_REFUSED`, `NOT_FOUND`,
  `OTHER`), `set_driver_user_data`, `abort_driver_setup`; the setup data schema in
  `driver.json`.
- Apple TV protocols: mDNS (DNS-SD) for the AirPlay, Companion and MRP services; HAP pair-setup
  over Companion, or over the AirPlay port when there is no Companion, through ratv.
- No behavior here depends on a tvOS version.
- Library: the `DeviceSetupFlow` of the UC Rust integration library (`ucr-integration`, pinned
  at `a27ce7a`) shows the common pages, runs one setup at a time, aborts, and stores the devices
  (see ADR 0009). No work needed in ratv or the library.
- No new dependencies.
