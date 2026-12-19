# Proposal

## Why

When the Apple TV closes the connection during a pairing, the setup ends with the text of the UC
Rust integration library (`ucr-integration`) for an unexpected failure. That text does not tell the
user what happened or what to do.

## What Changes

- A pairing that ends because the connection to the Apple TV closed ends the setup with the error
  kind `OTHER` and the text `The Apple TV ended the pairing. Try again.`
- The error kind stays `OTHER`: the Integration API has no kind that fits a closed connection
  better.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `setup-flow`: a pairing that the Apple TV ends has its own text.

## Impact

- Integration API messages: `setup_driver` and `driver_setup_change` (the result with the error
  kind `OTHER` and the new text).
- Apple TV protocols: HAP pair-setup over Companion, or over the AirPlay port when there is no
  Companion, through ratv. A closed connection comes back as `ratv::Error::Disconnected`, also as
  the cause of a failed pairing step. `ratv::Error::is_closed` covers it and `ratv::Error::Closed`.
- No tvOS version dependency is known.
- Code: `src/setup/mod.rs` and its tests, `CHANGELOG.md`.
- No work needed in ratv or in the UC Rust integration library: `ratv::Error::is_closed` exists.
- No new dependencies.
