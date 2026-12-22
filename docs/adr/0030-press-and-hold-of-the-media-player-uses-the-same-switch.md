# ADR 0030 — Press-and-hold of the media player uses the switch of the remote entity

|                |                                                                          |
| -------------- | ------------------------------------------------------------------------ |
| **Status**     | Accepted, supersedes part of ADR-0012                                    |
| **Supersedes** | [ADR 0012](0012-press-and-hold-is-off-by-default.md), only the sentence of item 1 that says which entity has the feature |
| **Date**       | 2026-12-22                                                               |
| **Deciders**   | uc-intg-appletv maintainers                                              |
| **Related**    | change `media-player-press-and-hold`, capabilities `press-and-hold` and `media-player`, unfoldedcircle/remote-ui#127 |

## Context

ADR 0012 put press-and-hold of the remote entity behind the switch `UC_PRESS_AND_HOLD`, off by
default, because the Remote firmware sends a tap before the hold (unfoldedcircle/remote-ui#127).
That issue is closed since 2026-12-21. Firmware 2.15.0 does not have the fix.

The UC Rust integration library (`ucr-integration`) now also gives a media player a held button as
one hold and one release. The feature is named `press_and_hold` for both entities
(Integration API 0.22). The tap before the hold is expected to be the same for both entities. This
is not checked on a Remote yet.

## Decision

**`UC_PRESS_AND_HOLD` turns press-and-hold on for the remote entity and for the media player.**
With it on, both entities have the feature `press_and_hold`. A held media player command acts as
the same held command of the remote entity.

The rest of ADR 0012 stays in force: the exact values `1` and `true`, read once at the start, and
off by default.

Reason: a choice of the maintainer on 2026-12-22.

Alternatives considered:

- **A switch of its own for the media player.** Rejected: a second variable to document and to
  warn about, and more test cases, for the same firmware problem.
- **Always on for the media player.** Rejected: with a tap of the firmware, a held button does
  two things. ADR 0012 rejected this for the remote entity.
- **No press-and-hold for the media player.** Rejected: a user who maps a button to the media
  player gets no long press.

## Consequences

**Positive**

- One variable turns on every held button of the driver.
- One hold path in the device actor for both entities.

**Negative / costs**

- One entity cannot be tested with press-and-hold while the other has it off.
- A hold of one entity ends a hold of the other entity of the same Apple TV.
