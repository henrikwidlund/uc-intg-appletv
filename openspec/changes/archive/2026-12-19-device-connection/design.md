# Design

## Context

This is a backfill: the design describes the code as it is. See proposal.md for the scope.

Current State Analysis, measured at commit `3ba1d3e` (`main`):

- The status is `DeviceStatus` with four values (`src/device/mod.rs:63`). The actor sets it with
  `set_status` (`src/device/actor/mod.rs:522`), which also sends `DeviceEvent::Status` with
  `wanted` and `rejected` to the link (`src/device/mod.rs:82`).
- The connect runs in `connect_now` (`src/device/actor/connect.rs:121`) and `connect_device`
  (`src/device/actor/connect.rs:970`): the last endpoints first, else `discovery::find`
  (`src/device/discovery.rs:60`), a unicast mDNS query of 2 s to the stored address, then a
  multicast scan of up to 3 s.
- `connect_endpoints` and `companion_first` (`src/device/actor/connect.rs:1039`, `:1077`) race
  Companion against a late MRP with `COMPANION_HEAD_START` = `STALL_TIMEOUT` = 0.5 s
  (`src/device/actor/connect.rs:33`, `src/device/actor/mod.rs:79`). `STALL_TIMEOUT` also goes to
  ratv as `ClientOptions::stall_timeout` (`src/device/actor/connect.rs:95`).
- The MRP join deadline is `MRP_JOIN_WAIT` = 0.5 s (`src/device/actor/mod.rs:84`); commands and
  Siri wait in `connect_ended` (`src/device/actor/connect.rs:1169`), at most `CONNECT_WAIT` = 10 s.
- Reconnect waits come from `RetryPolicy::default()` of `ucr-integration` in `reconnect_wait`
  (`src/device/actor/connect.rs:1198`): 0.5 s initial, doubled, at most 30 s, jitter up to a
  fifth, minimum gap 50 ms, stable after 30 s.
- A stable loss goes through `all_protocols_closed` and `reconnect_now`
  (`src/device/actor/connect.rs:565`, `:587`); 3 timeouts in 60 s through `command_timed_out`
  (`src/device/actor/connect.rs:659`, limits at `src/device/actor/mod.rs:87-88`); a new
  configuration through `update_config` and `reconnect_for_config`
  (`src/device/actor/mod.rs:913`, `src/device/actor/connect.rs:736`).
- The network-not-ready window: `NETWORK_RETRY_INTERVAL` = 50 ms and `NETWORK_RETRY_TIMEOUT` =
  3 s (`src/device/actor/connect.rs:37-39`), in `network_retry` (`:626`). The driver check
  `errors::network_down` (`src/errors.rs:19`) is true only when the network of this computer is
  down; ratv `is_network_down` is also true when only the Apple TV cannot be reached.
- A Remote that asks during a connect: `start_connect_for_remote` and `connect_failed`
  (`src/device/actor/connect.rs:707`, `:197`).
- A pairing error: `pairing_failed` (`src/device/actor/connect.rs:186`), checked with
  `pairing_not_valid` (`src/device/mod.rs:49`).
- Missing protocols: `MISSING_RETRY_STEPS` 1, 2, 5, 10, 30 s (`src/device/actor/mod.rs:53`),
  `start_missing`, `schedule_missing`, `retry_missing_at`, `stop_missing`, `use_handle`
  (`src/device/actor/connect.rs:518`, `:526`, `:755`, `:897`, `:916`). The log texts of what is
  missing are in `lost_features` (`src/device/actor/connect.rs:1148`).
- A requested disconnect: `disconnect_asked` waits up to `DISCONNECT_WAIT` = 2 s for the command
  lock (`src/device/actor/mod.rs:844`, `:61`).
- The link: `DeviceLink::run` (`src/driver/link.rs:135`), the status table `connection`
  (`src/driver/link.rs:65`), `CONNECTED_HOLD` = 500 ms (`src/driver/link.rs:37`).
- Tests: 30 tests (0 property tests) in `src/device/actor/connect.rs`,
  12 tests (0 property tests) in `src/driver/link.rs`, and the disconnect wait tests in
  `src/device/actor/tests.rs`.

