# ADR 0017 — A skip while paused is sent as a seek

|                |                                                             |
| -------------- | ----------------------------------------------------------- |
| **Status**     | Accepted                                                    |
| **Supersedes** | — (none)                                                    |
| **Date**       | 2026-12-20                                                  |
| **Deciders**   | uc-intg-appletv maintainers                                 |
| **Related**    | change `skip-while-paused-seeks`, capability `media-player`, ratv ADR 0038 |

## Context

In the Apple TV app on tvOS 27.2.1, the first skip after a pause from playing does nothing: the
Apple TV answers, but the position does not move. The MRP skip, the Companion skip and the Right
key all behave this way. Skips that follow less than about 4 s apart show no new position while
paused, so a held skip button and fast taps seem to do nothing; at play, the video jumps by all
of them. A seek always moves as the first command and ends this state. In the same app, a seek
while playing pauses the video.

ratv handles this in `AppleTv::skip` with the option `ClientOptions::seek_skips_while_paused`,
which is on by default (ratv ADR 0038).

## Decision

**The driver keeps the ratv option on.** While the item is paused, ratv sends a skip as a seek
to the position plus or minus the seconds, at least 0 and at most a known length. It does so
only when the position is known, MRP is open, the app lists the seek command and the app is not
in `ClientOptions::skip_only_apps`. Otherwise, and always while playing, it sends the skip.
Skips that follow each other fast build on the last seek target, so a held skip and fast taps
move on.

**The driver has no own copy of the rule.** It sends `AppleTv::skip` and `AppleTv::seek` for
every app.

Alternatives considered:

- **Keep the rule in the driver.** Rejected: only ratv sees the merged state, the position, the
  command list and every call that can move the position, so ratv can end the chain of seeks in
  the right places. Other ratv users get the fix too.
- **Turn the option off.** Rejected: skip while paused does not work in the Apple TV app then.

## Consequences

**Positive**

- Skip works while paused, also held, in the Apple TV app.
- No app list in the driver.

**Negative / costs**

- The app sometimes starts playback after a skip or seek while paused. The plain skip does this
  too, so the driver cannot avoid it.
- Apps in `skip_only_apps` of ratv, such as Disney+, keep the skip, also while paused.
- A position change made outside the driver, for example with the Siri Remote, within a few
  seconds of a skip can be overridden by the next skip, which builds on the last target.
