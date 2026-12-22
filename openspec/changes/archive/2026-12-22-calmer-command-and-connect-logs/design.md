# Design

## Context

Current State Analysis, measured at commit `3b33e02` (`main`). See proposal.md - Why for the
motivation.

- `src/device/actor/run.rs:521-524`: `start_run` logs `[<name>] <command> not sent: Apple TV is
  not connected` at warn for a command without a connection and without a running connect.
- `src/device/actor/run.rs:694-705`: `log_failure` logs each failure that is no refusal and is not
  sent once more at warn, also `ServiceError::NotConnected`.
- `src/device/actor/run.rs:640-683`: `send_again` logs the error of the first try at warn when
  the command is not sent once more (`device not wanted`, `no new connection`,
  `waited too long`), and the error of a missing connection.
- `src/driver/handlers.rs:185`: the handler logs `NotConnected` at debug, because the actor line
  has the device name.
- `src/device/actor/connect.rs:644-651`: `network_retry` logs `network not ready` at warn when the
  3 s window is over and returns `false`; the caller (`:160`) then logs `connect failed: {e}` at
  warn.

## Goals / Non-Goals

**Goals:**

- No warning for an Apple TV that is off or not reachable when a command comes.
- One warning for one failed connect.

**Non-Goals:**

- The texts of the lines. The levels of a timeout, of other errors and of the full queue.
- The handler line (`src/driver/handlers.rs`): it stays at debug for `NotConnected`.

## Decisions

- **One function `failure_level` in `run.rs`** gives info for `ServiceError::NotConnected` and
  warn for each other error. `start_run` (one call), `log_failure` (one call) and `send_again`
  (five calls) use it, so the rule is in one place. A pairing error is a `ServiceUnavailable` and
  stays a warning. Alternative: a level per call site. Rejected: seven sites would each repeat
  the rule.
- **The `not sent: Apple TV is not connected` line of `start_run` gets the same level.** No path
  of the driver reaches it for `NotConnected`: `queue_command` starts a connect when the status
  is `Disconnected`, a command waits while it is `Connecting`, and after a pairing error the
  error is a 503 that is not logged there. The line a user gets for an Apple TV that is off is
  `failed: Apple TV is not connected` from `log_failure`, after the connect failed.
- **`network_retry` logs `network not ready` at debug** at the end of the window. The
  `connect failed: {e}` line of the caller has the error and stays the warning. Alternative: drop
  the line. Rejected: with debug logs it shows why the fast retries ended.

## Risks / Trade-offs

Failure Mode Analysis (connection and reconnect, log only):

- [A user looks for the reason of a press that did nothing] → The info line is in the default
  log (`UC_LOG_LEVEL=info`). Only a filter on warnings hides it.
- [A connection that closes just before a command, again and again] → The first try is info, as
  today. When it is not sent once more, the line is info too; the lost connection has its own
  line (`device-connection`, "A lost connection is logged").
- [The network stays down] → One warning per failed connect, with the error text.

Bounds: none new.

## Migration Plan

- Verification: unit tests, default features: `not_connected_is_logged_at_info` in
  `src/device/actor/run.rs`. The connect line is a level change of one statement, checked by
  reading. No remote-sim test: the sim checks log texts, and they stay.
- Nothing to migrate. A rollback reverts the commit.

## Open Questions

None.
