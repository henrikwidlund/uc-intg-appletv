# ADR Review Manifest

## ADR Review Completed

- Date: 2026-12-19
- Reviewer: uc-intg-appletv maintainers
- Change: build-and-diagnostics

## In-Force ADR Context Reviewed

- docs/adr/0001-adopt-openspec.md - the workflow of this backfill.
- docs/adr/0002-the-driver-builds-on-the-uc-rust-integration-library.md - the library writes the log, offers the log level page and traces the messages.

## Repository-Level ADRs Created

- docs/adr/0010-the-remote-build-is-a-static-musl-binary.md - the Remote binary is a static musl binary, built natively with the Remote CPU flags in its own job only.

## Notes

Backfill of the behavior at `3ba1d3e` (ADR 0001 point 6).
