# ADR 0018 — The reconnect wait is at most 5 s

|                |                                                             |
| -------------- | ----------------------------------------------------------- |
| **Status**     | Accepted, supersedes ADR 0005 for the longest wait          |
| **Supersedes** | [ADR 0005](0005-the-actor-keeps-its-own-connect-loop.md) (the longest wait only) |
| **Date**       | 2026-12-20                                                  |
| **Deciders**   | uc-intg-appletv maintainers                                 |
| **Related**    | change `reconnect-max-5s`, capability `device-connection`   |

## Context

The device actor runs its own connect loop and takes its waits from the `RetryPolicy` of the UC
Rust integration library (ADR 0005). The library's longest wait between two failed connects is
30 s. An Apple TV that comes back, for example after a power cut, can then stay unavailable on
the Remote for up to 30 s. The library lets a driver set the longest wait
(`RetryPolicy::with_backoff`). The Android TV driver on the same library uses 5 s.

## Decision

**The longest wait between two failed connects is 5 s.** `retry_policy` in
`src/device/actor/reconnect.rs` is the library's default policy with a longest wait of 5 s.
Every wait after a failed connect and the stable uptime of the actor come from it. The first
wait, the growth, the jitter, the 50 ms floor and the 30 s stable uptime stay the library's and
follow the library when its version is bumped.

**It is a constant, not a setting.**

Alternatives considered:

- **Keep the library's 30 s.** Rejected: an Apple TV that is back stays unavailable too long.
- **Settings per device (first wait, longest wait, growth), as in the Android TV driver.**
  Rejected: more setup texts, stored fields and tests for a value that users do not need to
  change.

## Consequences

**Positive**

- An Apple TV that is back is found again within about 10 s while a Remote uses it: at most 5 s
  of wait plus one try.

**Negative / costs**

- While the Apple TV is off and a Remote uses it, the driver tries about every 5 s. A try with a
  network search takes about 5 s, so tries can run back to back, each with an mDNS query and one
  log line. Tries stop when the Remote goes to standby (ADR 0007).
