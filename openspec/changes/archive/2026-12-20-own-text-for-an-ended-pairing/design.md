# Design

## Context

Current State Analysis, measured at commit `b3365f9` (`main`). See proposal.md - Why for the
motivation.

- `src/setup/mod.rs` (827 lines, tests in `src/setup/tests.rs`: 52 tests).
  - `error_texts` (`:517-531`): the texts of the setup errors.
  - `setup_error` (`:534-549`) maps a ratv error to the error kind and text. It handles a failed
    pairing step (`ratv::Error::PairingStep`) by mapping its cause. Any error that no arm names
    goes to the `_` arm: `OTHER` with the library text `setup.error.unexpected`.
  - `pairing_failed` (`:552-559`) logs `pairing failed: <error>` and calls `setup_error`. It is
    used for a failed start of a pairing (`start_pairing`) and for a failed end of a pairing
    (`pair_with`, after the PIN).
- `src/setup/tests.rs`: `setup_errors_have_kind_and_text` (`:32`) checks each error as it is and
  as the cause of a pairing step. It expects `ratv::Error::Disconnected` to give `OTHER` and the
  unexpected text (`:101`).
- ratv (rev `eb855fe`): `Error::is_closed` is true for `Error::Closed` and `Error::Disconnected`,
  also as the cause of a failed pairing step (`crates/ratv/src/error.rs:311`).

## Goals / Non-Goals

**Goals:**

- A user whose pairing the Apple TV ended sees a text that says so and what to do.

**Non-Goals:**

- A new error kind: the kind stays `OTHER`.
- A new pairing after a closed connection: the user starts the setup again.

## Decisions

- **Use `ratv::Error::is_closed`.** It covers both close errors and a pairing step with one of
  them as its cause. Alternative: match `Closed` and `Disconnected` by name, which needs the
  pairing step arm to see the cause first.
- **Check it after `is_auth`.** A wrong PIN keeps its own text; a closed connection is not an
  authentication error, so the order does not change any other result.
- **Keep the kind `OTHER`.** A connection that the Apple TV closed after it was open did not time
  out, was not refused and is not a rejected PIN, so no other error kind fits. Alternative:
  `CONNECTION_REFUSED`, which would say that the Apple TV could not be reached.

## Risks / Trade-offs

Failure Mode Analysis (pairing):

- [The connection closes while the pairing starts] → The setup ends with the new text. After a
  wrong PIN, a start that fails this way is still tried again (`is_transient`).
- [The connection closes after the PIN was sent] → The setup ends with the new text; nothing is
  stored.
- [The text hides another cause of the close, for example a network error] → A network error
  comes back as `ratv::Error::Io`, which keeps the text of an Apple TV that cannot be reached. The
  log keeps the full error.

Bounds: none added.

## Migration Plan

- Verification: the unit test `setup_errors_have_kind_and_text` in `src/setup/tests.rs` with the
  default features. No remote-sim step: the driver cannot make the Apple TV close a pairing on
  demand.
- Nothing to migrate: no stored data changes.

## Open Questions

None.
