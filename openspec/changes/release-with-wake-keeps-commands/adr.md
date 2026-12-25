# ADR Review Manifest

## ADR Review Completed

- Date: 2026-12-25
- Reviewer: uc-intg-appletv maintainers
- Change: release-with-wake-keeps-commands

## In-Force ADR Context Reviewed

No ADR in docs/adr/ is superseded as a whole. Some are superseded in parts: ADR 0005 by ADR 0018
(the longest wait), ADR 0011 by ADR 0024 and ADR 0028 (two answer codes), ADR 0024 by ADR 0028
(the 501 answer in its list), ADR 0012 by ADR 0030
(which entity has the feature), ADR 0020 by ADR 0025 and ADR 0029. The rest of each stays in
force. None of the superseded parts touches this change.

- docs/adr/0001-adopt-openspec.md - the workflow of this change.
- docs/adr/0002-the-driver-builds-on-the-uc-rust-integration-library.md - the fix stays in the
  driver; an order between a release and a command would be a library change; the driver does
  not ask for it now (design.md, Decision 1, (C)).
- docs/adr/0003-each-apple-tv-is-one-actor-task-on-one-thread.md - the new message is one more
  message of the same actor; the order of one mailbox batch is what keeps the wake press waiting.
- docs/adr/0005-the-actor-keeps-its-own-connect-loop.md - not changed: `StandbyEnded` uses the
  connect for a Remote of the actor.
- docs/adr/0007-a-device-connects-while-a-remote-uses-it-or-a-command-needs-it.md - not changed:
  a standby found together with its end is a moment when the Remote uses the device again, so
  nothing closes.
- docs/adr/0011-a-command-is-answered-when-the-device-accepts-it.md - not changed: the answer
  stays OK; only the run after the answer changes.
- docs/adr/0012-press-and-hold-is-off-by-default.md and
  docs/adr/0030-press-and-hold-of-the-media-player-uses-the-same-switch.md - not changed: a held
  button that wakes the Remote keeps its hold.
- docs/adr/0019-a-fix-for-an-unseen-apple-tv-case-waits-for-device-evidence.md - the remote-sim
  run of 2026-12-25 against a real Apple TV is the evidence for the fix. The cases that no device
  showed (design.md, Risks) stay open under this ADR.
- docs/adr/0022-allocation-tests-guard-the-hot-paths.md - the command path keeps its allocation
  tests; the second stop count adds no allocation.
- docs/adr/0023-tests-wait-with-one-limit.md - the new async tests wait for events with the one
  limit of the tests, as the existing actor and link tests do.
- docs/adr/0024-a-full-command-queue-answers-ok.md - not changed: the queue limit applies to the
  kept commands as before.

## Repository-Level ADRs Created

None. The change is a narrow rule for one standby case; it is in design.md and in the spec
deltas.
