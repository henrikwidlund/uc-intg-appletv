# Proposal

## Why

A device that panics too often is given up: it has no actor and stays unreachable. The log says
that a setup brings it back. But a setup that stores the same values changes nothing in the
store, so the driver does not start the device. A user who runs "Configure a device" and saves
the page as it is, to bring the Apple TV back, gets nothing. Only a changed option or a driver
restart helps.

## What Changes

- A finished setup of a device starts it again when it was given up, also when the setup stores
  the same values. This covers a pairing, "Pair a device again" and "Configure a device".
- A setup starts a given-up device once, with the configuration that the setup stored.
- A setup of a device that runs starts nothing.
- A setup that is aborted on the options page after a pairing, or that fails when the device is
  stored, can also have started a given-up device, with the configuration from before.
- The error line of a given-up device ends with
  `the device stays unreachable until a setup of the device finishes or the driver restarts`.
- A restore of a backup is not covered: it starts a given-up device only when the backup changes
  that device.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `driver-runtime`: the log text of the requirement "A device that panics too often stays
  unreachable" changes. Two new requirements: a finished setup starts a given-up device also
  without a change, and a setup starts a given-up device once.

## Impact

- Integration API messages: the setup messages `setup_driver`, `set_driver_user_data` and
  `driver_setup_change`, which the library handles. No message changes.
- Apple TV protocols: none.
- No tvOS version dependency.
- Code: `src/driver/host.rs` (new), `src/driver/manager.rs`, `src/setup/mod.rs`, `src/main.rs`,
  `src/panics.rs`, their tests, `docs/ARCHITECTURE.md`.
- No work needed in ratv or in the UC Rust integration library (`ucr-integration`).
- No new dependencies.
