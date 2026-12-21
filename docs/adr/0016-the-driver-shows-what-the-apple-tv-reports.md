# ADR 0016 — The driver shows what the Apple TV reports and does not hide or invent media data

|                |                                                                                            |
| -------------- | ------------------------------------------------------------------------------------------ |
| **Status**     | Accepted                                                                                   |
| **Supersedes** | — (none)                                                                                   |
| **Date**       | 2026-12-19                                                                                 |
| **Deciders**   | uc-intg-appletv maintainers                                                                |
| **Related**    | change `media-player`, change `entities`, capability `media-artwork`, `f41c48b`, `fb7d74b` |

## Context

The media player, the selects and the sensors show the state of the Apple TV. Sometimes the
Apple TV reports a state that looks wrong to a user, and sometimes a value looks like it could be
missing. The driver could hide such a state, or fill in a value of its own.

Two cases were found in device tests and reviews:

- When an album in the Music app ends, the Apple TV reports track 1 of the album, paused at
  0:00. The Remote then shows the album, the length of the track and a progress bar that does not
  move. `stop` does not clear it.
- A review asked for a fallback name, such as the bundle id, for an app with an empty name in
  the app list, the source list and browse.

The decisions on both cases were made in tests and reviews and were not written in a commit or
pull request. Their sources are given below.

The driver does clear now playing in two cases where the Apple TV keeps an old item: when the Apple
TV reports that no app has media controls (the Home Screen), and when it wakes from sleep with an
item that does not play (`f41c48b`). Both are rules of the driver on a signal of the Apple TV (media
control flags, a wake from sleep), applied to every app. Capability `device-state-sync` specifies
both. A choice of 2026-12-05 added the wake clear: the Apple TV wakes to the Home Screen but can
keep a paused item, and no protocol tells the two apart.

## Decision

**The driver shows the media state that the Apple TV reports.** It does not hide an item, a
state or a value because it looks wrong, and it does not add media data that the Apple TV did
not send. The album end shows track 1 paused at 0:00, as the Apple TV reports it.

**An app name is shown as the Apple TV gives it.** Apps in the app list of the Apple TV always
have a name, so the driver has no fallback for an empty app name. When two entries of a select
have the same name, the later ones get ` (2)`, ` (3)` and so on, so that each entry can be chosen
(capability `selects-and-sensors`). The source and sound mode lists of the media player use the
same names.

**The driver clears or replaces a value only on a signal of the Apple TV**, such as the media
control flags, the power state or a new item, and only by a rule that it applies to every app.

**An image that the Apple TV sent for an earlier item may stay or come back**, by the rules of
capability `media-artwork`, for every app: the image of the item before stays while the new image
loads and after a short item, and an image seen before for the same item shows while MRP is not
connected or a fetch finds no image. These images come from the Apple TV, so the driver does not
invent them.

Labels for list entries that the Apple TV does not name are not media data: a language track
without a name is `Track <n>`, a chapter without a title `Chapter <n>`, and an Up Next item
without title and artist `Unknown`, so that each entry can be chosen. A label that is already in
the list gets ` (2)`, ` (3)` and so on, as a name does. The app name as the title when nothing
plays (`fb7d74b`) is a value of the Apple TV as well: the name of the current app.

Alternatives considered:

- **Hide a paused item at position 0 after the last track.** Rejected: the driver cannot tell
  an album end from a user who paused at the start of a track, and the Remote would then differ
  from the Apple TV screen. The maintainer agreed (2026-12-09): "yes, we leave this, apple tv
  behavior". Reason (reconstructed), also: a rule for one app can break another.
- **Use the bundle id as the name of an app without a name.** Rejected: the case does not occur,
  so the fallback would be code that never runs. The maintainer (2026-12-14): "not possible, apps
  must have names".

## Consequences

**Positive**

- The Remote shows what the Apple TV reports. A developer who finds an odd value can look for
  its cause on the Apple TV or in the app, not in a rule of the driver.
- No app-specific rules in the driver that can break with a new app or tvOS version.

**Negative / costs**

- Some states of the Apple TV look odd on the Remote, for example the paused first track after an
  album end. It stays until the Apple TV reports another state.
- The values that the Apple TV does not report stay as the driver set them: the app opened
  through the driver and the account chosen through the driver. The opened app ends only by the
  rules of capability `selects-and-sensors`. The README lists these under the known limits.
