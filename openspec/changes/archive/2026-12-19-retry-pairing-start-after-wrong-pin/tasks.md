# Tasks

Group 2 depends on group 1: the remote-sim check expects the PIN page after each wrong PIN.

## 1. Try the pairing start again after a wrong PIN

- [x] 1.1 In `src/setup/mod.rs`, add `PAIR_RETRY_STEP` = 1 s and `PAIR_RETRY_LIMIT` = 10 s with `Network::pair_retry_step` and `Network::pair_retry_limit`; after a wrong PIN, `start_pairing` tries a start that fails with an error for which `ratv::Error::is_transient` is true again each 1 s, logs `pairing start failed, again in 1s: <error>`, and begins no start later than 10 s after the first; the 30 s limit covers all starts; verify with `wrong_pin_pairs_again_up_to_the_limit` in `src/setup/tests.rs`
- [x] 1.2 Extend `wrong_pin_pairs_again_up_to_the_limit` in `src/setup/tests.rs` (no new test functions; `FakeNetwork::refusals`, `Pairing::OtherDevice` and `after_connect`): two refused starts after a wrong PIN, then the PIN page; a refused first start ends the setup; starts refused until the limit end the setup with `AUTHORIZATION_ERROR`; another device after a wrong PIN is not tried again
- [x] 1.3 Describe the tries in `docs/ARCHITECTURE.md` (the PIN point of the setup)

## 2. remote-sim

- [x] 2.1 Change `pair-driver --wrong-pin` to send the wrong PIN `0000` two times (`WRONG_PINS` in `tools/remote-sim/src/checks.rs`) and expect the PIN page with `Enter the new PIN` each time; update the remote-sim README and the doc in `tools/remote-sim/src/main.rs`; verify with the remote-sim fmt, clippy and test checks
- [x] 2.2 Covered by the remote-sim step `pair-driver --wrong-pin` (it needs a real Apple TV)

## 3. Records

- [x] 3.1 No new `CHANGELOG.md` entry: the unreleased entry of `new-pin-after-wrong-pin` covers it.
- [x] 3.2 Write the `setup-flow` delta (modified requirement "A wrong PIN asks for the new PIN", added requirement "A start after a wrong PIN is tried again for a short time"), copy it to `openspec/specs/setup-flow/spec.md` and run `openspec validate --specs --strict`; it passes

## Workflow follow-up

- Archived after commit `15a6f54` on `main`; no pull request implements it.
