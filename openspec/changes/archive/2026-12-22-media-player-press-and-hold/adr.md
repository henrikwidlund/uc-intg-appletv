# ADR Review Manifest

## ADR Review Completed

- Date: 2026-12-22
- Reviewer: uc-intg-appletv maintainers
- Change: media-player-press-and-hold

## In-Force ADR Context Reviewed

- docs/adr/0001-adopt-openspec.md - the workflow of this change.
- docs/adr/0002-the-driver-builds-on-the-uc-rust-integration-library.md - the hold tracking of the
  media player is the one of the library.
- docs/adr/0003-each-apple-tv-is-one-actor-task-on-one-thread.md - the hold runs in the device
  actor, as for the remote entity.
- docs/adr/0007-a-device-connects-while-a-remote-uses-it-or-a-command-needs-it.md - applies as
  for the remote entity: a hold starts a connect, a release does not.
- docs/adr/0011-a-command-is-answered-when-the-device-accepts-it.md - applies as for the remote
  entity: a hold is answered when it started.
- docs/adr/0012-press-and-hold-is-off-by-default.md - the switch and its default stay. Item 1 is
  superseded in part by ADR 0030: the media player has the feature too.
- docs/adr/0014-the-media-player-keeps-its-volume-features.md - not affected: the switch is read
  once at the start, so the feature list of the media player does not change while the driver
  runs.
- docs/adr/0019-a-fix-for-an-unseen-apple-tv-case-waits-for-device-evidence.md - not affected: no
  fix for an Apple TV case.
- docs/adr/0022-allocation-tests-guard-the-hot-paths.md - no new allocation is expected on the
  command path. No new allocation test: the hold path of the remote entity has none either.
- docs/adr/0024-a-full-command-queue-answers-ok.md - applies as for the remote entity: a hold
  that is dropped for a full queue is answered OK.
- docs/adr/0028-a-command-without-an-apple-tv-command-answers-ok.md - applies to a held command
  too.

## Repository-Level ADRs Created

- docs/adr/0030-press-and-hold-of-the-media-player-uses-the-same-switch.md - `UC_PRESS_AND_HOLD`
  turns press-and-hold on for the remote entity and the media player.

## Notes

None.
