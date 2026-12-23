# Design

## Context

Current State Analysis, measured at commit `3e35316` (`main`). See proposal.md - Why for the
motivation.

- `src/driver/host.rs:48`: `ManagerHost::start_again(key)` asks the device manager to start a
  device without an actor. A device with an actor and a key that is not configured ignore it.
- `src/setup/mod.rs:740`: `to_store` sends the request for a pairing, a pairing again and
  "Configure a device". `apply_settings` (`:855`) sends it for the settings page.
- The restore page is a library page. The library calls `DeviceSetup::check_restore` with the
  devices of the backup before it replaces the configured devices, and only when the backup
  differs from them. `AppleTvSetup` does not implement it: 0 start requests come from a
  restore.
- `src/driver/manager.rs:594`: a store change starts a device without an actor only when its
  configuration changed.
- The archived change `2026-12-22-setup-starts-a-given-up-device` named the restore as a
  non-goal. This change removes that limit.

## Goals / Non-Goals

**Goals:**

- A restore that the library hands to the driver starts each given-up device of the backup.

**Non-Goals:**

- A start by a restore of a backup that is equal to the configured devices. The library ends
  that restore without a call to the driver.
- A check of the backup in `check_restore`. The device checks run when the library reads the
  list.
- A change of the restart limit or of the given-up state (ADR 0008).

## Decisions

- **`AppleTvSetup::check_restore` sends one start request for each device of the backup** and
  accepts the backup. Alternative: send the request only for devices that the backup does not
  change. Rejected: the setup does not know which devices have an actor, and the manager
  already ignores a request for a device with an actor or for a new key.
- **The order of the request and the store change does not matter**, as for the other setups:
  `Manager::start_again` starts only a device without an actor, and a store change for a
  device with an actor sends it the new configuration.
- **The request is sent before the library replaces the devices.** The library replaces them
  right after `check_restore` returns OK, in the same step. The requests are sent when the
  library calls `check_restore`, also when the setup is aborted right after: a given-up device
  then starts with its stored configuration, and the restore is not applied.
- No new ADR: ADR 0008 keeps its limit and its given-up state, see adr.md.

## Risks / Trade-offs

Failure Mode Analysis for the actor and task lifecycle:

- [The request and the store change both start the device: two actors] → `start_again` starts
  only a device without a run. Test `a_restore_starts_a_device_without_an_actor` checks one
  start for each device.
- [The request starts the device with the configuration from before the restore] → The store
  change follows and sends `UpdateConfig`, as for each running device.
- [A request for a device that the restore adds] → Ignored: the manager does not have the key
  yet. The store change adds and starts the device.
- [A request for a device that runs] → Ignored by `start_again`.
- [A device that the restore removes] → It gets no request. The store change removes it.
- [The request queue grows] → See the bounds below.

## Migration Plan

- Bounds: one restore sends one request for each device of the backup, each a device key. The
  library runs one setup at a time. No timeout and no retry: a request is not answered.
- Verification: unit test `a_restore_starts_a_device_without_an_actor` (`src/setup/tests.rs`),
  default features. No remote-sim test: remote-sim cannot make a device actor panic.
- Nothing to migrate. A rollback reverts the commit.

## Open Questions

None.
