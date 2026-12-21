# ADR Review Manifest

## ADR Review Completed

- Date: 2026-12-21
- Reviewer: uc-intg-appletv maintainers
- Change: queue-full-answers-ok

## In-Force ADR Context Reviewed

- docs/adr/0001-adopt-openspec.md - the workflow of this change.
- docs/adr/0011-a-command-is-answered-when-the-device-accepts-it.md - superseded by ADR 0024 only
  for the 503 answer of item 3 (a full queue). The queue limit, the 10 s wait limit, the checks
  before the answer and the rest of ADR 0011 stay in force.

## Repository-Level ADRs Created

- docs/adr/0024-a-full-command-queue-answers-ok.md - a command for a full queue is dropped,
  answered OK and logged as a warning.

## Notes

None.
