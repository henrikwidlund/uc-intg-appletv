# ADR 0005 — The device actor keeps its own connect loop instead of the library Supervisor

|                |                                                              |
| -------------- | ------------------------------------------------------------ |
| **Status**     | Accepted                                                     |
| **Supersedes** | — (none)                                                     |
| **Date**       | 2026-12-19                                                   |
| **Deciders**   | uc-intg-appletv maintainers                                  |
| **Related**    | change `device-connection`, `ca0ed3f`, PR #31 (`d4bc42d`), docs/ARCHITECTURE.md "Device connection" |

## Context

`ucr-integration` offers a `Supervisor`: it connects a device while a Remote uses it, waits between
failed tries with a `RetryPolicy`, and sets the connection of the device in the library. A driver
that uses it needs no reconnect code of its own.

The Apple TV does not fit it well. docs/ARCHITECTURE.md ("Device connection") lists the reasons:

- The `Supervisor` starts its connect function with `tokio::spawn`, so the function and its future
  must be `Send`. The device actor is not `Send` (ADR 0003).
- The `Supervisor` connects only while a Remote uses the device. The actor also connects for a
  command that comes while no Remote uses it (ADR 0007).
- The `Supervisor` knows one connection per device. An Apple TV has two protocols, Companion and
  MRP; one can close while the other stays open, and the actor connects it again while the device
  stays connected.
- The `Supervisor` has one delay rule for all failed tries, and no short retry window for a
  network that is not ready, which the Remote needs after it leaves standby.
- The `Supervisor` shows the device as connected when the connect function calls
  `Link::connected`, with no wait for the first changes. The link of the driver holds that until
  the first changes of the new connection, so the Remote does not see the old state first.

The sources of the reasons for the alternatives below are given with them; a reason without one
is reconstructed.

## Decision

**The device actor keeps its own connect and reconnect logic.** It does not use the `Supervisor`.

**It uses the `RetryPolicy` of the library for the waits** (`ca0ed3f`): 0.5 s after the first failed
try, doubled for each further one, at most 30 s, shortened at random by up to a fifth, at least
50 ms, and a connection counts as stable after 30 s.

**The link of the driver sets the connection of the device in the library**, from the status of
the actor.

Alternatives considered:

- **Use the `Supervisor` and change the actor to fit it.** Rejected for the reasons above; the
  missing-protocol retries and the network-not-ready window would have no place. A choice of
  2026-12-16 kept the own loop and noted the reasons in the docs, over planning a move, which
  would be a big change.
- **Ask the library to add these features to the `Supervisor`.** Done in part: two needs went to
  the library on 2026-12-11 (unfoldedcircle/integration-rust-sdk#18 and #20). One was declined,
  which does not block the driver, because it uses its own loop (a choice of 2026-12-12). Both
  issues are closed now. The others were not asked. Reason (reconstructed): most of them are
  specific to a device with two protocols. A later library version can be checked again for these
  features.

## Consequences

**Positive**

- The connect rules can follow the Apple TV closely: Companion first (ADR 0006), missing
  protocols, connect at once after a stable loss, fast tries after the Remote leaves standby.

**Negative / costs**

- The reconnect code is the driver's to maintain and test (`src/device/actor/connect.rs`,
  `src/device/actor/reconnect.rs`).
- A change of `RetryPolicy` in the library changes the waits of the driver at the next bump.
