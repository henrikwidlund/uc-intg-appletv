# Proposal

## Why

A wrong PIN ended the setup, so a user with one typing error had to start the whole setup again.
After a wrong PIN, the Apple TV closes its PIN dialog and shows a new PIN for the next pairing, so
the same pairing cannot take a second PIN. The setup should start that next pairing itself and ask
for the new PIN.

## What Changes

- After a wrong PIN, the setup starts a new pairing and shows the PIN page again with the error
  `The Apple TV did not accept the PIN. Enter the new PIN that it shows now.`
- A setup accepts 2 wrong PINs this way. The third wrong PIN ends the setup with
  `AUTHORIZATION_ERROR` and `The Apple TV did not accept the PIN.`, as a wrong PIN did before.
- Each wrong PIN that starts a new pairing is logged at info level.
- remote-sim: `pair-driver --wrong-pin` expects the PIN page again, and the new probe `pin-retry`
  records what tvOS does after a wrong PIN.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `setup-flow`: a wrong PIN starts a new pairing and asks for the new PIN; only the third wrong
  PIN ends the setup.

## Impact

- Integration API messages: `setup_driver` and `driver_setup_change` (the `Connecting to <name>`
  page, the PIN page with an error, and the result with the error kind `AUTHORIZATION_ERROR`),
  `set_driver_user_data`, `abort_driver_setup`.
- Apple TV protocols: HAP pair-setup over Companion, or over the AirPlay port when there is no
  Companion, through ratv. A wrong PIN comes back as the HAP authentication error.
- The new PIN after a wrong PIN comes from a run of the remote-sim probe `pin-retry`. The repo
  does not record the tvOS version of that run.
- Code: `src/setup/mod.rs` and its tests, `docs/ARCHITECTURE.md`, `CHANGELOG.md`, the remote-sim
  checks, the probe (`tools/remote-sim/src/oracle.rs`, `main.rs`) and the remote-sim README.
- No work needed in ratv or in the UC Rust integration library (`ucr-integration`): the library
  already shows the last asked page again with an error.
- No new dependencies.
