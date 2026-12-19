# Design

## Context

Current State Analysis, measured at commit `15a6f54` (`main`). See proposal.md - Why for the
motivation.

- This change corrects a Non-Goal of the change `new-pin-after-wrong-pin`:
  "A wait before the new pairing: the probe saw the new pairing start at once." A later device test
  showed that right after a wrong PIN, the Apple TV refuses a new pairing for about 1 s (tvOS 27,
  the doc of `PAIR_RETRY_LIMIT`). The probe at `94fad62` starts the new pairing only after the user
  answers what the Apple TV shows (`tools/remote-sim/src/oracle.rs:146-152`), so it could not see
  this short refusal. The driver starts at once, so its new start failed, and the setup ended with
  an error. The archived change keeps its text: it records what was known then.
- `src/setup/mod.rs` (827 lines, tests in `src/setup/tests.rs`: 52 tests (2 property tests)).
  - `PAIR_TIME_LIMIT` = 30 s (`:55`), `MAX_WRONG_PINS` = 3 (`:58`), `PAIR_RETRY_LIMIT` = 10 s
    (`:63`) and `PAIR_RETRY_STEP` = 1 s (`:66`).
  - `Network::pair_time_limit` (`:93-95`), `Network::pair_retry_step` (`:99-101`) and
    `Network::pair_retry_limit` (`:105-107`) return them; the tests set short values.
  - `setup_error` (`:534-549`) maps a ratv error to the error kind and text; `pairing_failed`
    (`:552-559`) logs `pairing failed: <error>` and calls it.
  - `AppleTvSetup::pair_with` (`:589-624`) passes `wrong > 0` to `start_pairing` (`:595`), so
    only a start after a wrong PIN is tried again.
  - `AppleTvSetup::start_pairing` (`:631-666`): with `after_wrong_pin`, an error for which
    `ratv::Error::is_transient` is true starts the next try after `pair_retry_step`, while
    `now + step` is not later than the first start plus `pair_retry_limit` (`:640-653`). It logs
    `pairing start failed, again in {step:?}: {e}` at info level (`:649`); the Debug form of
    1 s is `1s`. Any other result ends the loop. The `tokio::time::timeout` of
    `pair_time_limit` covers the whole loop, with the warning `pairing did not start within 30s`
    (`:662`).
- ratv at `eb855fe`: `Error::is_transient` (`crates/ratv/src/error.rs:397`) accepts the HAP
  device errors `Busy`, `Unavailable` and `Backoff`, some connection and network errors, and
  timeouts. It does not accept another device at the address (`UnknownAccessory`), a wrong
  PIN, or the HAP device errors `MaxTries` (too many tries), `MaxPeers` and `Unknown`.
- `src/setup/tests.rs`: `Pairing::OtherDevice` (`:776`), `FakeNetwork::refusals` (`:798`: the
  next starts fail with the HAP device error `Backoff`), `SHORT_RETRY_STEP` (`:808`),
  `SHORT_RETRY_LIMIT` (`:811`), and `after_connect` (`:1011`), which skips the
  `Connecting to <name>` page when the library shows it. `wrong_pin_pairs_again_up_to_the_limit`
  (`:1994`) has the new cases.
- `tools/remote-sim/src/checks.rs`: `WRONG_PINS` = 2 (`:428`); `pair_flow` (`:433`) with
  `--wrong-pin` sends `0000` two times and expects the PIN page with `Enter the new PIN` each
  time (`:464`).
- `docs/ARCHITECTURE.md` (`:196-197`) says that the driver tries the start again each second, for
  up to 10 s.

## Goals / Non-Goals

**Goals:**

- A wrong PIN does not end the setup only because the Apple TV refuses the next start for a short
  time.
- The setup still ends in a known time when the Apple TV keeps refusing.

**Non-Goals:**

- Trying the first start of a setup again: no wrong PIN came before it, so there is no known
  reason for a short refusal (reconstructed).
- A fixed wait before each new start: the start is tried at once, and the wait comes only after
  a refusal.

## Decisions

- **Try the start again each 1 s.** The device test showed a refusal of about 1 s, so one wait
  of 1 s is enough in the normal case. Alternative: a fixed wait of 1 s before each new start
  (every wrong PIN would cost 1 s, and a longer refusal would still end the setup;
  reconstructed).
- **No start later than 10 s after the first.** The limit keeps an Apple TV that keeps refusing
  from holding the setup (reconstructed). Each start can take up to about 15 s with the default
  options of ratv, so the last start ends within the 30 s limit (the doc of `PAIR_TIME_LIMIT`,
  `:50-54`).
- **The 30 s limit covers all starts together.** The `Connecting to <name>` page and its time
  limit stay as they were for the user (reconstructed).
- **ratv decides which errors end by themselves.** `ratv::Error::is_transient` is the generic
  rule of ratv; the driver only decides when to use it (ADR 0004).
- **remote-sim sends two wrong PINs.** The second wrong PIN checks that the Apple TV does not
  refuse longer after more wrong PINs. A third wrong PIN would end the setup.

## Risks / Trade-offs

Failure Mode Analysis (pairing):

- [The Apple TV refuses each start for more than 10 s] → The last error ends the setup. For a
  HAP device error, that is `AUTHORIZATION_ERROR` and
  `The pairing with the Apple TV failed. Try again later.`; the log warns
  `pairing failed: <error>`. Nothing is stored.
- [The Apple TV refuses because of too many tries (`MaxTries`)] → Not tried again; the setup
  ends at once with `AUTHORIZATION_ERROR` and
  `The pairing with the Apple TV failed. Try again later.`
- [A network error stays] → The last start ends the setup with the kind and text of that error,
  for example `CONNECTION_REFUSED`.
- [A start hangs] → The 30 s limit ends the setup with `TIMEOUT`.
- [The user aborts while the starts are tried again] → The pairing future is dropped, and nothing
  is stored.

Bounds: after a wrong PIN, at most 11 starts of a pairing (one each 1 s for 10 s); all starts
together have the 30 s limit.

## Migration Plan

- Verification: the unit test `wrong_pin_pairs_again_up_to_the_limit` in `src/setup/tests.rs`
  with the default features, and the remote-sim run `pair-driver --wrong-pin` against a real
  Apple TV.
- Nothing to migrate: no stored data changes. A rollback reverts `15a6f54`.

## Open Questions

None.
