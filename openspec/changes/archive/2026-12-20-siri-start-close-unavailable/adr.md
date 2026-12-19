# ADR Review Manifest

## ADR Review Completed

- Date: 2026-12-19
- Reviewer: uc-intg-appletv maintainers
- Change: siri-start-close-unavailable

## In-Force ADR Context Reviewed

- docs/adr/0001-adopt-openspec.md - the workflow of this change.
- docs/adr/0004-ratv-stays-a-generic-apple-tv-library.md - the driver uses the generic ratv predicate `is_closed`; no ratv change.
- docs/adr/0013-siri-uses-companion-mrp-is-a-fallback.md - the start of Siri on both paths gets the same result for a close.

## Repository-Level ADRs Created

- None: no major durable architectural decisions were introduced by this change.

## Notes

The error code for a close during the start is a choice of this change only; see design.md.
