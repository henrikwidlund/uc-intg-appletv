# Design

## Context

Current State Analysis, measured at commit `3b33e02` (`main`). See proposal.md - Why for the
motivation.

- `src/configuration.rs:92`: `env_switch` is `true` for `1` and `true`, and `false` for every
  other value and for a variable that is not set. It logs nothing.
- `src/configuration.rs:62`: `Settings::from_env` reads `UC_PRESS_AND_HOLD` with it. A value
  that is not valid Unicode reads as not set.
- `src/main.rs:57-66`: the logger is set up before `Settings::from_env`, so a warning from it is
  logged.
- `src/main.rs:75-80`: the info line `Press-and-hold of the remote entity is on (UC_PRESS_AND_HOLD)`.
- tools/remote-sim does not read a log line about the value of the variable.

## Goals / Non-Goals

**Goals:**

- A value of `UC_PRESS_AND_HOLD` that is not known gives a warning in the log.

**Non-Goals:**

- More values that turn the switch on, for example `TRUE` or `yes`. ADR 0012 keeps the exact
  values `1` and `true`.
- A warning for other environment variables. The library reads and checks its own.

## Decisions

- **`env_switch` returns `Option<bool>`.** `Some(true)` for `1` and `true`, `Some(false)` for
  not set, empty, `0` and `false`, `None` for each other value. `read_press_and_hold` logs the
  warning for `None` and returns off. Alternative: start the driver with an error. Rejected: a
  wrong test switch must not stop a driver that works without it.
- **The warning shows the value in quotes (`{:?}`).** White space and control characters in the
  value are visible and stay on one line. The value is no secret.
- **A value that is not valid Unicode gets the warning too**, with the error text of the standard
  library in place of the value.
- **The spec delta is an ADDED requirement in `driver-runtime`.** The requirement
  `UC_PRESS_AND_HOLD is read once at the start` and the `press-and-hold` capability keep their
  text: the values that turn the switch on do not change.
- No new ADR: decision 1 of ADR 0012 (on only for `1` and `true`, read once) is unchanged.

## Risks / Trade-offs

- [A setup that sets a value such as `off` or `no` now logs a warning] → One line at the start.
  It names the values to use.

## Migration Plan

- Bounds: none new. The warning is logged at most once, at the start.
- Verification: unit tests, default features: `env_switch_is_on_for_1_and_true_only` and
  `the_warning_for_an_unknown_switch_value_names_it` (`src/configuration.rs`). No remote-sim
  test: the driver reads the variable at its start, before a Remote connects, and the unit tests
  check the values and the text.
- Nothing to migrate. A rollback reverts the commit.

## Open Questions

None.
