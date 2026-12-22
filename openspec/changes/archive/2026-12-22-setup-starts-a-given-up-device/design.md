# Design

## Context

Current State Analysis, measured at commit `3b33e02` (`main`). See proposal.md - Why for the
motivation.

- `src/driver/manager.rs:219`: a device has `run: Option<Run>`. It is `None` after the device
  was given up.
- `src/driver/manager.rs:681`: `Manager::panicked` gives a device up at the fourth panic in 10
  minutes. The error line at `:701` ends with `until a setup changes it or the driver restarts`.
- `src/driver/manager.rs:534`: `Manager::updated` handles a store change. At `:540` it returns
  when the new device equals the device in memory. At `:550` it starts a device without a run
  only when the configuration changed, and logs `starting the device again` at `:563`.
- The device store sends a change only when a stored device differs. So a setup that stores the
  same values reaches the manager in no way: 0 paths from the setup flow to the manager besides
  the store.
- `src/driver/manager.rs:331`: `ManagerHost` is a handle for tests only. It sends closures that
  read the manager (`Inspect`, `:326`). `Manager::spawn` at `:449` takes no requests.
- `src/setup/mod.rs`: 3 functions return a device for the library to store after a check:
  `pair` (`:748`), `pair_again` (`:660`) and `configure_device` (`:683`). `apply_settings`
  (`:765`) returns the device of the settings page, which follows `pair` in a first setup, a
  reset and an add.
- tools/remote-sim reads none of the two log lines.

## Goals / Non-Goals

**Goals:**

- A finished setup of a given-up device starts it, also when it stores the same values.
- One setup starts the device once, with the configuration that the setup stored.

**Non-Goals:**

- A start by a restore of a backup that does not change the device. The restore is a library
  page; it starts a given-up device when the backup changes it, as it does today.
- A change of the restart limit or of the given-up state (ADR 0008).
- A way to start a given-up device without a setup.

## Decisions

- **The setup flow sends a start request to the device manager.** `ManagerHost::start_again(key)`
  queues `HostRequest::StartAgain(key)`; the loop of the manager serves it. Alternative: the
  setup changes a counter field of the stored device, so that each setup is a store change.
  Rejected: it writes `config.json` for nothing and puts a field into the backup that is no
  setting.
- **One function starts the device: `Manager::start_again`.** It does nothing for a device with
  an actor or for a key that is not configured. Else it gives the device new restarts, logs
  `[<name>] starting the device again` and starts an actor with the configuration in memory. The
  request and the store change in `Manager::updated` both call it, so the two paths cannot
  differ.
- **Either order of the request and the store change gives one start.** The manager is one task
  and handles one of them at a time. The one that comes first starts the device. The second one
  finds an actor: a request then does nothing, and a store change sends the new configuration to
  that actor (`UpdateConfig`), as for each running device. The setup sends the request before
  the library stores the device, so the usual order is the request first: the actor starts with
  the configuration in memory and then gets the stored one. With a store change first, the actor
  starts with the stored configuration.
- **Each path that returns a device to store sends the request**: `to_store` (the check and the
  request) ends `pair`, `pair_again` and `configure_device`. `apply_settings` sends it too: the
  device can lose its actor while the settings page is shown. A request for a new device does
  nothing, because the manager does not have the key yet; the store change adds the device.
- **The request is sent only after the pairing or the page succeeded.** A setup that fails or
  is aborted before that sends nothing. A setup that fails after it, in the library, can still
  start the device with the configuration in memory. The same holds for a first setup or a reset
  of a configured Apple TV that the user aborts on the options page: `pair` sent the request
  before the page. That is the state after a driver restart.
- **The test handle and the setup handle are two types.** `ManagerHost`, `HostRequest` and
  `HostRequests` (`src/driver/host.rs`) are the production path with one request type. The test
  handle is renamed to `Reader` with `Reads` and stays `#[cfg(test)]`. `Manager::spawn` takes
  the requests; `spawn_with` also takes the reads of a test.
- **The error line of a given-up device names a finished setup**, not a changed one.
- No new ADR: ADR 0008 keeps its limit and its given-up state, see adr.md.

## Risks / Trade-offs

Failure Mode Analysis for the actor and task lifecycle:

- [The request and the store change both start the device: two actors] → `start_again` starts
  only a device without a run, and `restart` sets the run before the manager takes the next
  item. Test `a_start_request_and_a_store_change_start_the_device_once` checks both orders.
- [The request comes first and the device starts with the old configuration, for example old
  credentials] → The store change follows and sends `UpdateConfig`; the actor connects again
  for new credentials, as a running device does. Test
  `a_start_request_and_a_store_change_start_the_device_once` checks the `UpdateConfig`.
- [A request for a device that runs restarts it and drops its connection] → `start_again`
  ignores a device with an actor. Test `a_start_request_for_a_running_device_does_nothing`.
- [A request for a removed device or an unknown key] → Ignored: the manager does not have the
  key.
- [A device that panics at each start is started again by each setup] → The start gives new
  restarts, so the limit of 3 restarts in 10 minutes holds again, and the device is given up
  again. Each setup costs at most 4 actor starts.
- [The request arrives while a restart after a panic is under way] → The manager handles a
  panic to its end, with the new run set, before it takes a request. A panic comes before a
  request in the loop.
- [The device manager has stopped, at the driver stop] → The send fails and is dropped. The
  setup still ends, and the next driver start starts the device.
- [The setup flow is dropped before the manager] → The manager stops reading requests and keeps
  running.
- [The request queue grows] → See the bounds below.

## Migration Plan

- Bounds: the request queue has no size limit in its type. The library runs one setup at a
  time, and a setup sends at most 2 requests (the pairing and the settings page), each a device
  key. The manager takes a request as soon as no panic, found configuration or store change
  waits. No timeout and no retry: a request is not answered.
- Verification: unit tests, default features: the tests of task 1.4. No remote-sim test:
  remote-sim cannot make a device actor panic.
- Nothing to migrate. A rollback reverts the commit.

## Open Questions

None.
