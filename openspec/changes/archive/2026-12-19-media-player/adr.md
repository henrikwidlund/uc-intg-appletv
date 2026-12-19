# ADR Review Manifest

## ADR Review Completed

- Date: 2026-12-19
- Reviewer: uc-intg-appletv maintainers
- Change: media-player

## In-Force ADR Context Reviewed

- docs/adr/0001-adopt-openspec.md - the workflow of this backfill.
- docs/adr/0002-the-driver-builds-on-the-uc-rust-integration-library.md - the library sends the media player attributes, runs browse, and keeps and serves the images.
- docs/adr/0003-each-apple-tv-is-one-actor-task-on-one-thread.md - the actor builds the media player changes and answers browse from its snapshot.
- docs/adr/0007-a-device-connects-while-a-remote-uses-it-or-a-command-needs-it.md - a Remote that leaves standby and a new connection make the pre-filter forget the sent position.
- docs/adr/0011-a-command-is-answered-when-the-device-accepts-it.md - errors of source, sound mode, play media and volume commands after the answer are only logged.
- docs/adr/0012-press-and-hold-is-off-by-default.md - not affected; the hold kinds of the media player commands are in `press-and-hold`.

## Repository-Level ADRs Created

- docs/adr/0014-the-media-player-keeps-its-volume-features.md - the media player always lists its volume features; only the volume control sensor shows whether volume control works.
- docs/adr/0015-artwork-bytes-go-to-the-library-store-urls-pass-through.md - image bytes go to the artwork store of the library; Apple CDN URLs go to the Remote as they are.
- docs/adr/0016-the-driver-shows-what-the-apple-tv-reports.md - the driver shows the media state that the Apple TV reports and does not hide or invent media data.

## Notes

Backfill of the behavior at `3ba1d3e` (ADR 0001 point 6).
