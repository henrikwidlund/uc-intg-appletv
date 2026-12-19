# ADR Review Manifest

## ADR Review Completed

- Date: 2026-12-19
- Reviewer: uc-intg-appletv maintainers
- Change: driver-runtime

## In-Force ADR Context Reviewed

- docs/adr/0001-adopt-openspec.md - the workflow of this backfill.

## Repository-Level ADRs Created

- docs/adr/0002-the-driver-builds-on-the-uc-rust-integration-library.md - the driver builds on the UC Rust integration library.
- docs/adr/0003-each-apple-tv-is-one-actor-task-on-one-thread.md - each Apple TV is one actor task on a single-thread runtime.
- docs/adr/0008-a-panic-restarts-only-its-device.md - a panic restarts only its device; a panic of shared tasks stops the driver.

## Notes

Backfill of the behavior at `3ba1d3e` (ADR 0001 point 6).
