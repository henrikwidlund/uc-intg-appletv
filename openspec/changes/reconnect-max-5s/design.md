# Design

## Context

Current State Analysis, measured at commit `9b7068d` (`main`). See proposal.md - Why for the
motivation.

- `src/device/actor/reconnect.rs` (626 lines): `reconnect_wait` (`:176-177`) builds
  `RetryPolicy::default()` for the delay of each failed attempt. The test
  `reconnect_waits_follow_the_retry_policy` (`:221`) and two proptests (`:579`, `:623`) read the
  same default.
- `src/device/actor/connect.rs`: `all_protocols_closed` (`:562-563`) reads `RetryPolicy::default()`
  for the stable uptime. Five loss tests do the same (`:1717`, `:1803`, `:1825`, `:1886`,
  `:1918`).
- `src/device/discovery.rs:14-16`: a search takes up to 2 s (unicast) plus 3 s (multicast).
- Library (rev `a28f03b`): `RetryPolicy::with_backoff(initial, max)` sets the first and the
  longest delay; the jitter, the factor, the stable uptime and the 50 ms floor keep the default.

## Goals / Non-Goals

**Goals:**

- An Apple TV that is back is found again within about 10 s while a Remote uses it: at most 5 s
  of wait plus one try.

**Non-Goals:**

- A setting per device, as the Android TV driver has: the owner chose a constant.
- Other parameters of the policy: they stay the library's and follow it when it changes.

## Decisions

- **One function `retry_policy` in `reconnect.rs`.** Every place that read
  `RetryPolicy::default()` reads it, so the delay and the stable uptime come from one policy.
  Alternative: set the maximum only in `reconnect_wait`, which leaves two policies in the code.
- **Start from `RetryPolicy::default()` and pass its `initial()`.** Only the maximum is the
  driver's; the first wait follows the library.

## Risks / Trade-offs

Failure Mode Analysis (connection and reconnect):

- [The Apple TV is off for a long time while a Remote is in use] → A connect about every 5 s
  instead of every 30 s. Each try is a TCP connect, or a network search when the address is not
  known; the cost is small. The tries stop when the Remote goes to standby (ADR 0007).
- [A try takes 5 s or more, for example with a search] → The wait counts from the start of the
  try, so the next try starts after 50 ms. Tries then run back to back, each with an mDNS query
  and one log line (`connect failed` or `not found on the network`), only while a Remote uses the
  device.
- [An Apple TV that accepts and then drops each connection] → A connection that ends before 30 s
  counts as a failed try, so the waits grow as after a failed connect, up to 5 s. It does not
  connect again at once.

Bounds: the longest wait between failed connects, 5 s (`RECONNECT_MAX_DELAY`).

## Migration Plan

- Verification: `reconnect_waits_follow_the_retry_policy` in `src/device/actor/reconnect.rs`
  (waits 0.5, 1, 2, 4, 5, 5 s; the other parameters equal the library's) and the proptests
  there with the default features. No remote-sim step: the change only shortens a wait that the
  unit tests check.
- Nothing to migrate: no stored data changes.

## Open Questions

None.
