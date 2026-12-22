# ADR Review Manifest

## ADR Review Completed

- Date: 2026-12-22
- Reviewer: uc-intg-appletv maintainers
- Change: setup-starts-a-given-up-device

## In-Force ADR Context Reviewed

- docs/adr/0001-adopt-openspec.md - the workflow of this change.
- docs/adr/0003-each-apple-tv-is-one-actor-task-on-one-thread.md - not affected: a device still
  has at most one actor, and the device manager alone starts it.
- docs/adr/0008-a-panic-restarts-only-its-device.md - not affected: the limit of 3 restarts in 10
  minutes and the given-up state stay. It says that a setup that changes the device starts it
  again. That stays true. This change adds the setup that stores the same values, which serves
  the same purpose: a setup is how the user brings the device back.
- docs/adr/0009-setup-runs-on-the-library-device-setup-flow.md - not affected: the library still
  shows the pages and stores the devices. The driver adds one request to its own steps.

## Repository-Level ADRs Created

None.

## Notes

None.
