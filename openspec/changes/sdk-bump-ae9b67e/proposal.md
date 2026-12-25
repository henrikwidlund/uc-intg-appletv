# Proposal

## Why

The driver moves its `ucr-integration` pin from `8dd17cb` to `ae9b67e` (library `main`, 13 commits
newer). Two additions of the library fit the driver:

- `DeviceConnection::Unauthorized` (unfoldedcircle/integration-rust-sdk#230): the device refused
  the credentials. The driver shows a pairing error as `Unreachable`. With the new pin, a 503
  answer for an entity of an `Unreachable` device names `DEVICE_UNREACHABLE`, so a refused pairing
  would name the wrong reason.
- `Wanted::released()` (#229): a driver that runs on the Remote is suspended with it, and can find
  `enter_standby` and `exit_standby` at once. The link waits for the value `false` of `Wanted`,
  which it then never sees: the standby is missed, and the actor does not get the `Disconnect` of
  a standby. A long remote run and a held button then go on over the standby.

## What Changes

- The `ucr-integration` and `ucr-integration-testing` pins move to
  `ae9b67e8fe99f33c9e1b75fa040443bad1f8527d`. No compile break; no other crate in `Cargo.lock`
  changes. tools/remote-sim does not use the library.
- A pairing error shows the device as `Unauthorized` in the library. The entities stay
  unavailable, as before; a 503 answer names `DEVICE_UNAUTHORIZED`.
- The link sends `Disconnect` at each release of the device after its `Connect`, also when the
  device is wanted again by now; the wake then sends `Connect`. A release before the `Connect`
  does not count.
- A Siri session that waits to start ends only when the connection really closes, so a voice
  button press that wakes a suspended Remote starts Siri. Commands keep the rule that a command
  waiting at a standby is not sent.
- The library changes that need no driver code, see design.md, "Library changes at the new pin".
  One of them is noticed by users: a `UC_SETUP_TIMEOUT` that is not a whole number of seconds no
  longer stops the driver (#241, #243). README.md says so.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `command-execution`: a 503 answer for a device with a pairing error, or for one that cannot be
  reached, names the reason in its text code.
- `remote-presence`: a standby that the driver finds together with its end ends long remote runs
  and held buttons as at any standby; an open connection stays, and the state is read again.
- `siri-voice`: a session that waits to start goes on when a connect in the wait of a disconnect
  keeps the connection.

## Impact

- Integration API messages: `enter_standby`, `exit_standby` and `connect` (the use of the device);
  the error answer of `entity_command` (text code in `msg_data.code`). The Remote acts on the
  status code 503 today and shows the same as before.
- Apple TV protocols: none change. The `Disconnect` of a quick standby works as at any standby: a
  long remote run and a held button end. The link sends the `Connect` right after the
  `Disconnect`, with no await between, so the actor reads it within the wait of a requested
  disconnect: the connection stays and the actor reads the state again (design.md, Decisions).
- No tvOS version dependency.
- Code: `src/driver/link.rs`, the Siri count in `src/device/actor/` (`mod.rs`, `connect.rs`,
  `siri.rs`), tests in `src/driver/link.rs`, `src/driver/manager.rs` and
  `src/device/actor/siri.rs`, the doc comment of `src/test_support.rs`.
- Docs: `docs/ARCHITECTURE.md`, `README.md`, `CHANGELOG.md`.
- Library: the pin only; no library work needed. No ratv change. No new dependencies.
