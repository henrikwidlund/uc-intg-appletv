# ADR Review Manifest

## ADR Review Completed

- Date: 2026-12-22
- Reviewer: uc-intg-appletv maintainers
- Change: no-device-command-answers-ok

## In-Force ADR Context Reviewed

- docs/adr/0001-adopt-openspec.md - the workflow of this change.
- docs/adr/0011-a-command-is-answered-when-the-device-accepts-it.md - superseded by ADR 0028 only
  for the 501 answer of a command that has no Apple TV command. The checks before the answer and
  the rest of ADR 0011 stay in force.
- docs/adr/0012-press-and-hold-is-off-by-default.md - `stop_send` stays 501 while press-and-hold is
  off.
- docs/adr/0024-a-full-command-queue-answers-ok.md - superseded by ADR 0028 only for the 501 of
  such a command in its list of the errors that stay.

## Repository-Level ADRs Created

- docs/adr/0028-a-command-without-an-apple-tv-command-answers-ok.md - a known command id without
  an Apple TV command is not run, answered OK and logged at debug level.

## Notes

None.
