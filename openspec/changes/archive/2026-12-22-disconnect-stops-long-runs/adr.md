# ADR Review Manifest

## ADR Review Completed

- Date: 2026-12-22
- Reviewer: uc-intg-appletv maintainers
- Change: disconnect-stops-long-runs

## In-Force ADR Context Reviewed

- docs/adr/0001-adopt-openspec.md - the workflow of this change.
- docs/adr/0007-a-device-connects-while-a-remote-uses-it-or-a-command-needs-it.md - the
  connection closes when no Remote uses the device. A long run kept it open.
- docs/adr/0011-a-command-is-answered-when-the-device-accepts-it.md - item 5: a long remote run
  must not block the device. The 10 s reason: a press from before the Remote slept must not run
  later.
- docs/adr/0024-a-full-command-queue-answers-ok.md - not affected.

## Repository-Level ADRs Created

None. The change applies ADR 0007 and ADR 0011 to one more case.

## Notes

None.
