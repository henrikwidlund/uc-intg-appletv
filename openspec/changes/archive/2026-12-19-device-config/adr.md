# ADR Review Manifest

## ADR Review Completed

- Date: 2026-12-19
- Reviewer: uc-intg-appletv maintainers
- Change: device-config

## In-Force ADR Context Reviewed

- docs/adr/0001-adopt-openspec.md - the workflow of this backfill.
- docs/adr/0002-the-driver-builds-on-the-uc-rust-integration-library.md - the library keeps the device list and writes the files.
- docs/adr/0008-a-panic-restarts-only-its-device.md - a panic of the cache writer stops the driver; a device that is given up loses its cache file.
- docs/adr/0009-setup-runs-on-the-library-device-setup-flow.md - `DeviceStore` and `ConfigStore` of the library, and found values stored compare-and-set.

## Repository-Level ADRs Created

- None: the decisions behind this change are in the ADRs listed above.

## Notes

Backfill of the behavior at `3ba1d3e` (ADR 0001 point 6).
