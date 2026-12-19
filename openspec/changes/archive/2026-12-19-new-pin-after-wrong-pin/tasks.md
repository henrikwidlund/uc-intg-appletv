# Tasks

Group 2 depends on group 1: the remote-sim check expects the new PIN page.

## 1. New pairing after a wrong PIN

- [x] 1.1 In `src/setup/mod.rs`, start a new pairing after a wrong PIN and show the PIN page again with `NEW_PIN`, up to `MAX_WRONG_PINS` = 3 wrong PINs; log `wrong PIN <n> of 3, pairing again: <error>`; verify with `wrong_pin_pairs_again_up_to_the_limit` in `src/setup/tests.rs`
- [x] 1.2 Keep the PIN checks and the abort of a pairing; verify with `pin_is_checked_and_keeps_a_leading_zero`, `abort_stops_the_pairing` and `an_aborted_pairing_is_never_saved`
- [x] 1.3 Describe the new PIN round in `docs/ARCHITECTURE.md` (the setup state diagram and the PIN point)

## 2. remote-sim

- [x] 2.1 Add the probe `pin-retry` (`tools/remote-sim/src/oracle.rs`, README): it sends a wrong PIN, starts a new pairing at once and records what the Apple TV shows; its results go to `test-results/pin-retry-<time>.txt`
- [x] 2.2 Change `pair-driver --wrong-pin` to expect the PIN page again with `Enter the new PIN`, and update the remote-sim README; verify with the remote-sim fmt, clippy and test checks
- [x] 2.3 Covered by the remote-sim step `pair-driver --wrong-pin` (it needs a real Apple TV)

## 3. Records

- [x] 3.1 Add the `CHANGELOG.md` entry: "After a wrong PIN, the setup asks for the new PIN that the Apple TV shows, up to 3 tries."
- [x] 3.2 Write the `setup-flow` delta, copy it to `openspec/specs/setup-flow/spec.md` and run `openspec validate --specs --strict`; it passes

## Workflow follow-up

- Archived after commits `94fad62` (the probe) and `a7793f8` on `main`; no pull request
  implements it.
