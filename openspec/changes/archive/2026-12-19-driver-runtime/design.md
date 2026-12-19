# Design

## Context

This is a backfill: the design describes the code as it is. See proposal.md for the scope.

Current State Analysis, measured at commit `3ba1d3e` (`main`):

- `main` runs a Tokio `current_thread` runtime with a `LocalSet` (`src/main.rs:45-49`). `run`
  (`src/main.rs:53-143`) starts the logger with the driver targets, creates `ShutdownSignal`
  before anything else can take time (`src/main.rs:63`), reads `Settings::from_env`
  (`src/main.rs:64`, `src/configuration.rs:46`), the metadata, the devices, moves old caches,
  builds the setup flow, binds the library (`src/main.rs:100-106`), makes the `Manager`
  (`src/main.rs:115-124`) and runs until the signal (`src/main.rs:130-134`). Then
  `manager.stop()` and `store.flush()` (`src/main.rs:138-140`).
- Settings: `ENV_CLIENT_NAME` and `ENV_PRESS_AND_HOLD` (`src/configuration.rs:16`, `:21`),
  `clean_name` (`src/configuration.rs:69`), `env_switch` (`src/configuration.rs:92`). The folders
  come from `ucr_integration::config::config_dir` and `data_dir` (`src/configuration.rs:58-59`).
- The device manager: `Manager::new` loads each stored device with its cache
  (`src/driver/manager.rs:404-444`); `spawn_reading` runs it as a local task inside
  `abort_on_panic` (`src/driver/manager.rs:462-473`); `serve` handles stop, panics, found values and
  store changes in that order (`src/driver/manager.rs:477-511`); `store_changed`, `updated`, `add`,
  `remove` (`src/driver/manager.rs:514`, `:534`, `:584`, `:616`); `run_device` starts the actor and
  the link with a new key instance (`src/driver/manager.rs:637`).
- Stop: `serve` ends with `Device::stop_kept` for each device; `wait_stopped` waits up to
  `STOP_WAIT` = 1 s (`src/driver/manager.rs:73`, `:309-323`). The actor runs `stopped` after
  `DeviceMsg::Stop` (`src/device/actor/mod.rs:759-770`).
- Panics: `PanicReport::spawn_local`, `Restarts`, `abort_on_panic`, `RESTARTS` = 3,
  `RESTART_WINDOW` = 10 min (`src/panics.rs:110`, `:147`, `:165`, `:62`, `:65`); the manager
  handles a report in `panicked` and `restart` (`src/driver/manager.rs:681-747`). The cache file
  writer runs in `abort_on_panic` (`src/config_store.rs:445`). A command to a stopped actor gets
  `DEVICE_STOPPED` (`src/device/mod.rs:54`, `src/errors.rs:115`).
- The actor loop and its scheduler: `AppleTvActor::run` (`src/device/actor/mod.rs:671`),
  `MAX_MESSAGES_IN_A_ROW` = 256 (`src/device/actor/mod.rs:643`), the rule table in
  `src/device/actor/ctx.rs:14-36`.
- Tests: 32 tests (0 property tests) in `src/driver/manager.rs`, 7 tests (0 property tests) in
  `src/panics.rs`, 4 tests (0 property tests) in `src/configuration.rs`,
  18 tests (1 property test) in `src/device/actor/ctx.rs`.

## Goals / Non-Goals

**Goals:**

- Record the start, the device lifecycle, the stop and the panic rules.

**Non-Goals:**

- What the stored devices are and how found values are stored (see `device-store`).
- The entities of a device and their names (see `entity-model`).
- Which ends of held buttons are sent at the stop (see `press-and-hold`).
- Log targets and the log level (see `logging-and-diagnostics`).

## Decisions

### One thread, one actor per Apple TV

See ADR 0003. Each device has its own actor task; all tasks share one thread.

### A panic restarts only its device

See ADR 0008. The build unwinds, so one bug does not stop all Apple TVs; the shared tasks abort,
and the Remote starts the driver again.

### The stop waits for the actors

Without a `Stop`, the runtime drops the actor tasks at the end of `main`, and `stopped` does not
run: a fast forward, rewind or held key could keep running on the Apple TV. The wait is short, 1 s,
because it adds to the 5 s that the library waits for the Remote connections.
Alternative considered: no wait (rejected for the reason above).

## Risks / Trade-offs

Failure Mode Analysis (task lifecycle and shutdown, files in the data folder):

- [An actor panics in a loop] → at most 3 restarts in 10 min, then unreachable; the cache file is
  deleted in case it causes the panic.
- [A panic of the link while the old actor still stops] → the old actor stops without a wait
  handle; its late cache save can overwrite the cache of the new actor.
- [After an actor panic a held key or fast forward keeps running on the Apple TV] → accepted: the
  lost ends are dropped with the actor.
- [A panic while a device is removed] → its cache file can stay; a new device with the same key
  writes over it.
- [The device manager or the cache writer panics] → the driver aborts; the Remote starts it again.
- [An actor does not stop in 1 s] → logged; the stop goes on; open connections close without a
  clean close.
- [A signal during the start] → caught; the driver stops after the start.

Bounds:

| Bound | Value | When exceeded |
|---|---|---|
| Wait for the Remote connections at the stop | 5 s (library) | connections are dropped |
| Wait for the device actors at the stop | 1 s in all | logged, the stop goes on |
| Device restarts after a panic | 3 in 10 minutes | the device stays unreachable |
| Messages an actor handles in a row | 256 | the actor polls its futures and yields |

## Migration Plan

Nothing to migrate. Verification target: the unit tests named above (the abort test runs on Linux
only); the remote-sim step `driver_restart` (it needs a real Apple TV). No remote-sim step covers
store changes or panics. Default features.

## Open Questions

None.
