# Proposal

## Why

Right after a wrong PIN, the Apple TV refuses a new pairing for about 1 s. The setup started the
new pairing at once, so the start failed and the setup ended. The user then had to start the
whole setup again, which the new PIN round after a wrong PIN was made to prevent.

## What Changes

- After a wrong PIN, a start of the new pairing that fails for a short time is tried again each
  1 s, with the info log `pairing start failed, again in 1s: <error>`.
- No start begins later than 10 s after the first. The 30 s limit of a start covers all starts
  together.
- The first start of a setup is not tried again. An error that does not end by itself, such as
  a refusal because the Apple TV allows no more tries, ends the setup at once.
- remote-sim: `pair-driver --wrong-pin` sends the wrong PIN `0000` two times, so it checks that
  the Apple TV does not refuse longer after the second wrong PIN.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `setup-flow`: the start of the new pairing after a wrong PIN is tried again while the Apple TV
  refuses it for a short time. Modified requirement: "A wrong PIN asks for the new PIN". Added
  requirement: "A start after a wrong PIN is tried again for a short time".

## Impact

- Integration API messages: `setup_driver` and `driver_setup_change` (the `Connecting to <name>`
  page stays while the starts are tried again), `set_driver_user_data`, `abort_driver_setup`.
- Apple TV protocols: HAP pair-setup over Companion, or over the AirPlay port when there is no
  Companion, through ratv. ratv decides which errors end by themselves
  (`ratv::Error::is_transient`).
- The refusal of about 1 s after a wrong PIN was seen in a device test with tvOS 27 (the doc of
  `PAIR_RETRY_LIMIT` in `src/setup/mod.rs`).
- Code: `src/setup/mod.rs` and its tests, `docs/ARCHITECTURE.md`, the remote-sim checks
  (`tools/remote-sim/src/checks.rs`, `main.rs`) and the remote-sim README.
- No work needed in ratv or in the library.
- No new dependencies.
