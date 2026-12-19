# ADR Review Manifest

## ADR Review Completed

- Date: 2026-12-19
- Reviewer: uc-intg-appletv maintainers
- Change: siri-voice

## In-Force ADR Context Reviewed

- docs/adr/0001-adopt-openspec.md - the workflow of this backfill.
- docs/adr/0002-the-driver-builds-on-the-uc-rust-integration-library.md - the library runs the voice sessions, the audio queue and the session time limit.
- docs/adr/0003-each-apple-tv-is-one-actor-task-on-one-thread.md - Siri runs as a future of the device actor; the handler talks to it by messages.
- docs/adr/0004-ratv-stays-a-generic-apple-tv-library.md - the waits, the queue and the Siri mode are driver policy; ratv gives the Siri start of each protocol.
- docs/adr/0006-companion-connects-first-and-mrp-joins-after.md - Siri in Auto waits at most 0.5 s for MRP; MRP only waits for the join.
- docs/adr/0007-a-device-connects-while-a-remote-uses-it-or-a-command-needs-it.md - a voice session starts a connect.

## Repository-Level ADRs Created

- docs/adr/0013-siri-uses-companion-mrp-is-a-fallback.md - Siri starts over Companion; MRP is a fallback and a setting for finding errors.

## Notes

Backfill of the behavior at `3ba1d3e` (ADR 0001 point 6).
