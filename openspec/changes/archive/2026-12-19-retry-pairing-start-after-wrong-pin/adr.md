# ADR Review Manifest

## ADR Review Completed

- Date: 2026-12-19
- Reviewer: uc-intg-appletv maintainers
- Change: retry-pairing-start-after-wrong-pin

## In-Force ADR Context Reviewed

- docs/adr/0001-adopt-openspec.md - the workflow of this change.
- docs/adr/0004-ratv-stays-a-generic-apple-tv-library.md - ratv decides which errors end by themselves (`is_transient`); when to try a start again is driver policy.
- docs/adr/0009-setup-runs-on-the-library-device-setup-flow.md - the setup runs on the library flow, which keeps the `Connecting to <name>` page while the starts are tried again.

## Repository-Level ADRs Created

- None: no major durable architectural decisions were introduced by this change.

## Notes

The wait of 1 s and the limit of 10 s are choices of this change only; see design.md.
