# ADR Review Manifest

## ADR Review Completed

- Date: 2026-12-20
- Reviewer: uc-intg-appletv maintainers
- Change: reconnect-max-5s

## In-Force ADR Context Reviewed

- docs/adr/0001-adopt-openspec.md - the workflow of this change.
- docs/adr/0005-the-actor-keeps-its-own-connect-loop.md - superseded for the longest wait by
  ADR 0018; its decision to keep the own connect loop with the library's `RetryPolicy` stands.
- docs/adr/0007-a-device-connects-while-a-remote-uses-it-or-a-command-needs-it.md - not affected:
  connects run only while a Remote uses the device or a command needs it, so the shorter wait
  adds tries only in that time.

## Repository-Level ADRs Created

- docs/adr/0018-the-reconnect-wait-is-at-most-5-s.md - the longest wait between failed connects
  is 5 s, a constant of the driver.

## Notes

The 5 s value follows the Android TV driver on the same library; see design.md and ADR 0018.
