# ADR 0006 — Companion connects first; MRP joins in the background

|                |                                              |
| -------------- | -------------------------------------------- |
| **Status**     | Accepted                                     |
| **Supersedes** | — (none)                                     |
| **Date**       | 2026-12-19                                   |
| **Deciders**   | uc-intg-appletv maintainers                  |
| **Related**    | change `device-connection`, `7d27465`        |

## Context

The driver uses two protocols of the Apple TV. Companion is the protocol of the iPhone remote: it
has the power state, the keys, the apps and the accounts. MRP (Media Remote Protocol) has most of
the playback data: now playing, volume, outputs, languages, chapters and Up Next.

Companion connects in about 30 ms. MRP takes longer. Before `7d27465`, the driver connected both
before the device counted as connected, so the slower MRP held back each connect, also each
connect after the Remote leaves standby, when the user presses a button at once. The code says why
Companion goes first: "it is faster and has the power state, so a slow MRP does not hold it back"
(`connect_endpoints` in `src/device/actor/connect.rs`). The commit does not discuss alternatives;
their sources are given below.

## Decision

**Companion connects alone first** (`7d27465`). When it is open, the device is connected and
commands can run. **MRP then joins in the background** with ratv `connect_missing`.

- When Companion fails for a reason other than a network that is not ready, MRP alone is tried,
  so a device with only MRP still connects. When Companion takes longer than 0.5 s, MRP alone
  starts at the same time.
- A command waits at most 0.5 s for the MRP join, one deadline per join; then it runs with what is
  open. Siri over MRP waits until the join ends.
- While MRP joins, now playing takes only the Companion fields and keeps the MRP fields of the
  same item. A failed join logs the error and clears the MRP state, as a connect without MRP does.

Alternatives considered:

- **Connect both and wait for both.** Rejected: the device is usable only after the slower MRP,
  and a stalled MRP connect can hold it back for up to 5 s (a choice of 2026-11-23, "Companion
  first").
- **Connect both in parallel and use the first.** Rejected: a choice of 2026-11-23 accepted that
  the device is fully ready about 20-30 ms later than with a parallel start, which is not
  noticeable at wake. The race is used only when Companion is slow or fails. Reason
  (reconstructed), also: the first is nearly always Companion, and MRP still needs a join; a
  parallel start costs a second connect for nothing in most cases.

## Consequences

**Positive**

- Commands can run about 30 ms after the connect starts.

**Negative / costs**

- A command right after a connect can run without MRP when MRP is slow; it waits at most 0.5 s.
- There is a short time in which now playing has only Companion data. The driver keeps the MRP
  fields of the same item through it, so the Remote does not show them gone for a moment.
