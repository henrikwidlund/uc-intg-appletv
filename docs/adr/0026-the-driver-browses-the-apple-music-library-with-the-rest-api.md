# ADR 0026 — The driver browses the Apple Music catalog and the user's library with the Apple Music REST API

|                |                                                                          |
| -------------- | ------------------------------------------------------------------------ |
| **Status**     | Proposed. Accept with ADR 0027, after a run with a real developer token. |
| **Supersedes** | — (none)                                                                 |
| **Date**       | 2026-12-21                                                               |
| **Updated**    | 2027-01-01: catalog and search, playback with `SetPlaybackQueue`.        |
| **Deciders**   | uc-intg-appletv maintainers                                              |
| **Related**    | change `apple-music-browse`, ADR 0004, ADR 0016, ADR 0019, ADR 0027, [ADR 0039](0039-the-search-features-follow-the-apple-music-developer-token.md), ratv ADR 0018, ratv ADR 0042 |

## Context

Users want to pick an album, a playlist or a song from their own Apple Music library on the Remote
and play it on the Apple TV. The Apple TV protocols (Companion, MRP) do not list the library.

The Apple Music REST API does: `GET https://api.music.apple.com/v1/me/library/songs`, and the same
for `albums`, `artists` and `playlists`. Each call needs two tokens:

- a **developer token** (`Authorization: Bearer`), see ADR 0027, and
- a **Music User Token** (`Music-User-Token` header), which each user gets once by signing in with
  MusicKit JS (`authorize()`) in a browser. It is valid for some months.

The developer token alone gives no access to a library.

ratv does not take the browse work. Tokens, user sign-in and library browse are not Apple TV
protocol, and ratv stays a generic Apple TV library (ADR 0004, ratv ADR 0042). ratv ADR 0018 kept
"play a given movie, show or song" out of ratv; on 2027-01-01 the ratv maintainer chose to take
the song part (see Decision).

## Decision

**The driver reads the Apple Music catalog and the user's library with the Apple Music REST API
and starts playback on the Apple TV with the MRP command `SetPlaybackQueue`.**

- Scope: the top charts and the search of the catalog, and the library of the user (playlists,
  albums, artists, songs, recently added, recently played). The catalog needs only the developer
  token.
- The driver stores the Music User Token like other credentials: never in a log, a debug text,
  an entity attribute or any other output of the driver, except the setup backup and the trace of
  `tungstenite` (capability `logging-and-diagnostics`). It is part of
  the setup backup, like the pairing credentials, so a restore needs no new sign-in.
- The sign-in runs on a page that the driver serves during setup, as Music Assistant does. The
  user opens the page on a computer or phone. The page loads MusicKit JS from Apple, calls
  `authorize()`, and sends the Music User Token back to the driver. No copy and paste is needed.
  The page exists only while a sign-in runs, on its own port of the driver. The setup shows its
  address as a text and as a QR code.
- When the Music User Token ends, browse shows an item that asks the user to sign in again. The
  catalog stays available.
