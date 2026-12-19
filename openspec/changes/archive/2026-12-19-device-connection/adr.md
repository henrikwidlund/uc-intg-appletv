# ADR Review Manifest

## ADR Review Completed

- Date: 2026-12-19
- Reviewer: uc-intg-appletv maintainers
- Change: device-connection

## In-Force ADR Context Reviewed

- docs/adr/0001-adopt-openspec.md - the workflow of this backfill.
- docs/adr/0002-the-driver-builds-on-the-uc-rust-integration-library.md - the library holds the Remote sessions, standby and the device connection shown on the Remote.
- docs/adr/0003-each-apple-tv-is-one-actor-task-on-one-thread.md - the connection state lives in the actor of the device.

## Repository-Level ADRs Created

- docs/adr/0004-ratv-stays-a-generic-apple-tv-library.md - protocol behavior goes to ratv; driver policy stays in the driver.
- docs/adr/0005-the-actor-keeps-its-own-connect-loop.md - the device actor connects and reconnects without the library Supervisor.
- docs/adr/0006-companion-connects-first-and-mrp-joins-after.md - Companion connects first; MRP joins in the background.
- docs/adr/0007-a-device-connects-while-a-remote-uses-it-or-a-command-needs-it.md - a device connects only while a Remote uses it or a command needs it.

## Notes

Backfill of the behavior at `3ba1d3e` (ADR 0001 point 6).
