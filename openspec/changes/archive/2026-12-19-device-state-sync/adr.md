# ADR Review Manifest

## ADR Review Completed

- Date: 2026-12-19
- Reviewer: uc-intg-appletv maintainers
- Change: device-state-sync

## In-Force ADR Context Reviewed

- docs/adr/0001-adopt-openspec.md - the workflow of this backfill.
- docs/adr/0002-the-driver-builds-on-the-uc-rust-integration-library.md - the library keeps the attributes of each entity and the changes for a Remote in standby.
- docs/adr/0003-each-apple-tv-is-one-actor-task-on-one-thread.md - the state of a device lives in its actor and changes one message or callback at a time.
- docs/adr/0004-ratv-stays-a-generic-apple-tv-library.md - the read rules, retries and the Home Screen rules stay in the driver.
- docs/adr/0016-the-driver-shows-what-the-apple-tv-reports.md - the wake clear and the Home Screen clear are the two places where the driver hides an item that the Apple TV reports.

## Repository-Level ADRs Created

- None: the decisions behind this change are in the ADRs listed above.

## Notes

Backfill of the behavior at `3ba1d3e` (ADR 0001 point 6).
