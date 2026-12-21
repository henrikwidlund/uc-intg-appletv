# ADR 0024 — A full command queue answers OK and logs a warning

|                |                                                                          |
| -------------- | ------------------------------------------------------------------------ |
| **Status**     | Accepted, supersedes part of ADR-0011                                    |
| **Supersedes** | [ADR 0011](0011-a-command-is-answered-when-the-device-accepts-it.md), only the 503 answer of item 3 (a full queue) |
| **Date**       | 2026-12-21                                                               |
| **Deciders**   | uc-intg-appletv maintainers                                              |
| **Related**    | change `queue-full-answers-ok`, capabilities `command-execution` and `press-and-hold` |

## Context

At most 8 commands of an Apple TV wait for the connect or for the command before them (ADR 0011,
item 3). ADR 0011 refuses a ninth command with 503
`Too many commands are waiting for the Apple TV`. This happens when the user presses buttons fast,
for example while the Apple TV connects. The Remote shows each answer that is not OK as an error
that the user must close (doc of `ServiceError::answers_ok` in `src/errors.rs`). The user cannot
act on this error: a new press does what the dropped press should have done.

Reason: a new press fixes a dropped press (a choice of 2026-12-20, for this driver and for the
Denon AVR driver of the same maintainer, which uses the same rule).

## Decision

**A command for a full queue is dropped, answered OK and logged as a warning.** The command
changes nothing: it is not queued, ends no run, starts no connect and starts no hold. A new hold
still ends the kept hold before the check (capability `press-and-hold`). The log line is
`[<name>] <command> not sent: Too many commands are waiting for the Apple TV`.

The rest of ADR 0011 stays in force: the answer at acceptance, the one lane per device, the limit
of 8 waiting commands, the 10 s wait limit, the end of a seek hold that is never refused, and the
other errors before the answer (501 for a command that is not supported, 503 for a pairing that is
not valid or a device that has stopped).

Alternatives considered:

- **Keep 503.** A choice of 2026-12-19 ("user sees why; same as Android TV"). Reversed by a
  choice of 2026-12-20, for one rule in both drivers: the error popup gives the user nothing to act
  on.

## Consequences

**Positive**

- A fast burst of presses shows no error popup on the Remote.
- The refusal allocates no error text.

**Negative / costs**

- The user does not see that a press was dropped. Only the log shows it.
