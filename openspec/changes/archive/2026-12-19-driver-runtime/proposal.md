# Proposal

## Why

The driver runs on the Remote next to the Remote's own services, and the Remote starts and stops
it. A user notices a driver that does not start, that leaves a fast forward running on the Apple
TV at its stop, or that stops all Apple TVs because of one bug. This change records how the driver
starts, runs its devices, stops and handles a panic today.

## What Changes

Backfill of existing behavior, measured at `3ba1d3e`. No code changes.

- The start order, its log lines and the errors that end the start.
- The end with an error after an internal failure of the library.
- The settings of the driver (`UC_CLIENT_NAME`, `UC_PRESS_AND_HOLD`) and the folders from the
  library settings.
- One device actor and one link per Apple TV; devices added, changed and removed when the store
  changes.
- The stop at SIGINT or SIGTERM, with the end of held buttons and the 1 s wait.
- The panic rules: a device restarts at most 3 times in 10 minutes; a panic of the device manager
  or the cache file writer stops the driver.

## Capabilities

### New Capabilities

- `driver-runtime`: start, settings, the lifecycle of the device actors and links, stop and panics.

### Modified Capabilities

None.

## Impact

- Integration API: the WebSocket close code 1001 at the stop (sent by `ucr-integration`), and the
  `result` code 503 for a command to a device that stays unreachable.
- Apple TV protocols: none directly; the stop sends the ends of held buttons over Companion or MRP
  (see `press-and-hold`).
- No new dependencies. No work in ratv or in `ucr-integration` is needed for this record.
- No behavior here depends on a tvOS version.
