# ADR Review Manifest

## ADR Review Completed

- Date: 2026-12-19
- Reviewer: uc-intg-appletv maintainers
- Change: remote-commands

## In-Force ADR Context Reviewed

- docs/adr/0001-adopt-openspec.md - the workflow of this backfill.
- docs/adr/0002-the-driver-builds-on-the-uc-rust-integration-library.md - the library parses the parameters, runs the lane of each device and gives held buttons as a hold and a release.
- docs/adr/0003-each-apple-tv-is-one-actor-task-on-one-thread.md - the device actor checks and queues each command in one mailbox turn.
- docs/adr/0004-ratv-stays-a-generic-apple-tv-library.md - the wait limit, the queue limit, the send again and the lost ends are driver policy, not ratv.
- docs/adr/0006-companion-connects-first-and-mrp-joins-after.md - commands wait at most 0.5 s for MRP after a connect.
- docs/adr/0007-a-device-connects-while-a-remote-uses-it-or-a-command-needs-it.md - a command starts a connect, also without Remote use.

## Repository-Level ADRs Created

- docs/adr/0011-a-command-is-answered-when-the-device-accepts-it.md - the driver answers an entity command when the device accepts it, not when it ends.
- docs/adr/0012-press-and-hold-is-off-by-default.md - press-and-hold is off by default and turned on with `UC_PRESS_AND_HOLD`.

## Notes

Backfill of the behavior at `3ba1d3e` (ADR 0001 point 6).
