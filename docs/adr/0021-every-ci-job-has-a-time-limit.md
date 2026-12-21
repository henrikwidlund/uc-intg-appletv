# ADR 0021 — Every CI job has a time limit

|                |                                                        |
| -------------- | ------------------------------------------------------ |
| **Status**     | Accepted                                               |
| **Supersedes** | — (none)                                               |
| **Date**       | 2026-12-21                                             |
| **Deciders**   | uc-intg-appletv maintainers                            |
| **Related**    | `.github/workflows/`, ratv ADR 0030                    |

## Context

A GitHub Actions job without `timeout-minutes` runs for up to 6 hours. A test or a step that
hangs then blocks the pull request and uses runner time until that default ends.

## Decision

**Every job in `.github/workflows/` sets `timeout-minutes`.** Most jobs use 30 minutes. A job may
use another limit, for example 45 minutes for the coverage job, because coverage builds are slower
(the comment at its limit), and 10 minutes for the short OpenSpec checks (reconstructed). A new job
gets a limit in the same commit.

Reason: the maintainer chose on 2026-12-09, for both drivers, the same value as ratv: "Simple, one
rule."

Alternatives considered:

- **No limit, the GitHub default of 6 hours.** Rejected: a hang would run until that default (the
  comments at the limits: "A step that hangs fails the job at this limit, not at the 6 hour
  default"). Reason (reconstructed), also: a hang blocks a pull request for hours.
- **A limit for each job from its measured time.** Rejected (reconstructed): more numbers to keep
  up to date, for little gain.

## Consequences

**Positive**

- A hang fails within the limit of its job (30 minutes for most jobs), with a clear reason in the
  job log.

**Negative / costs**

- A job that becomes slower than its limit fails; the limit must then be raised with a comment.