- Playback sends the MRP commands `PrepareForSetQueue` and `SetPlaybackQueue` with a queue of
  catalog song ids (`CommandOptions.systemAppPlaybackQueueData`). ratv builds and sends the
  command with a public call that takes catalog song ids, an optional album id and a start index
  (a ratv change of 2027-01-01 that supersedes the song part of ratv
  [ADR 0018](https://github.com/henrikwidlund/ratv/blob/main/docs/adr/0018-scope-is-a-remote-control-with-a-display.md)). Apple does not
  document the format; it comes from a capture in the Python driver
  ([unfoldedcircle/integration-appletv#227](https://github.com/unfoldedcircle/integration-appletv/pull/227)). The Apple TV plays
  with its own Apple Music account. The queue command needs no token; the song list of an album
  or a playlist needs the developer token. The Music app plays in the background;
  the app on the screen does not change, which the maintainer wants.
- Library data is used only for browse. It does not change the now playing state, which comes
  from the Apple TV only (ADR 0016).

Reason: a choice of the maintainer on 2026-12-21, with the scope and the playback changed on
2027-01-01. The REST API is the only API that Apple offers for the library and the catalog. Apple
offers no way to start an item on an Apple TV from another device: MusicKit plays only on the
device that runs the app. `SetPlaybackQueue` starts a given song without the screen and worked in
a ratv probe (see Probe results). ratv takes the command, because it is Apple TV protocol.

The first version is a proof of concept: the maintainer has no Apple Developer account, so the
REST API and the sign-in are not tested by the maintainer.

Alternatives considered:

- **Companion `open_url` with a `music.apple.com` link, then the Select key.** Rejected on
  2027-01-01: it depends on the focus of the screen, cannot start at a given song, and was not
  probed for playlists and songs (see Probe results of 2026-12-21).

- **Decompile the Music app to find its private library calls, or reuse the token of the
  `music.apple.com` web player.** Rejected: the Music app is not in the iOS Simulator, so its calls
  are hard to study. Private calls still need Apple tokens. Reuse of the web player token breaks
  Apple's terms, and Apple can revoke it at any time.
- **Put library browse in ratv.** Rejected: see Context.

## Open questions for the probe

Ask the maintainer before each device run.

1. Answered, see Probe results.
2. Answered, see Probe results.
3. Answered: MRP `SetPlaybackQueue` with `systemAppPlaybackQueueData` works, also when the Music
   app is not running, see Probe results of 2027-01-01. The typed
   `CommandOptions.systemAppPlaybackQueue` was never sent and is not needed.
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
7. Answered by the maintainer: a computer or phone on the local network can open a port of a
   driver that runs on the Remote. The setup shows the address of the page as a text and as a QR
   code.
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

2027-01-01, ratv probe (not committed), tvOS 27.3.1, Apple TV 4K, Music app running, another app
playing:

- `PrepareForSetQueue` answered in 0.1 s, `SetPlaybackQueue` in 1.2 s, both with send error 0
  and handler status 0. The queue had the 12 catalog song ids and the catalog id of one album,
  in the form of the Python driver.
- Music played the album from track 1 in the background. The screen stayed on the other app,
  whose playback paused. The now playing state showed the right artist, title and album.

More ratv probe runs the same day, same Apple TV:

- A single song without an album id plays. The album id is optional.
- Songs 6 to 12 with the album id start at song 6, but `Previous` cannot reach songs 1 to 5.
- The queue with `PQip` false, then `PlayItemInPlaybackQueue` for song N, then Play, starts at
  song N with the songs before it in the queue. This is the start index.
- An unknown song id gives handler status 2; the Music app stops and its old queue is gone.
- With the Music app closed in the app switcher: `PrepareForSetQueue` 0.3 s, `SetPlaybackQueue`
  0.8 s, and song 1 played.
- Not checked: playlists, songs of the library only, long lists (more than 12 songs), an Apple TV
  after a restart.

2027-01-02, remote-sim step `apple_music_play`, the same Apple TV, one catalog song through the
driver (`play_media` with `am:song:<id>`, no developer token):

- Music app not running, nothing playing before: `play_media` answered 200 in 5 ms, and the song
  played in Music about 1 s later. The screen kept its app.
- Music app running with the same song paused: `play_media` answered 200 in 1 ms, and the song
  played about 1 s later. The screen kept its app. Because the same song was paused before, this
  run does not show whether the queue was replaced or the paused song only resumed.
- Music app playing another song: `play_media` answered 200 in 1 ms, and the new song played
  about 1 s later in place of the other song. The screen kept its app.
- With Music paused on another song, song id `1440857781` gave "Not supported: The app did not
  run the command" in the driver log, and nothing new played. The cause is not known.

## Consequences

**Positive**

- Users can pick music from the catalog and from their own library on the Remote.
- The queue command lives in ratv, with the other Apple TV protocol work; the driver only reads
  the songs from Apple and passes their ids.
- The queue command needs no token and no look at the screen; a single song plays without any
  token.

**Negative / costs**

- Only the cloud library (Sync Library) is visible. Uploaded songs have no catalog ID
  (`playParams.catalogId`), so they are left out of browse: the queue takes catalog ids only.
- Library songs have no play count, date added or last played (gaps that users report in Apple's
  developer forums).
- Each user must sign in once, and again when the Music User Token ends.
- Playback depends on a format that Apple does not document. A tvOS update can break it; browse
  still works then.
- The sign-in needs a second port of the driver for some minutes.
- The driver must keep one more secret, or one for each user (see open question 6).
- On a plain `http` page, the Music User Token goes once over the local network without
  encryption. A device that listens on that network during the sign-in can read it.
- If the Apple ID that signed in is not the Apple ID of the current user on the Apple TV, some
  items may not play.
