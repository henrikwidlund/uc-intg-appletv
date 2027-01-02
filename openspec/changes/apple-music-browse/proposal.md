# Proposal

## Why

Users want to pick an album, a playlist or a song on the Remote and play it on the Apple TV. The
media browser of the driver shows only the apps and the Up Next queue. The Apple TV protocols do
not list the Apple Music catalog or the library of the user.

The Apple Music REST API lists both. It needs a MusicKit developer token, which needs a paid Apple
Developer Program membership. The maintainer has none. The maintainer chose on 2027-01-01 to build
this as a proof of concept that Unfolded Circle, or anyone with a membership, can try with their
own token. The code is written as if a token exists; it is not tested against the Apple Music API
by the maintainer.

The Python driver has the same feature in
[unfoldedcircle/integration-appletv#227](https://github.com/unfoldedcircle/integration-appletv/pull/227)
(open). It reads the token of the Apple Music web player, which Apple does not allow
([ADR 0026](../../../docs/adr/0026-the-driver-browses-the-apple-music-library-with-the-rest-api.md)).
This change uses the same browse scope and the same playback command, with the official tokens.

## What Changes

- The media browser gets an `Apple Music` folder when a developer token is set: top charts
  (playlists, albums, songs) of the catalog, and, after a sign-in, the library of the user
  (playlists, albums, artists, songs, recently added, recently played).
- The media player gets the `search_media` feature when a developer token is set. A search finds
  songs, albums, artists and playlists in the catalog, or in the library when it starts in a
  library folder.
- `play_media` with an Apple Music song, album or playlist replaces the queue of the Music app on
  the Apple TV and starts playback. The app on the screen does not change. A song of an album or
  a playlist starts the queue at that song. An artist cannot be played.
- A setup menu action `Apple Music developer token` stores the developer token. It is stored
  outside `config.json`, so it is not part of the backup. An empty field keeps it; a checkbox
  removes it.
- A setup menu action `Sign in to Apple Music` for an Apple TV shows a web address, as a text and
  as a QR code. The user opens it on a computer or a phone on the same network and signs in with
  their Apple ID. The page sends the Music User Token back to the driver, which stores it with the
  Apple TV. The page exists only while this setup step runs. For an Apple TV that is signed in,
  the action first offers a checkbox that removes the sign-in. Without a developer token the
  action stays for an Apple TV that is signed in, with only that checkbox.
- When Apple does not accept the Music User Token, the library folder shows one item that asks
  the user to sign in again. The catalog stays available.
- The driver never writes the developer token or the Music User Token in its log lines.
- ADR 0026 and ADR 0027 are updated in place. Both stay proposed: they are not accepted until a
  run with a real developer token works. New ADR 0039 (proposed) lets the search features follow
  the developer token; it supersedes part of ADR 0035.

## Capabilities

### New Capabilities

- `apple-music`: browse, search and play of the Apple Music catalog and library, the developer
  token, the sign-in and the Music User Token.

### Modified Capabilities

- `media-player`: the `search_media` feature and the search classes follow the developer token;
  browse has the `Apple Music` folder and can make requests to Apple; search no longer always
  answers 501.
  The feature order, the press-and-hold count and the rules for kept features name the search
  features; `am:` ids are not bundle ids.
- `setup-flow`: two new menu actions and their pages; the advanced menu lists the token action; a
  reset keeps the Music User Token of a matching device.
- `device-store`: the optional Music User Token of a device.
- `setup-backup-restore`: the backup has the Music User Tokens, not the developer token.
- `logging-and-diagnostics`: the driver does not log the two tokens; the trace of `tungstenite`
  has them.
- `driver-runtime`: a panic in the search handler is answered with an error.

## Impact

- Integration API messages: `browse_media` and `search_media` (entity command), `media_player`
  command `play_media`, entity change of `features` and the attribute `search_media_classes`,
  setup pages with a `password` field, a `checkbox` field and a `label` field, and a confirmation
  page with an image. No new message.
- Apple TV protocols: MRP `SendCommandMessage` with `PrepareForSetQueue` (58),
  `SetPlaybackQueue` (48) with `CommandOptions.systemAppPlaybackQueueData`, and
  `PlayItemInPlaybackQueue` for the start song, all sent by ratv (see Library, ratv). The format
  is not documented by Apple; it comes from a capture in PR 227 (iOS 27 to tvOS 27). The Music app
  plays in the background; the screen keeps the app it showed, which the maintainer wants.
- tvOS: seen on tvOS 27.3.1, Apple TV 4K, in ratv probe runs of 2027-01-01 (not committed): an
  album of 12 songs and a single song played; the Music app started when it was closed
  (`PrepareForSetQueue` 0.3 s, `SetPlaybackQueue` 0.8 s); a start at song N with the songs
  before it in the queue works with `PlayItemInPlaybackQueue`; an unknown song id gives handler
  status 2 and clears the queue. Not checked: playlists, songs of the library only, long lists,
  other tvOS versions. Details in ADR 0026, Probe results. See
  [ADR 0019](../../../docs/adr/0019-a-fix-for-an-unseen-apple-tv-case-waits-for-device-evidence.md).
- Apple Music REST API (`https://api.music.apple.com/v1/`): `storefronts/{storefront}`,
  `catalog/{storefront}/charts`,
  `catalog/{storefront}/search`, `catalog/{storefront}/{type}/{id}` with its `tracks` or
  `albums`, `me/storefront`, `me/library/{type}`, `me/library/search`,
  `me/library/recently-added`, `me/recent/played`. Not tested by the maintainer.
- MusicKit JS v3 from `https://js-cdn.music.apple.com/musickit/v3/musickit.js` on the sign-in
  page (`MusicKit.configure`, `authorize()`). Not tested by the maintainer.
- Library, ratv: a public call that plays given catalog songs in the Music app, with an optional
  album id and a start index. The ratv maintainer chose on 2027-01-01 to take it (ratv ADR 0052,
  which supersedes the song part of ratv ADR 0018). It is built: `AppleTv::play_apple_music_songs`
  (ratv `b79676c`, on `main` at `a0f1af7`). Task 4.4 moves the ratv pin to `a0f1af7` or later.
- Library, ucr-integration: its HTTP port serves only artwork. The driver opens its own port for
  the sign-in page while the sign-in runs. The library does not give the country of the Remote to
  a driver; the driver uses the storefront of the account, or the region of the Remote language.
  [unfoldedcircle/integration-rust-sdk#263](https://github.com/unfoldedcircle/integration-rust-sdk/issues/263)
  asks for the country of the Remote and for the `artist` and `album` search filter (task 1.4).
- Dependencies (approved by the maintainer on 2027-01-01). Licenses are as
  expected and not checked; task 1.1 checks each in the lock file, and `deny.toml` gets the ones
  it does not allow yet:
  - `reqwest` 0.13, default features off, feature `rustls-no-provider`, as ucr-integration uses
    it. MIT OR Apache-2.0.
  - `rustls` 0.23 with the `ring` provider, which the driver installs at start. `rustls`:
    Apache-2.0 OR ISC OR MIT.
  - `ring` as a direct dependency, for the provider and for random bytes (the sign-in nonce).
    Apache-2.0 AND ISC.
  - `webpki-roots`, the Mozilla root certificates compiled in (the Docker image has no CA files).
    CDLA-Permissive-2.0.
  - `hyper` 1 (`http1`, `server`), `hyper-util` and `http-body-util` as direct dependencies, for
    the sign-in page. The library already builds them. MIT.
  - `qrcodegen` 1.8, no features and no dependencies, for the QR code of the sign-in address
    (approved by the maintainer on 2027-01-02). MIT. The PNG of the code is written by the
    driver, with no crate.
  - No feature flag.
- `config.json` and backups: one new optional field of a device, `apple_music_user_token`. Files
  of earlier versions load unchanged. An earlier driver version keeps the field as an unknown
  field. A new file `apple_music.json` in the config folder holds the developer token; it is not
  in the backup. Not a breaking change. Entity ids and simple command names do not change.
- Code: `Cargo.toml`, `deny.toml`, `src/main.rs`, `src/config_store.rs`, a new module for the
  Apple Music API, the sign-in page and its QR code, `src/device/browse.rs`,
  `src/device/commands.rs`, `src/device/actor/mod.rs`, `src/device/mod.rs`,
  `src/driver/handlers.rs`, `src/entities/media_player.rs`, `src/setup/mod.rs`,
  `src/setup/pages.rs`, `locales/en_US.json`, `THIRD-PARTY-LICENSES.md`, and their tests.
- Test tools: `tools/remote-sim` checks the browse root with the new folder, and gets a step that
  plays one catalog song by id through the driver (no token needed).
- Docs: `README.md`, `docs/ARCHITECTURE.md`, `docs/development.md`, `docs/device-notes.md`,
  `CHANGELOG.md`, ADR 0026, ADR 0027, ADR 0039 and `docs/adr/README.md`.
