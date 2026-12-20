# Proposal

## Why

When the Apple TV cannot be reached, for example after a power cut, the driver waits up to 30 s
between two connects: the default of the `RetryPolicy` of the UC Rust integration library
(`ucr-integration`). An Apple TV that comes back can then stay unavailable on the Remote for up to
30 s. The Android TV driver, which runs its own connect loop on the same library, uses 5 s as its
longest wait since 2026-12-20, and the library lets a driver set it (`RetryPolicy::with_backoff`,
in the pinned revision `a28f03b`).

## What Changes

- The longest wait between two failed connects is 5 s instead of 30 s. The first wait (0.5 s),
  the doubling, the random shortening by up to a fifth, the 50 ms floor and the 30 s after which
  a connection counts as stable stay the library's.
- No setting: the value is a constant of the driver.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `device-connection`: the wait between failed connects is at most 5 s.

## Impact

- Integration API messages: none change. `device_state` and the entity states follow the
  connection as before, only with shorter waits between tries.
- Apple TV protocols: none change. An Apple TV that cannot be reached gets a connect about every
  5 s while a Remote uses it, instead of every 30 s.
- No tvOS version dependency.
- Code: `src/device/actor/reconnect.rs`, `src/device/actor/connect.rs` and their tests.
- Docs: `README.md`, `docs/ARCHITECTURE.md`, new ADR 0018, `tools/manual_test.sh`, `CHANGELOG.md`.
- No work needed in ratv or in the library. No new dependencies.
