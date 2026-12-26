# ADR Review Manifest

## ADR Review Completed

- Date: 2026-12-25
- Reviewer: uc-intg-appletv maintainers
- Change: keep-waits-through-connect-retry

## In-Force ADR Context Reviewed

No ADR in docs/adr/ is superseded as a whole. Some are superseded in parts: ADR 0005 by ADR 0018
(the longest wait), ADR 0011 by ADR 0024 and ADR 0028 (two answer codes), ADR 0024 by ADR 0028
(the 501 answer), ADR 0012 by ADR 0030 (which entity has the feature), ADR 0020 by ADR 0025 and
ADR 0029. The rest of each stays in force. None of the superseded parts touches this change.

- docs/adr/0001-adopt-openspec.md - the workflow of this change.
- docs/adr/0003-each-apple-tv-is-one-actor-task-on-one-thread.md - the new state of the session
  is read and written only by the actor; the close and the next connect run in one handler.
- docs/adr/0004-ratv-stays-a-generic-apple-tv-library.md - no ratv change: the fix is driver
  policy for its own session state.
- docs/adr/0005-the-actor-keeps-its-own-connect-loop.md and
  docs/adr/0018-the-reconnect-wait-is-at-most-5-s.md - not changed: the connect at once after a
  Remote ask stays as it is; the session only waits for it.
- docs/adr/0006-companion-connects-first-and-mrp-joins-after.md - the MRP join case is named in
  design.md (Decision 5) and not changed.
- docs/adr/0007-a-device-connects-while-a-remote-uses-it-or-a-command-needs-it.md - not changed.
- docs/adr/0012-press-and-hold-is-off-by-default.md - in force: holds are behind the switch, and
  every key down and every fast forward or rewind ends, also after a lost connection. The kept
  hold through a connect that the driver retries at once still ends at its release; its seek end
  stays behind its begin (design.md, Decision 6).
- docs/adr/0030-press-and-hold-of-the-media-player-uses-the-same-switch.md - in force: the held
  media player commands use the same holds, so the fix covers them with no extra code.
- docs/adr/0013-siri-uses-companion-mrp-is-a-fallback.md - not changed: the Siri mode and its
  join wait apply to the next connect as to the first.
- docs/adr/0019-a-fix-for-an-unseen-apple-tv-case-waits-for-device-evidence.md - this is a timing
  case of the driver, not of the Apple TV; unit tests are the evidence (design.md, Migration
  Plan).
- docs/adr/0022-allocation-tests-guard-the-hot-paths.md - no hot path touched: the change adds
  one `Copy` field to the Siri session, one variant to `HoldExit` and no allocation.
- docs/adr/0023-tests-wait-with-one-limit.md - the new actor tests wait for events with the one
  limit of the tests.

## Repository-Level ADRs Created

None. The change fixes one case so that the code does what its docs already say: a session or a
hold begin that waits for the connect goes on with the next connect, as a command does. It binds
no future change beyond the spec requirements.