## Goals / Non-Goals

**Goals:**

- Record the connect, reconnect and presence rules with their numbers.

**Non-Goals:**

- The command queue and the wait of a command for a connect (see `command-execution`).
- What a held button leaves on the Apple TV at a close (see `press-and-hold`).
- The storing of found values (see `device-store`).
- The reset of the position pair when the Remote leaves standby (see `media-position`).

## Decisions

### The actor keeps its own connect loop

See ADR 0005. The library `Supervisor` needs a `Send` connect function, connects only while a
Remote uses the device, knows one connection per device, and has no short window for a network
that is not ready.

### Companion first, MRP joins after

See ADR 0006. Companion connects in about 30 ms and has the power state; MRP takes longer. The
device is usable as soon as Companion is open.

### Connect only while used

See ADR 0007. A device connects while a Remote uses it or a command needs it.

### Connect at once after a stable loss

A stable connection that drops is most likely a short network drop, so the next connect will
likely work. The status `Connecting` keeps the entities as they are. A loss of a short connection
counts as a failed try, so a device that drops right after each connect does not loop without
waits. Alternatives considered: always wait (rejected: the entities show as unavailable for some
seconds after each drop); always connect at once (rejected: a device that drops at once would be
connected again without a pause).

### A Remote that asks during a connect gets a connect at once

The Remote wants the device now, so the user should not wait for the reconnect timer. A command
does not do this: commands can come in bursts, and each would start the count again.

## Risks / Trade-offs

Failure Mode Analysis (connection, reconnect, Remote standby):

- [The Wi-Fi of the Remote is not up after it leaves standby] → tries every 50 ms for up to 3 s
  with the status connecting; the entities keep their state.
- [A connect step loses a packet] → the connect of that protocol starts again once after 0.5 s
  (ratv option `stall_timeout`).
- [The Apple TV gets a new address] → the search by identifiers finds it; the device store gets
  the address.
- [Another device answers at the old address] → the search finds the Apple TV elsewhere; when it
  is at the same address, the pairing error stays.
- [The Apple TV drops the connection often] → a loss before 30 s counts as a failed try, and the
  wait grows to 30 s.
- [One protocol stops answering while the socket stays open] → 3 timeouts in 60 s connect again.
- [MRP closes when the playing app changes] → the device stays connected with Companion; MRP is
  tried again with growing waits.
- [A new handle during Siri or a fast forward] → missing-protocol tries are skipped then.
- [The pairing was removed on the Apple TV] → pairing error; no connect loop; the setup marks the
  device.
- [A Remote goes to standby during a running command] → the disconnect waits up to 2 s for it.
- [The driver stops with open connections] → the runtime stops; connections close without a
  clean close.

Bounds:

| Bound | Value | When exceeded |
|---|---|---|
| Companion head start | 0.5 s | MRP is tried at the same time |
| MRP join wait of a command | 0.5 s | the command runs without MRP |
| Connect wait of a command or Siri | 10 s | the command or Siri start is not sent (see `command-execution`, `siri-voice`) |
| Reconnect wait | 0.5 s doubled, at most 30 s, at least 50 ms | stays at 30 s |
| Stable connection | 30 s | a shorter one counts as a failed try |
| Timeouts before a reconnect | 3 in 60 s | the connection is made again |
| Network-not-ready window | every 50 ms, 3 s | the normal wait is used |
| Missing-protocol waits | 1, 2, 5, 10, 30 s | 30 s repeats |
| Disconnect wait for a running command | 2 s | the connection closes |
| Hold of `Connected` for the first changes | 500 ms | shown as connected |
| Search by identifiers | 2 s unicast, then up to 3 s multicast | not found, failed try |

## Migration Plan

Nothing to migrate. Verification target: the unit tests named above; the remote-sim steps
`standby`, `remote_wake`, `quick_wake`, `unreachable`, `wake_flicker`, `unsubscribe_all` and
`atv_restart` (they need a real Apple TV). Default features.

## Open Questions

None.
