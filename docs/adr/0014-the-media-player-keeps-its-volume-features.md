# ADR 0014 — The media player keeps its volume features when the Apple TV cannot change the volume

|                |                                                                                   |
| -------------- | --------------------------------------------------------------------------------- |
| **Status**     | Accepted                                                                          |
| **Supersedes** | — (none)                                                                          |
| **Date**       | 2026-12-19                                                                        |
| **Deciders**   | uc-intg-appletv maintainers                                                       |
| **Related**    | change `media-player`, change `entities`, PR #9 (`1709888`)                       |

## Context

An Apple TV changes the volume of the TV or the receiver over HDMI CEC. Without CEC, it cannot
change the volume, and it reports this in its volume state (`available` is false). The state can
change while the driver runs, for example when the TV or the receiver is switched.

A Remote reads the features of an entity when the entity is added and builds its controls from
them: the volume slider and the volume and mute buttons of the media player. An earlier version
of the driver left out the volume features while the Apple TV reported no volume control, and
sent the changed definition to the Remotes with `entity_available` when the report changed.
PR #9 (`1709888`, "Always send volume and seek capabilities") made the features fixed.

The reason was not written in that commit or pull request. A maintainer note of 2026-11-10
records it: the maintainer tested a media player whose volume features changed while the driver
ran, and the volume slider of the Remote did not work as expected after such a change. Reason
(reconstructed), also: a feature list that changes at runtime also needs the entity to be defined
again, and the Remote keeps the definition that it got when the entity was added to it.

## Decision

**The media player always lists its five volume features** (`volume`, `volume_up_down`,
`mute_toggle`, `mute`, `unmute`), for every Apple TV, whatever the Apple TV reports. The feature
list does not change while the driver runs.

**Only the volume control sensor shows whether volume control works.** It is `on` or `off` as the
Apple TV reports, and has no value while this is not known.

**A volume command without volume control is accepted, and the error is logged.** The command
answer tells only that the driver accepted the command. Set volume and mute are accepted; ratv
refuses them before sending, and the driver logs
`Volume control is not available on this Apple TV`. The volume keys are sent and do nothing.

Alternatives considered:

- **Add or remove the volume features when the Apple TV reports a change.** Rejected: the
  Remote's volume slider does not work well after a change, and the entity must be defined again.
- **Leave the volume features out when the first report says no volume control.** Rejected: the
  report can change later, and the Remote would keep the definition without volume.

## Consequences

**Positive**

- The controls on the Remote stay the same, and activities that use them keep working when CEC
  comes back.
- The volume control sensor gives a clear signal that can be shown on a page or used in a
  condition.

**Negative / costs**

- Without CEC, the volume controls are shown but do nothing. The user sees no error on the
  Remote; the README lists this under the known limits, and the log has the error.
