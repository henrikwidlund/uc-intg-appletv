# Proposal

## Why

A device that panics too often is given up: it has no actor and stays unreachable until a setup
of the device finishes or the driver restarts. A restore of a backup is a setup too, but it
starts a given-up device only when the backup changes that device. A user who restores a backup
that changes another Apple TV, or adds one, still has the given-up Apple TV unreachable. The
Denon driver starts each restored device; the two drivers should act the same.

## What Changes

- A restore of a backup that differs from the configured devices starts each device of the
  backup that was given up, also when the backup does not change that device.
- A restore starts a given-up device once.
- A restore of a backup that is equal to the configured devices is not covered: the library
  finishes it without a call to the driver, so it starts nothing.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `driver-runtime`: one new requirement: a restore starts a given-up device without a change.

## Impact

- Integration API messages: the setup messages `setup_driver`, `set_driver_user_data` and
  `driver_setup_change`, which the library handles. No message changes.
- Apple TV protocols: none.
- No tvOS version dependency.
- Code: `src/setup/mod.rs`, `src/setup/tests.rs`, docs in `src/panics.rs`, `src/driver/host.rs`
  and `docs/ARCHITECTURE.md`.
- No work needed in ratv or in the UC Rust integration library (`ucr-integration`).
- No new dependencies.
