# ADR Review Manifest

## ADR Review Completed

- Date: 2027-01-01
- Reviewer: maintainer with a coding agent
- Change: apple-music-browse

## In-Force ADR Context Reviewed

- docs/adr/0002-the-driver-builds-on-the-uc-rust-integration-library.md - the sign-in page runs on its own port of the driver; the missing Remote country and search filter go to ucr-integration as an issue (unfoldedcircle/integration-rust-sdk#263).
- docs/adr/0003-each-apple-tv-is-one-actor-task-on-one-thread.md - Apple Music work runs on the actor with `Ctx::spawn`; futures need not be `Send`.
- docs/adr/0004-ratv-stays-a-generic-apple-tv-library.md - the queue command is Apple TV protocol and goes to ratv as a public call (ratv change of 2027-01-01); browse, tokens and sign-in stay in the driver.
- docs/adr/0007-a-device-connects-while-a-remote-uses-it-or-a-command-needs-it.md - a play of an Apple Music id waits for a connect as other commands do.
- docs/adr/0009-setup-runs-on-the-library-device-setup-flow.md - the two Apple Music pages are own menu actions of the library flow; the sign-in listener runs inside `SetupUi::wait_for`.
- docs/adr/0036-the-airplay-password-is-stored-with-the-device.md - the Music User Token is stored with the device in the same way: a secret field, in the backup, never logged.
- docs/adr/0008-a-panic-restarts-only-its-device.md - a panic in the Apple Music code restarts only its device.
- docs/adr/0010-the-remote-build-is-a-static-musl-binary.md - `ring` and compiled-in roots build for musl; no system CA files needed.
- docs/adr/0011-a-command-is-answered-when-the-device-accepts-it.md - `play_media` of an Apple Music id is answered OK and runs in the command lane; its song read takes at most 8 s; a command queued behind a slow play can pass the 10 s bound and is dropped (accepted for the proof of concept); errors come after the answer.
- docs/adr/0024-a-full-command-queue-answers-ok.md - a play of an Apple Music id is one more command in the queue; a full queue answers OK as for any command.
- docs/adr/0023-tests-wait-with-one-limit.md - the new tests wait with the one limit; paused Tokio time for the 8 s, 10 s and 5 minute bounds.
- docs/adr/0015-artwork-bytes-go-to-the-library-store-urls-pass-through.md - Apple Music artwork URLs pass through as URLs.
- docs/adr/0016-the-driver-shows-what-the-apple-tv-reports.md - Apple Music data is used only for browse, not for the now playing state.
- docs/adr/0019-a-fix-for-an-unseen-apple-tv-case-waits-for-device-evidence.md - the queue form is backed by the ratv probes of 2027-01-01, also with the Music app closed; not checked: an Apple TV after a restart, playlists, long lists.
- docs/adr/0022-allocation-tests-guard-the-hot-paths.md - browse and search of Apple Music are not hot paths; no allocation test.
- docs/adr/0035-the-media-player-features-follow-what-the-apple-tv-reports.md - its rule that a feature changes only when the Apple TV reports its value does not fit the search features; ADR 0039 supersedes that part for them.
- docs/adr/0026-the-driver-browses-the-apple-music-library-with-the-rest-api.md - proposed; updated in place: scope, playback with `SetPlaybackQueue`, own sign-in port.
- docs/adr/0027-how-the-musickit-developer-token-reaches-the-driver.md - proposed; updated in place: the proof of concept uses the setting of rule 6 only.

## Repository-Level ADRs Created

- docs/adr/0039-the-search-features-follow-the-apple-music-developer-token.md - the search features follow the stored developer token, also while the Apple TV is away; supersedes part of ADR 0035. Proposed; accepted with the pull request of this change (task 6.7).

## Notes

- ADR 0026 and ADR 0027 are proposed and were updated in place (ADRs are immutable only once accepted, docs/adr/README.md).
- ADR 0026 and ADR 0027 stay proposed until a run with a real developer token works. ADR 0039 does not depend on Apple and is accepted with the pull request.
