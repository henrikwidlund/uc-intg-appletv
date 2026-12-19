# ADR Review Manifest

## ADR Review Completed

- Date: 2026-12-19
- Reviewer: uc-intg-appletv maintainers
- Change: entities

## In-Force ADR Context Reviewed

- docs/adr/0001-adopt-openspec.md - the workflow of this backfill.
- docs/adr/0002-the-driver-builds-on-the-uc-rust-integration-library.md - the library keeps the entities, their attributes and subscriptions, and lists them in id order.
- docs/adr/0003-each-apple-tv-is-one-actor-task-on-one-thread.md - the actor builds the select and sensor updates from its snapshot.
- docs/adr/0011-a-command-is-answered-when-the-device-accepts-it.md - a select command is answered before its option is resolved, so a refused option is only logged.
- docs/adr/0014-the-media-player-keeps-its-volume-features.md - the volume control sensor is the signal for volume control.
- docs/adr/0016-the-driver-shows-what-the-apple-tv-reports.md - the app and account selects show what the driver set where the Apple TV reports nothing; list labels for unnamed entries.

## Repository-Level ADRs Created

- None: the decisions behind this change are in the ADRs listed above.

## Notes

Backfill of the behavior at `3ba1d3e` (ADR 0001 point 6).
