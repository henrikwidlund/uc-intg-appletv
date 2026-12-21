# ADR 0003 — Each Apple TV is one actor task on a single-thread runtime

|                |                                                                    |
| -------------- | ------------------------------------------------------------------ |
| **Status**     | Accepted                                                           |
| **Supersedes** | — (none)                                                           |
| **Date**       | 2026-12-19                                                         |
| **Deciders**   | uc-intg-appletv maintainers                                        |
| **Related**    | change `driver-runtime`, PR #31 (`d4bc42d`), `src/device/actor/ctx.rs` |

## Context

Each Apple TV has a lot of state that changes from many sides at once: the connection with two
protocols, now playing, the command queue, held buttons, Siri sessions and many timers. Most bugs
in such code come from two pieces of code that change the same state at the same time.

The driver was first built on actix. Each device was an actix actor: it handled one message or one
callback at a time, on the one thread of `actix_web::main`, a Tokio `current_thread` runtime with a
`LocalSet`. The actix design shaped the actor context: its futures, timers and streams are stored
as boxed entries without a `Send` bound (`Pin<Box<dyn Entry<A>>>` in `src/device/actor/ctx.rs`),
and their callbacks take the actor with `&mut self`. So the actor task is not `Send`. The ratv
handle itself is `Send`. When the driver moved to `ucr-integration` (PR #31, `d4bc42d`), actix was
removed. The commit of the step says that the actor runs as a Tokio task with its own scheduler
that follows the actix rules, and lists where it differs.

The commits name what was done, not all of the why. The migration plan of 2026-12-11, which the
maintainer chose on 2026-12-12, gives two reasons for one thread and the actix rules: on one thread
with a `LocalSet`, the actor task runs with `spawn_local` and may stay without `Send`; and a cancel
is synchronous, as in actix, so no stale timer callback runs (some timers have no generation check).
Reason (reconstructed), also: the same rules kept the behavior of the actor the same through the
port, so the existing tests and device tests still held.

## Decision

**Each Apple TV is one actor task.** It owns the connection and the state of its device and handles
one message, or one callback of an ended future, timer or stream item, at a time, with `&mut self`.
Other parts talk to it only with messages (`DeviceAddr`), and it reports on channels to its link
and to the device manager.

**All tasks of the driver run on one thread**: Tokio `current_thread` with a `LocalSet`. The actor,
the device manager and the link run with `spawn_local`.

**The actor schedules as actix 0.13 does**: up to 256 queued messages in a row, then one pass over
its futures and streams. The table in the module doc of `src/device/actor/ctx.rs` lists each rule,
the test that checks it, and each place where the scheduler differs on purpose, for example: a
cancel takes effect at once, ready entries run in start order, and the task yields after 256
messages.

Alternatives considered:

- **A multi-thread runtime with `Send` actors and locks.** Rejected (reconstructed): the state
  of a device would need locks or many channels, and the entries and callbacks of the actor
  context would all need a `Send` bound.
- **A multi-thread runtime with the actors still on a `LocalSet`.** Not chosen: the runtime choice
  in the port plan of 2026-12-12 (a default that the maintainer did not object to) took one thread,
  the same as the first step of the port, and kept this runtime as a fallback in case one thread
  gets too slow (CPU spikes from Siri audio or artwork can delay the pings of the Remote
  connection).
- **Keep actix only for the actors.** Rejected: `ucr-integration` runs on plain Tokio. The
  maintainer (2026-12-11): "UC is planning on releasing an sdk, this sdk will use plain tokio, so it
  might be worth switching to the one without actix already?" The maintainer (2026-12-11) kept actix
  only as a fallback: "if we can't get rid of it and use pure tokio because of limitations in the
  sdk". Reason (reconstructed), also: two runtimes would cost memory on the Remote.
- **Plain `select!` loops without fixed scheduling rules.** Rejected: a timer without a synchronous
  cancel could run a stale callback; the migration plan of 2026-12-11 asks for a synchronous cancel,
  as in actix. Reason (reconstructed), also: the order of messages and callbacks would differ from
  the tested actix order and change behavior that users see.

## Consequences

**Positive**

- No locks inside the state of a device. A callback never runs while a message is handled.
- One device cannot block another by holding a lock.

**Negative / costs**

- A long synchronous step in one actor delays all tasks on the thread. Work that waits (network,
  disk) runs in futures, never in a handler.
- A change to the scheduler must keep the table in `ctx.rs` and its tests up to date.
