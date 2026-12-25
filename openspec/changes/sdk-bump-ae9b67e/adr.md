# ADR Review Manifest

## ADR Review Completed

- Date: 2026-12-25
- Reviewer: uc-intg-appletv maintainers
- Change: sdk-bump-ae9b67e

## In-Force ADR Context Reviewed

- docs/adr/0001-adopt-openspec.md - the workflow of this change.
- docs/adr/0002-the-driver-builds-on-the-uc-rust-integration-library.md - the change uses two
  additions of the library (`DeviceConnection::Unauthorized`, `Wanted::released`); no library
  work and no workaround in the driver.
- docs/adr/0005-the-actor-keeps-its-own-connect-loop.md - not changed: the driver keeps its own
  connect loop. The `Supervisor` fixes of the new pin do not apply to it (design.md).
- docs/adr/0007-a-device-connects-while-a-remote-uses-it-or-a-command-needs-it.md - not changed:
  the link sends `Disconnect` when no Remote uses the device anymore; a standby that the driver
  finds together with its end also counts as such a moment. A connection that a command started
  gets no `Disconnect`, as before.
- docs/adr/0011-a-command-is-answered-when-the-device-accepts-it.md - not affected: only the text
  code of a 503 answer changes.

## Repository-Level ADRs Created

None. The change follows ADR 0002 and ADR 0007; the rest is in design.md.
