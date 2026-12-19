# Proposal

## Why

What the Remote shows of an Apple TV is the product: the item, the app, the lists. The Remote runs
on a battery and shares its memory with the UI, so the driver must not poll the Apple TV for what
plays. And tvOS keeps an old paused item in now playing after a wake to the Home Screen. This change
records how the state of each Apple TV reaches the Remote today.

## What Changes

Backfill of existing behavior, measured at `3ba1d3e`. No code changes.

- Changes come from the Apple TV as they happen; only changed attributes are sent.
- The state is read again when a Remote starts to use a connected device and when the Apple TV
  wakes.
- The power state at each Companion connect; the apps and accounts at the connect and every 5
  minutes; the AirPlay scan only when the list is old.
- The attributes, select options and sensor values stay through a lost connection.
- An old paused item is cleared at the wake of the Apple TV and on the Home Screen.

## Capabilities

### New Capabilities

- `device-state-sync`: the flow of the state of an Apple TV to the Remote, the reads when a Remote
  starts to use the device or the Apple TV wakes, and the list reads.

### Modified Capabilities

None.

## Impact

- Integration API: `entity_change` events; the library keeps the attributes of each entity and the
  changes for a Remote in standby.
- Apple TV protocols: MRP now playing and volume updates; Companion attention (power) events,
  screen change events and media control flags, the power state request, the app list and the
  account list; ratv `refresh` for a new read of now playing and the flags; mDNS for the AirPlay
  scan.
- No new dependencies. No work in ratv or in `ucr-integration` is needed for this record.
- No behavior here depends on a tvOS version.
