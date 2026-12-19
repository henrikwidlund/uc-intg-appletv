# Design

## Context

Current State Analysis, measured at commit `b3365f9` (`main`). See proposal.md - Why for the
motivation.

- `src/device/actor/siri.rs` (1007 lines, 19 tests).
  - `SIRI_CLOSED` (`:31`) is the text of a session that did not start Siri because the connection
    closed while it waited.
  - `SiriRun` (`:122`) is what the session future returns: `NotStarted(NoStart)` or `Sent(u32)`.
  - The session future in `voice_start` starts Siri with `start_siri(&tv, mode).await?` (`:235`).
    Errors of the start and errors of `relay_audio` (audio and `finish`) both reach
    `siri_result` as `Err(ratv::Error)`.
  - `siri_result` (`:382-437`) maps `Ok(SiriRun::NotStarted(NoStart::Closed))` (`:390`) to
    `SERVICE_UNAVAILABLE` with `SIRI_CLOSED`, `NotConnected` to `SERVICE_UNAVAILABLE`, and other
    errors (`:432`), also a closed connection, to `UNEXPECTED_ERROR` with the error text and the
    warning `[<name>] Siri failed: <error>`.
- ratv at `eb855fe`: `Error::is_closed` is true for `Error::Closed` and `Error::Disconnected`, also
  as the cause of a failed pairing step. `Error::NotConnected` (a protocol that is not open) is
  not included.

## Goals / Non-Goals

**Goals:**

- A close while Siri starts gives the Remote the same code and text as a close before the start.

**Non-Goals:**

- A close after Siri has started (while audio is sent or at `finish`). Siri did run, so the text
  `closed before Siri started` would be wrong. It stays `UNEXPECTED_ERROR`.

## Decisions

- **Mark a closed start in the result of the future.** The future returns
  `SiriRun::StartClosed(error)` when `start_siri` fails with an error that `is_closed` accepts.
  `siri_result` gives `SERVICE_UNAVAILABLE` and `SIRI_CLOSED` for it and logs
  `[<name>] Siri failed: <error>`. Alternative: test `is_closed` in `siri_result` on any error;
  that also catches a close after the start, which cannot be told apart there.
- **Use `ratv::Error::is_closed`.** It covers both errors of a closed connection and nothing else.
  `NotConnected` keeps its own arm and texts, also the pairing text after an authentication
  error.
- **Keep the warning.** The close is still an error of the session, so it stays in the log as
  `Siri failed`.

## Risks / Trade-offs

Failure Mode Analysis (voice audio streaming, connection):

- [ratv reports a closed connection during the start with another error, for example a timeout]
  → That error keeps `UNEXPECTED_ERROR`, as before this change.
- [A close after the start] → Not changed: `UNEXPECTED_ERROR` with the error text.

Bounds: none added.

## Migration Plan

- Verification: the unit tests in `src/device/actor/siri.rs` with the default features
  (`siri_start_close_is_unavailable`). A close at the exact time of the start cannot be made on
  demand with a real Apple TV, so there is no remote-sim step.
- Nothing to migrate. A rollback reverts the commit.

## Open Questions

None.
