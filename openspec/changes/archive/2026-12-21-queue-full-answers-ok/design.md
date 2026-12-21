# Design

## Context

Current State Analysis, measured at commit `79d7ce3` (`main`). See proposal.md - Why for the
motivation.

- `src/device/actor/mod.rs:71`: `MAX_WAITING_CMDS` is 8.
- `src/device/actor/holds.rs:17`: the text `QUEUE_FULL`. `HoldBook::admit` (`:89-95`) returns
  `ServiceUnavailable(QUEUE_FULL)` when 8 commands wait. The `String` of the error is allocated
  for each refusal.
- `src/device/actor/run.rs:87`: `queue_command` calls `admit` before a connect starts, so a
  refused command changes nothing. The hold paths (`hold`, `hold_key`) return early with the
  error, so no hold is kept.
- `src/errors.rs:103`: `ServiceError::answers_ok` is false for every `ServiceUnavailable`. Its
  doc (`:91-102`) says that the Remote shows each answer that is not OK as an error that the user
  must close, and names the full queue as one of three errors that are answered as an error.
- `src/driver/handlers.rs:177`: `answer` answers OK for `answers_ok` errors and logs them at
  debug for `NotConnected`, whose warning the actor logs (`run.rs:519`), else at warning.
- Tests: `command_is_refused_when_the_queue_is_full` (`run.rs:2648`),
  `seek_end_waits_beyond_a_full_queue` (`run.rs:2670`), `admit_refuses_at_the_limit_only`
  (`holds.rs:858`), the proptest model of `admit` (`holds.rs:1283`).
- tools/remote-sim has no check for the full queue or its text.

## Goals / Non-Goals

**Goals:**

- A command for a full queue is answered OK, logged as a warning, and changes nothing.

**Non-Goals:**

- Other answers that are not OK: 400, 404, 501, the pairing error and the stopped device keep
  their codes.
- The queue size and the rule that the end of a seek hold is never refused.

## Decisions

- **A unit variant `ServiceError::TooManyWaiting`.** `admit` returns it; `answers_ok` is true for
  it. The actor and the hold paths still see an error, so the early returns that keep a refused
  command from changing anything stay as they are. The variant has no `String`, so a refusal
  allocates nothing. Alternative: `admit` returns `Ok` and the actor skips the run. Rejected: the
  hold paths would need a second way to know that nothing started.
- **The actor logs the warning, the handler logs at debug.** Same as `NotConnected`: the actor
  line has the device name, `[<name>] <command> not sent: Too many commands are waiting for the
  Apple TV`. Alternative: only the handler line at warning. Rejected: it has no device name, and
  it differs from the other "not sent" lines.
- ADR 0024 records the decision. It supersedes only the 503 of item 3 of ADR 0011.

## Risks / Trade-offs

- [A user does not see that a press was dropped] → The press does nothing on the Apple TV, and
  the user presses again. The warning is in the log.
- [A burst fills the log with warnings] → At most one line per dropped press, and only while 8
  commands wait.

## Migration Plan

- Bounds: none new. The limit stays at 8 waiting commands; the ninth is dropped and answered OK.
- Verification: unit tests, default features: `a_command_for_a_full_queue_is_answered_ok`
  (driver to actor, fails without the change: the ninth answer is 503),
  `an_error_to_send_again_is_answered_ok`, `command_is_refused_when_the_queue_is_full`,
  `seek_end_waits_beyond_a_full_queue`, `admit_refuses_at_the_limit_only`. No remote-sim test:
  the queue fills only while a connect runs, which the unit tests drive.
- Nothing to migrate. A rollback reverts the commit.

## Open Questions

None.
