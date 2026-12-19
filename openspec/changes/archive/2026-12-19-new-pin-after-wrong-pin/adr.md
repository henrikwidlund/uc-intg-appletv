# ADR Review Manifest

## ADR Review Completed

- Date: 2026-12-19
- Reviewer: uc-intg-appletv maintainers
- Change: new-pin-after-wrong-pin

## In-Force ADR Context Reviewed

- docs/adr/0001-adopt-openspec.md - the workflow of this change.
- docs/adr/0004-ratv-stays-a-generic-apple-tv-library.md - the new pairing after a wrong PIN and its limit are driver policy, not ratv code.
- docs/adr/0009-setup-runs-on-the-library-device-setup-flow.md - the setup runs on the library flow, which shows the PIN page again with an error.

## Repository-Level ADRs Created

- None: no major durable architectural decisions were introduced by this change.

## Notes

The limit of 3 wrong PINs and the new error text are choices of this change only; see design.md.
