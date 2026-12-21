# ADR 0026 — The driver browses the user's Apple Music library with the Apple Music REST API

|                |                                                                          |
| -------------- | ------------------------------------------------------------------------ |
| **Status**     | Proposed. Accept with ADR 0027, after a probe works on a real Apple TV.  |
| **Supersedes** | — (none)                                                                 |
| **Date**       | 2026-12-21                                                               |
| **Deciders**   | uc-intg-appletv maintainers                                              |
| **Related**    | ADR 0004, ADR 0016, ADR 0019, ADR 0027, ratv ADR 0018, ratv ADR 0042   |

## Context

Users want to pick an album, a playlist or a song from their own Apple Music library on the Remote
and play it on the Apple TV. The Apple TV protocols (Companion, MRP) do not list the library.

The Apple Music REST API does: `GET https://api.music.apple.com/v1/me/library/songs`, and the same
for `albums`, `artists` and `playlists`. Each call needs two tokens:

- a **developer token** (`Authorization: Bearer`), see ADR 0027, and
- a **Music User Token** (`Music-User-Token` header), which each user gets once by signing in with
  MusicKit JS (`authorize()`) in a browser. It is valid for some months.

The developer token alone gives no access to a library.

ratv does not take this work. Tokens, user sign-in and library browse are not Apple TV protocol,
and ratv stays a generic Apple TV library (ADR 0004, ratv ADR 0042). ratv ADR 0018 also keeps
"play a given movie, show or song" out of ratv.

## Decision

**The driver reads the user's library with the Apple Music REST API and starts playback on the
Apple TV with ratv calls.**

- The driver stores the Music User Token like other credentials: never in a log, a debug text,
  an entity attribute or any other output of the driver, except the setup backup. It is part of
  the setup backup, like the pairing credentials, so a restore needs no new sign-in.
- The sign-in runs on a page that the driver serves on its own web server during setup, as Music
  Assistant does. The user opens the page on a computer or phone. The page loads MusicKit JS from
  Apple, calls `authorize()`, and sends the Music User Token back to the driver. No copy and paste
  is needed. The page exists only while a sign-in runs.
- When the Music User Token ends, browse shows an error that asks the user to run the setup again
  to sign in.
- Playback uses the Companion `open_url` call with a `music.apple.com` link, then the Select key.
  `open_url` only opens the page of the album. Select presses the focused Play button (see Probe
  results).
- Library data is used only for browse. It does not change the now playing state, which comes
  from the Apple TV only (ADR 0016).

Reason: a choice of the maintainer on 2026-12-21. This is the only API that Apple offers for the
library. It needs no change in ratv: `open_url` and the Select key are ratv calls.

Alternatives considered:

- **Decompile the Music app to find its private library calls, or reuse the token of the
  `music.apple.com` web player.** Rejected: the Music app is not in the iOS Simulator, so its calls
  are hard to study. Private calls still need Apple tokens. Reuse of the web player token breaks
  Apple's terms, and Apple can revoke it at any time.
- **Put library browse in ratv.** Rejected: see Context.

## Open questions for the probe

Ask the maintainer before each device run.

1. Answered, see Probe results.
2. Answered, see Probe results.
3. Another way to start playback: MRP `SetPlaybackQueue` (command 48) with `CommandOptions.systemAppPlaybackQueue`.
   Not tested, not needed so far.
4. Does the MusicKit JS sign-in work from the plain `http` page of the driver? Music Assistant
   does the same from plain `http` addresses on the local network.
5. The browse shows the library of the Apple ID that signed in on the sign-in page. The Apple TV
   plays with the Apple ID of its current user. Does an item play when these are two different
   Apple IDs?
6. An Apple TV can have several users, each with their own Apple ID and library. Does the driver keep
   one Music User Token for each user, so that each user can browse their own library? The Apple
   TV does not report its current user, but the driver can switch users (account select). Does the
   browse then use the token of the user that the driver switched to last, or does the user pick
   a library in the browse?
7. Can a computer or phone on the local network open a page that the driver serves when the driver
   runs on the Remote? How does the setup show the user the page address?
8. What does Apple's sign-in page (`authorize.music.apple.com`) show about the app and its owner?
   The page of the driver sets the app name (`app.name` in `MusicKit.configure`). Does Apple also
   show the name of the Apple Developer account that signed the developer token? This matters if
   another organization, for example Unfolded Circle, takes over the driver.

## Probe results

2026-12-21, remote-sim step `open_url`, one Apple TV with tvOS 27, nothing playing before:

- `open_url` with an album link opened the page of the album in Music. Nothing played in 10 s.
- MRP Play right after that failed (`handler status 2`), probably because no app was playing: the
  Apple TV reported no now playing app.
- About 5 s later, Music reported an item that is not in the album as stopped, probably the old
  queue. The Select key then started the album from track 1 within about 1 s, because the Play
  button had the focus.

Second run, same day, same album, with only `open_url` and then the Select key every 2 s:

- The first track of the album was paused before the run, left from the first run.
- The first Select, about 2 s after `open_url`, played the album from track 1. MRP Play was not
  needed.
- Because the same track was paused before, this run does not show whether Select pressed Play on
  the page or only resumed the paused track.

Still open: whether Select about 2 s after `open_url` starts an album that is not in the queue,
and whether the Play button always has the focus, for example for a playlist or a song link.

## Consequences

**Positive**

- Users can pick music from their own library on the Remote.
- ratv stays unchanged: `open_url` and the Select key are ratv calls.

**Negative / costs**

- Only the cloud library (Sync Library) is visible. Uploaded songs have no catalog ID
  (`playParams.catalogId`), so they may not play from a link.
- Library songs have no play count, date added or last played (gaps that users report in Apple's
  developer forums).
- Each user must sign in once, and again when the Music User Token ends.
- Playback depends on the screen: the Select key plays only when the Play button of the page has
  the focus. If the page is slow or the focus is elsewhere, the item may not play, or Select may do
  something else.
- The driver must keep one more secret, or one for each user (see open question 6).
- On a plain `http` page, the Music User Token goes once over the local network without
  encryption. A device that listens on that network during the sign-in can read it.
- If the Apple ID that signed in is not the Apple ID of the current user on the Apple TV, some
  items may not play.
