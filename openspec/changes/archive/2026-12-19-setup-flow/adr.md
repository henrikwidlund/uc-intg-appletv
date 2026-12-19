# ADR Review Manifest

## ADR Review Completed

- Date: 2026-12-19
- Reviewer: uc-intg-appletv maintainers
- Change: setup-flow

## In-Force ADR Context Reviewed

- docs/adr/0001-adopt-openspec.md - the workflow of this backfill.
- docs/adr/0002-the-driver-builds-on-the-uc-rust-integration-library.md - the library runs the setup and shows its common pages.
- docs/adr/0004-ratv-stays-a-generic-apple-tv-library.md - the search time, the setup texts and the pairing time limit are driver policy, not ratv code.

## Repository-Level ADRs Created

- docs/adr/0009-setup-runs-on-the-library-device-setup-flow.md - the setup runs on the device setup flow of the library, with own actions and a merge hook.

## Notes

Backfill of the behavior at `3ba1d3e` (ADR 0001 point 6).
