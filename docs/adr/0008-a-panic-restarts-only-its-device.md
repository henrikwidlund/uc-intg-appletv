# ADR 0008 — A panic restarts only its device; a panic of shared tasks stops the driver

|                |                                                 |
| -------------- | ----------------------------------------------- |
| **Status**     | Accepted                                        |
| **Supersedes** | — (none)                                        |
| **Date**       | 2026-12-19                                      |
| **Deciders**   | uc-intg-appletv maintainers                     |
| **Related**    | change `driver-runtime`, `a899cfc`, `src/panics.rs` |

## Context

`a899cfc` gives the reason: the release profile aborted at any panic, so one bug in a handler or in
a device task stopped the driver and all Apple TVs. `ucr-integration` catches the panic of a
handler only when the build unwinds.

A panic means that the state of the task that panicked can be broken. Going on with that state is
not safe. But most of the state of the driver belongs to one device, and a new actor can build it
again from the configuration and the cache file. A few tasks are shared by all devices: the device
manager and the writer of the cache files.

The commit gives the decision and the reason above. The reasons given below for two of the rejected
alternatives (no restart limit, a restart of the device manager) are reconstructed.

## Decision

**The driver unwinds at a panic** (`a899cfc`). The library answers a command, setup, browse or
voice handler that panicked with an error.

**A panic in the actor or the link of a device restarts that device**: a new actor with the
configuration in memory and the cache file, and a new link. The entities and their handlers stay.
Each restart is logged as an error.

**At most 3 restarts in 10 minutes.** At the next panic in that time, the device stays unreachable:
its entities show as unavailable, a command is answered with 503 `The Apple TV is not available.`,
and its cache file is deleted in case the cache makes the actor panic. A setup that changes the
device, or a driver restart, starts it again.

**A panic of the device manager or of the cache file writer aborts the driver.** All devices need
these tasks, and there is no safe state to go on with. The Remote then starts the driver again.

The rules are in the module docs of `src/panics.rs`; other docs link there.

Alternatives considered:

- **Abort at each panic** (the state before `a899cfc`). Rejected: one bug stops all Apple TVs.
- **Restart without a limit.** Rejected: a panic at each start would loop and fill the log. The
  numbers 3 and 10 minutes are a choice of the maintainers; they are not written down with a reason.
- **Restart the device manager after its panic.** Rejected: it holds the state of all devices;
  a new driver process is the clean way to build it again.

## Consequences

**Positive**

- One broken device does not stop the others.

**Negative / costs**

- After a panic of the actor, a held key, fast forward or rewind can keep running on the Apple TV:
  its lost ends are dropped with the actor.
- After a panic of the link, the old actor stops without a wait handle: at the driver stop its send
  of the lost ends is not waited for, and a late cache save of it can overwrite the cache of the new
  actor.
- The build must unwind: a profile with `panic = "abort"` would undo this decision.
