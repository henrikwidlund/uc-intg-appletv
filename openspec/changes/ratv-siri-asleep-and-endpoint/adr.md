# ADR Review Manifest

## ADR Review Completed

- Date: 2026-12-24
- Reviewer: uc-intg-appletv maintainers
- Change: ratv-siri-asleep-and-endpoint

## In-Force ADR Context Reviewed

- docs/adr/0001-adopt-openspec.md - the workflow of this change.
- docs/adr/0002-the-driver-builds-on-the-uc-rust-integration-library.md - the library runs the
  voice session and its time limit; the driver only starts and ends Siri. No library change.
- docs/adr/0003-each-apple-tv-is-one-actor-task-on-one-thread.md - the actor passes the power
  state and the end of listening to the session future on its own thread; no new task and no
  lock.
- docs/adr/0004-ratv-stays-a-generic-apple-tv-library.md - ratv reports `Error::SiriAsleep` and
  `Event::SiriEndpoint`; the policy (wake, wait limit, one retry, end at the signal) stays in the
  driver. No ratv change.
- docs/adr/0006-companion-connects-first-and-mrp-joins-after.md - not affected: the Siri start
  waits for the connect and the MRP join as before.
- docs/adr/0007-a-device-connects-while-a-remote-uses-it-or-a-command-needs-it.md - not changed:
  a `Disconnect` still closes the connection, also right after a Siri session (design.md,
  Non-Goals).
- docs/adr/0008-a-panic-restarts-only-its-device.md - not affected: a panic of a session future
  is handled as before.
- docs/adr/0012-press-and-hold-is-off-by-default.md - not affected: the wake for Siri reaches the
  rule for held ends of a sleeping Apple TV through the power state event, as any wake does.
- docs/adr/0013-siri-uses-companion-mrp-is-a-fallback.md - the wake and the end at the signal
  are for Siri over Companion; Siri over MRP is not changed.
- docs/adr/0016-the-driver-shows-what-the-apple-tv-reports.md - not affected: the wake for Siri
  changes the power state only through the power state event, and the wake clear of now playing
  runs as for any wake.
- docs/adr/0019-a-fix-for-an-unseen-apple-tv-case-waits-for-device-evidence.md - design.md
  lists the device evidence for each behavior and what the device runs must show. Siri over MRP
  on a sleeping Apple TV is not handled: no device showed it.
- docs/adr/0022-allocation-tests-guard-the-hot-paths.md - no allocation is added per audio
  chunk; the allocation tests that exist stay as they are.
- docs/adr/0023-tests-wait-with-one-limit.md - the new tests use paused time or `WAIT_LIMIT`.

Read by title and searched for Siri, voice, wake and standby, with nothing that this change
touches: 0005, 0009, 0010, 0011, 0014, 0015, 0017, 0018, 0020, 0021, 0024, 0025, 0028, 0029, 0030.
ADRs 0026 and 0027 are proposed, not in force.

## Repository-Level ADRs Created

- None: no major durable architectural decisions were introduced by this change.

## Notes

The wait limit of the wake, the one retry and the rule for a signal before the first audio are
choices of this change only; see design.md.
