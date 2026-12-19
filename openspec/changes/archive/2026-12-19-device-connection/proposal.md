# Proposal

## Why

The driver controls each Apple TV over two protocols, Companion and MRP, from a Remote that is often
in standby and whose Wi-Fi needs time after it leaves standby. A user sees each connect and each
loss as entities that show as unavailable, or as a button that does not react. This change records
how the driver connects, connects again and shows the connection today, so that later changes have a
base.

## What Changes

Backfill of existing behavior, measured at `3ba1d3e`. No code changes.

- The connection status of each Apple TV and its transitions.
- The connect order: last endpoints, then a search by identifiers; Companion first, MRP joins
  after it.
- The reconnect rules: growing waits, a connect at once after a stable loss, after 3 timeouts and
  after a new configuration; fast tries while the network is not ready; a connect at once when a
  Remote asks during a failed connect.
- Missing protocols and their retries.
- Remote use to connect and disconnect, and the connection shown as entity availability.
- Entities that are unavailable from the start of a device actor until its first connect.

## Capabilities

### New Capabilities

- `device-connection`: the connection of the driver to one Apple TV, its status, connects,
  reconnects and missing protocols.
- `remote-presence`: when a Remote use connects or disconnects a device, and how the connection
  shows on the Remote.

### Modified Capabilities

None.

## Impact

- Integration API: `subscribe_events`, `unsubscribe_events`, `connect`, `disconnect`,
  `enter_standby` and `exit_standby` decide whether a Remote uses a device (handled by
  `ucr-integration`); `entity_change` carries the entity states and the `UNAVAILABLE` state.
- Apple TV protocols: Companion (connect, power state, attention events) and MRP (connect, now
  playing, volume) through ratv; ratv `connect_missing` for a missing protocol; mDNS for the
  search by identifiers.
- No new dependencies. No work in ratv or in `ucr-integration` is needed for this record. The
  driver uses `RetryPolicy` of `ucr-integration` for the reconnect waits.
- No behavior here depends on a tvOS version.
