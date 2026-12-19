# Design

## Context

Current State Analysis, measured at commit `a7793f8` (`main`). See proposal.md - Why for the
motivation.

- `src/setup/mod.rs` (784 lines, tests in `src/setup/tests.rs`: 52 tests (2 property tests)).
  - `PAIR_TIME_LIMIT` = 30 s (`:53`) and `MAX_WRONG_PINS` = 3 (`:56`).
  - `error_texts` (`:495-509`): `WRONG_PIN` (`:496`) and `NEW_PIN` (`:497-498`).
  - `setup_error` (`:512-527`) maps a ratv error to the error kind and text; `pairing_failed`
    (`:530-537`) logs `pairing failed: <error>` and calls it.
  - `AppleTvSetup::pair_with` (`:567-602`) loops: it starts a pairing, asks for the PIN (the PIN
    page the first time, `SetupUi::ask_again` with `NEW_PIN` after a wrong PIN), checks the PIN
    with `ask_until_valid`, and ends the pairing. An error that `ratv::Error::is_auth` accepts
    starts the next round while fewer than `MAX_WRONG_PINS` wrong PINs came; it logs
    `wrong PIN <n> of 3, pairing again: <error>` at info level (`:597`). Any other error, and the
    third wrong PIN, go to `pairing_failed`.
  - `start_pairing` (`:607-623`) shows `Connecting to <name>` while the pairing starts, with the
    30 s limit and the warning `pairing did not start within 30s` (`:619`).
  - Both setup paths that pair use `pair_with`: `pair_again` (`:639`) and `pair` (`:716`).
- `src/setup/tests.rs`: `FakeNetwork::wrong_pins` (`:794`) makes the next ends of a pairing fail
  with the HAP authentication error. `wrong_pin_pairs_again_up_to_the_limit` (`:1956`) checks a
  wrong PIN then a right one, three wrong PINs, another error after a wrong PIN, and an abort on
  the second PIN page.
- `tools/remote-sim/src/checks.rs`: `pair_flow` (`:429`) with `--wrong-pin` sends `0000` and
  expects the PIN page again with `Enter the new PIN` (`:456`). `tools/remote-sim/src/oracle.rs`:
  `pin_retry` (`:119`) is the probe of what tvOS does after a wrong PIN.
- The library (`ucr-integration` at `a27ce7a`): `SetupUi::ask_again` shows the last asked form
  again with an error (`crates/ucr-integration/src/setup/devices/ui.rs:145-151`). A
  confirmation page such as `Connecting to <name>` is not a form, so the last form stays the PIN
  page.

The commits `179c876` and `77e6601` between `3ba1d3e` and `a7793f8` move the reconnect policy and
the hold state into own types. Their log texts, timings and error texts do not change, so no
living spec changes for them.

## Goals / Non-Goals

**Goals:**

- A typing error in the PIN does not end the setup.
- The setup cannot loop: a fixed number of wrong PINs ends it.

**Non-Goals:**

- A time limit for the user on the PIN page: the Remote aborts a setup after its own limit, and
  `UC_SETUP_TIMEOUT` can set one.
- A wait before the new pairing: the probe saw the new pairing start at once.

## Decisions

- **Start a new pairing after a wrong PIN.** The probe `pin-retry` showed that after a wrong PIN,
  the Apple TV closes its PIN dialog and shows a new PIN when the next pairing starts at once.
  Alternatives: end the setup (the behavior at `3ba1d3e`, which makes a typing error cost a full
  setup); send a second PIN to the same pairing (not possible: the pair-setup has ended with the
  error).
- **At most 3 wrong PINs.** Each round asks the Apple TV for a new pairing. The limit keeps a wrong
  PIN, or an Apple TV that refuses every PIN, from running pairings without end (reconstructed).
  Alternative: no limit, ended only by an abort or by `UC_SETUP_TIMEOUT`, which sets no limit when
  it is unset.
- **A new error text on the PIN page.** The text says that the Apple TV shows a new PIN, so the user
  does not type the old one again (reconstructed). The third wrong PIN keeps the text of a wrong
  PIN.
- **Log at info level.** A wrong PIN that the setup handles is not a failure of the driver
  (reconstructed). Only the PIN count and the error go to the log, never the PIN.

## Risks / Trade-offs

Failure Mode Analysis (pairing):

- [The Apple TV refuses the new pairing, for example after too many tries] → The start fails, and
  the setup ends with the text of that error; nothing is stored.
- [The new pairing does not start] → The 30 s limit of each start ends the setup with `TIMEOUT`.
- [Another error after a wrong PIN] → It ends the setup with its own kind and text; only an error
  that ratv counts as an authentication error (`is_auth`) starts a new pairing.
- [The user aborts on the second PIN page] → The pairing future is dropped, and nothing is stored.
- [A form is asked between two PIN pages, so `ask_again` shows the wrong page] → No form is asked
  in between; only the confirmation page `Connecting to <name>` is shown.

Bounds: 3 wrong PINs per setup; each start of a pairing has the 30 s limit. A third wrong PIN
ends the setup with `AUTHORIZATION_ERROR`.

## Migration Plan

- Verification: the unit tests in `src/setup/tests.rs` with the default features, and the
  remote-sim run `pair-driver --wrong-pin` against a real Apple TV.
- Nothing to migrate: no stored data changes. A rollback reverts `a7793f8`.

## Open Questions

None.
