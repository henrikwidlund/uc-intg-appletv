# ADR Review Manifest

## ADR Review Completed

- Date: 2026-12-20
- Reviewer: uc-intg-appletv maintainers
- Change: skip-while-paused-seeks

## In-Force ADR Context Reviewed

- docs/adr/0004-ratv-stays-a-generic-apple-tv-library.md - the seek while paused is a device rule for every ratv user, so it lives in ratv behind a generic option; the driver only keeps the default.
- docs/adr/0011-a-command-is-answered-when-the-device-accepts-it.md - the skip is answered when ratv's seek is accepted, as for every other command.
- docs/adr/0016-the-driver-shows-what-the-apple-tv-reports.md - the driver does not change the reported position; ratv only picks the command it sends.

## Repository-Level ADRs Created

- docs/adr/0017-a-skip-while-paused-is-a-seek.md - the driver keeps the ratv option `seek_skips_while_paused` on, so a skip while paused is sent as a seek.

## Notes

None.
