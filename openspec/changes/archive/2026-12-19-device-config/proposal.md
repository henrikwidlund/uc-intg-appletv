# Proposal

## Why

The configured Apple TVs and their pairing keys are the one thing a user cannot get back
without a new setup. Their rules (what makes the file unreadable, what is replaced, which
found values are stored and when) were only in code and in the architecture document. This
backfill records them as the `device-store` capability, measured at `3ba1d3e`, so that later
changes are checked against them.

## What Changes

- Records the existing behavior; no code changes.
- `config.json`: the device list, its location, its lenient read, the moved-aside file and how
  many of those are kept.
- The cache file of each device in the data folder: the lists it holds and shows at the start,
  its background writer and the move of old cache files at start.
- The values that a device finds on the network (name, identifiers, address): stored only
  where the stored value did not change meanwhile, and never over an address that the user
  entered.
- The check of a device before it is stored, and the reason that its warning gives.

## Capabilities

### New Capabilities

- `device-store`: the stored devices, their cache files, and how found values reach the store.

### Modified Capabilities

None.

## Impact

- Integration API: none directly. The stored devices decide the devices and entities that the
  driver offers (see `entity-model`) and the setup pages (see `setup-flow`).
- Apple TV protocols: the found values come from mDNS (AirPlay, Companion and MRP services);
  see `device-discovery` and `device-connection`.
- No behavior here depends on a tvOS version.
- Library: the `DeviceStore` and `ConfigStore` of the UC Rust integration library
  (`ucr-integration`, pinned at `a27ce7a`) keep the list, write the files atomically and with
  owner-only rights, and skip a second device with the same key. No work needed in ratv or the
  library.
- No new dependencies.
