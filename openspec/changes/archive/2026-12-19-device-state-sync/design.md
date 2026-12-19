# Design

## Context

This is a backfill: the design describes the code as it is. See proposal.md for the scope.

Current State Analysis, measured at commit `3ba1d3e` (`main`):

- ratv reports changes on watch channels (now playing, volume) and a Companion event stream. The
  actor subscribes to them in `on_connected` (`src/device/actor/connect.rs:259-373`) and handles
  them in `watch_changed` and `companion_event` (`src/device/actor/mod.rs:774`, `:786`).
- `Snapshot` copies only changed fields and returns `Dirty` groups (`src/device/state.rs:218`,
  `:29`). `emit` builds the change of each entity that the groups touch with `entities::change` and
  sends them in a row (`src/device/actor/mod.rs:488-512`, `src/entities/mod.rs:128`). The link
  applies them to the library (`src/driver/link.rs:228`), which keeps the last attributes.
- The first state wait: `FIRST_STATE_WAIT` = 1 s (`src/device/actor/connect.rs:35`),
  `first_state_wait` and `np_known` (`src/device/actor/connect.rs:378`, `:417`).
- Reads again: `refresh` (`src/device/actor/playing.rs:213`) from `connect_asked`
  (`src/device/actor/mod.rs:833`) and from `set_attention` at a wake
  (`src/device/actor/playing.rs:167-208`); a timeout goes to `command_timed_out` in
  `refresh_done` (`src/device/actor/playing.rs:230`).
- Power: `read_power` and `query_power` with `NOT_READY_RETRY` = 2, 5, 10 s
  (`src/device/actor/playing.rs:141`, `:91`, `:23`).
- Lists: `POLL_INTERVAL` = 300 s and `POLL_MARGIN` = 30 s (`src/device/actor/playing.rs:18`,
  `:20`); `poll`, `poll_companion`, `scan_outputs`, `poll_due` (`src/device/actor/playing.rs:547`,
  `:553`, `:615`, `:684`). The AirPlay scan takes `SCAN_TIMEOUT` = 3 s
  (`src/device/discovery.rs:14`, `:175`).
- A lost connection: `Snapshot::disconnected` keeps all values but the connection and Siri
  (`src/device/state.rs:863`); the media player change keeps the media attributes while
  disconnected (`src/entities/media_player.rs:200-202`).
- Home Screen and wake clear: `HomeClear`, `SCREEN_SETTLE` = 1.5 s, `HOME_GRACE` = 1 s,
  `screen_changed`, `clear_for_home`, `check_no_player`, `leave_home`
  (`src/device/actor/playing.rs:39`, `:29`, `:31`, `:368`, `:407`, `:422`, `:456`).
- Tests: 11 tests (0 property tests) in `src/device/actor/playing.rs`, 41 tests (1 property test)
  in `src/device/state.rs`.

## Goals / Non-Goals

**Goals:**

- Record when the driver reads from the Apple TV and when it sends to the Remote.

**Non-Goals:**

- The values of the attributes and their formats (see `media-player`, `selects-and-sensors`,
  `media-position`).
- Artwork (see `media-artwork`).
- The cache file and its writes (see `device-store`); the data folder (see `driver-runtime`).

## Decisions

### Push, not poll, for what plays

The Apple TV sends now playing over MRP and the power and screen state over Companion. A poll would
cost battery and network on the Remote and would still be late. The lists change rarely, so they
are read every 5 minutes. Alternative considered: a now playing poll every 10 s, as the built-in
integration does (rejected for the reasons above).

### Read again for a new Remote or when the Apple TV wakes

An open connection can miss changes while the Remote is in standby, and tvOS sends no media control
flags when the Apple TV wakes. So the driver reads the state again at these two moments only.

### Clear the old paused item

The driver otherwise shows what the Apple TV reports (ADR 0016). It hides an item in two places:
the wake clear and the Home Screen clear. tvOS keeps the paused item of the app that owns now
playing after a wake to the Home Screen, and the Remote would show it as if it were on screen.

## Risks / Trade-offs

Failure Mode Analysis (Remote standby, Apple TV sleep and wake, files in the data folder):

- [Empty channel values right after a connect] → not used for 1 s, or until the Apple TV sends.
- [The Apple TV is not ready after its wake] → the power and list reads are tried again after 2, 5
  and 10 s.
- [The same paused item comes again after the wake clear] → it keeps the clear until it plays or
  seeks.
- [A list read fails after the last retry] → logged; the next poll in 5 minutes tries again.
- [A state read hangs] → it counts toward 3 timeouts in 60 s, which connect again.

Bounds:

| Bound | Value | When exceeded |
|---|---|---|
| First state wait | 1 s | now playing and volume are used as they are |
| Retries of a failed power or list read | 2, 5, 10 s | logged as a warning |
| List poll | every 300 s; apps and AirPlay when 270 s old | - |
| AirPlay scan | 3 s | the list of that scan is used |
| State reads at a time | 1 | a further read is skipped |
| Screen settle | 1.5 s | - |
| Grace after a Home Screen clear | 1 s | changes are used again |

## Migration Plan

Nothing to migrate. Verification target: the unit tests named above; the remote-sim steps
`states`, `wake_flicker`, `wake_home`, `sleep_clear`, `home_playing`, `home_source` and
`app_select` (they need a real Apple TV). Default features.

## Open Questions

None.
