# ADR 0012 — Press-and-hold is off by default and turned on with `UC_PRESS_AND_HOLD`

|                |                                                                                 |
| -------------- | ------------------------------------------------------------------------------- |
| **Status**     | Accepted                                                                        |
| **Supersedes** | — (none)                                                                        |
| **Date**       | 2026-12-19                                                                      |
| **Deciders**   | uc-intg-appletv maintainers                                                     |
| **Related**    | change `remote-commands`, capability `press-and-hold`, PR #34 (`649f583`), PR #31 (`d4bc42d`), unfoldedcircle/remote-ui#127 |

## Context

Without press-and-hold, the Remote sends a held button as a stream of `send_cmd` with
`repeat: 4`. The driver runs each of them once, so a held d-pad key moves step by step, and a
held fast forward sends its begin again and again and has no end at the release. The Apple TV
remote has real long presses: a key stays down until it is let go.

The UC Rust integration library (`ucr-integration`) can give a remote entity with the feature
`stop_send` a held button as one hold and one release. The port to the library (`d4bc42d`, PR #31)
did not use it, and `stop_send` was answered with 501.

The Remote firmware still sends a tap at the press of a physical button, before the hold
(unfoldedcircle/remote-ui#127, open). With press-and-hold on, a held Select therefore first
selects once and then gets a long press, and a held Back first goes back once.

The decision and the reason for the default are recorded in `649f583` (PR #34). The sources of
the other reasons are given with the alternatives below.

## Decision

**The driver supports press-and-hold, behind the switch `UC_PRESS_AND_HOLD`, and the switch
is off by default** (`649f583`, PR #34).

1. The switch is on only for the exact values `1` and `true`, read once at the start. With it
   on, the remote entity has the feature `stop_send`.
2. A held key with a long press on the Apple TV remote (cursor keys, Select, Back, Home,
   Play/Pause key) goes down at the hold and up at the release. Fast forward and rewind begin
   at the hold and end at the release. Volume and skip repeat until the release. Each other
   command runs once.
3. The driver makes sure that every key down and every fast forward or rewind ends, also after
   a lost connection, because tvOS keeps them until the same pairing ends them. The exceptions
   are the known limits in capability `press-and-hold`, for example a silent loss of the
   connection while only MRP is open.
4. Without the switch the behavior is as before: `stop_send` gives 501, and the `repeat: 4`
   rule stays in both modes.
5. The default is meant to change when remote-ui#127 is fixed. That change needs a new ADR
   that supersedes this one.

Alternatives considered:

- **No `stop_send` at all**, as the port to the library (`d4bc42d`, PR #31) had it: a held button
  stays a stream of taps. The port left it out; the maintainer (2026-12-12): "that feature as far as
  i know is not used on the remotes yet". Rejected: users cannot use real long presses. On
  2026-12-05 the maintainer passed on a user request for a long press of Play/Pause, which opens a
  context menu in an app. Reason (reconstructed), also: testers cannot use them either, and a held
  fast forward has no end at the release.
- **On by default.** Rejected: with the extra tap of the firmware, a held button does two
  things, which a user sees as a bug.
- **No press-and-hold until the firmware is fixed.** Rejected: the code and its device tests
  can be done and checked now, and users who test can turn it on. The maintainer (2026-12-17): "i
  think we should look at it now, so that we know it will work when the firmware supports it".
- **Keep the code on its own branch, not merged until the firmware fix.** A choice of 2026-12-17
  took the switch that is off by default over this: the branch must be rebased at each change,
  which is easy to forget.

## Consequences

**Positive**

- Testers, and users who test, can use real long presses today, with one variable.
- The default behavior does not change for anyone.

**Negative / costs**

- Two code paths for held buttons stay until the default changes.
- The handling of lost key ups and seek ends adds state to the device actor (lost ends, the
  wake rule for Back and Home while the Apple TV is asleep) that must stay correct for every
  exit of a hold.
