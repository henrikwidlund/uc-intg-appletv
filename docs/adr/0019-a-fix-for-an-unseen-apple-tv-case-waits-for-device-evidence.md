# ADR 0019 — A fix for an Apple TV case waits for data from a real device, except a small safe fix

|                |                                                        |
| -------------- | ------------------------------------------------------ |
| **Status**     | Accepted                                               |
| **Supersedes** | — (none)                                               |
| **Date**       | 2026-12-21                                             |
| **Deciders**   | uc-intg-appletv maintainers                            |
| **Related**    | ADR 0004, ADR 0016, ratv ADR 0039                      |

## Context

Reviews of the driver find cases that the code could handle wrong on some tvOS version or in some
app: a value that may be missing, or messages that may come in another order. Many of these cases
were never seen on an Apple TV. Reason (reconstructed): a fix for such a case adds code, tests and
review rounds, and it can be wrong for the real device.

Most handling of tvOS quirks is in ratv (ADR 0004). ratv has a strict rule for it: ratv ADR 0039
handles a quirk only with device evidence, and defines the terms "device evidence", "data from a
real device" and "report-only quirk". The driver has its own rules on top of ratv, for example the
Home Screen and wake clears of now playing (ADR 0016).

## Decision

**A driver fix for a case of the Apple TV or of tvOS waits for data from a real device**, as ratv
ADR 0039 defines that term. A case known only from reading the code is not fixed, except by a small
fix as below; the review lists it as not handled.

**A small fix that cannot make the result worse on a real device may go in without data from a real
device**, for example a fallback for a value that may be missing. A report-only quirk (ratv ADR
0039) is fixed only in this way. Its commit says that no test device showed the case, and names the
report or the logs when there are some.

**This is a soft rule.** The maintainer decides each case. A quirk of the protocol goes to ratv
(ADR 0004) and follows ratv ADR 0039.

Reason: the maintainer chose on 2026-12-20 a soft rule for the drivers: wait for device proof,
except for a small safe fix that cannot hurt real devices. On the same day the maintainer chose
that a public report from real devices counts when the fix is a small fallback that cannot hurt.
Earlier choices: on 2026-12-05 "fix only when seen on device", and on 2026-12-10 "Prove first ...
Fix only what shows". Later on 2026-12-10, a small and safe fix was chosen over "No fix" under the
prove-first rule.

Alternatives considered:

- **A strict rule, as in ratv: no fix without device evidence.** Rejected on 2026-12-20: the soft
  rule was chosen. Reason (reconstructed): a small and safe fix was already chosen without proof on
  2026-12-10, and a strict rule would block such fixes.
- **Fix each case that a review finds.** Rejected: the choices of 2026-12-05 and of 2026-12-10
  ("Prove first") fix only what a device showed. Reason (reconstructed), also: each fix adds code
  and tests for a case that may not occur.

## Consequences

**Positive**

- Fewer code paths for cases that no device has shown.
- A review finding on such a case can be closed with one line.

**Negative / costs**

- A real case that no device has shown stays open until a device or a report shows it.
- "Small and safe" is a judgment: the commit or the review says why the fix cannot make the result
  worse.
