# Proposal

## Why

`UC_PRESS_AND_HOLD` turns press-and-hold on only for the exact values `1` and `true`. Every other
value is off, and the driver says nothing. A user who sets `yes`, `TRUE` or `on` gets no
press-and-hold and no hint why.

## What Changes

- At the start, the driver logs a warning for a value of `UC_PRESS_AND_HOLD` that it does not
  know. The warning names the variable, the value and the values to use.
- The known values stay as they are: `1` and `true` are on; not set, empty, `0` and `false` are
  off, without a warning. A value that is not known stays off.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `driver-runtime`: a new requirement: a value of `UC_PRESS_AND_HOLD` that is not known is
  logged as a warning. The requirements that it has stay as they are.

`press-and-hold` is not modified: the values that turn the switch on do not change.

## Impact

- Integration API messages: none.
- Apple TV protocols: none.
- No tvOS version dependency.
- Code: `src/configuration.rs` and its tests, `README.md`.
- No work needed in ratv or in the UC Rust integration library (`ucr-integration`).
- No new dependencies.
