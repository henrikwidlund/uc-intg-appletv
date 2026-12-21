# ADR 0023 — Tests wait for events with one limit, checked by a guard test

|                |                                                        |
| -------------- | ------------------------------------------------------ |
| **Status**     | Accepted                                               |
| **Supersedes** | — (none)                                               |
| **Date**       | 2026-12-21                                             |
| **Deciders**   | uc-intg-appletv maintainers                            |
| **Related**    | `src/test_support.rs`, `src/wait_limit_tests.rs`, README.md "Waits in tests", ratv ADR 0032 |

## Context

Many tests of the driver wait for something that must come: a message to the test Remote, a state
of the device actor, a call to a fake device. A short limit for such a wait fails on a slow
machine, for example in a coverage build. A long sleep in place of a wait makes the tests slow, and
a wait with no limit hangs the test run.

## Decision

**A test that waits for something that must come uses one limit, `WAIT_LIMIT`** in
`src/test_support.rs`, through the helpers there (`until` and the others), or directly in
`timeout(WAIT_LIMIT, ..)` or a read timeout for a wait with no loop. The test Remote gets the same
limit through the helper that builds it.

**A fixed sleep in a test has a label** that says why it sleeps.

**A guard test, `src/wait_limit_tests.rs`, checks these rules** in the test code, also the rule
for a wait with its own limit. README.md, section "Waits in tests", has the details and the
limits of the check.

Reason: the maintainer chose on 2026-12-03 to port the pattern of the Denon driver: helpers first,
then waits with `until`, paused time, the guard and labels, because it ends the test failures under
`llvm-cov` ("no llvm-cov flakes").

Alternatives considered:

- **A limit chosen in each test.** Rejected (reconstructed): limits that are too short fail on slow
  machines, and each one is a choice that reviews must check.

## Consequences

**Positive**

- A wait fails when the event does not come, not because a machine is a little slow.
- A new wait that breaks the rules fails the guard test.

**Negative / costs**

- The guard reads the code as text and does not know some forms (listed in its module doc).
- A wait for an event that does not come takes the full `WAIT_LIMIT` before the test fails.
