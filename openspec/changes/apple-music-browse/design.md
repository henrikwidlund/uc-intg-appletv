# Design

## Context

See proposal.md - Why. This is a proof of concept: the maintainer has no Apple Developer
account, so the Apple Music API, the developer token and the sign-in are written from Apple's
documentation and from the Python driver
([unfoldedcircle/integration-appletv#227](https://github.com/unfoldedcircle/integration-appletv/pull/227)),
not tested. The queue command was seen on a device in ratv probes (see proposal.md - Impact), and
ratv takes it as a public call (see D6).

### Current State Analysis (commit `350dc2c`)

- Browse: `MediaBrowser for MediaPlayerHandler` (`src/driver/handlers.rs:74`) sends
  `DeviceMsg::Browse` (`src/device/mod.rs:283`, `:325`) to the actor. The actor answers at once
  from its snapshot (`src/device/actor/mod.rs:853-854`, `browse::browse`). `src/device/browse.rs`
  has the root with 2 directories, `apps` and `up_next`, and no I/O.
- The library runs each browse with a deadline of the command timeout, 10 s by default, and
  answers 408 after it (ucr-integration `media.rs:835-851`). The driver does not change the
  timeout.
- Search: not implemented. The library default answers 501. The entity sets
  `with_stable_ids(Always, Never)` (`src/entities/media_player.rs:197`). `FEATURES`
  (`src/entities/media_player.rs:67`) has no `SearchMedia`. Runtime features are the switches of
  `MediaFeatures` (`src/entities/media_player.rs:115`), sent by the actor when they change. ADR
  0035 says that a feature changes only when the Apple TV reports its value.
- Play: `play_media` (`src/device/commands.rs:358`) knows `queue:` and `app:` ids. Commands run in
  the command lane of the actor in order; a command that waited more than 10 s is not sent (ADR
  0011). The id is checked when the command runs, after the OK answer.
- The actor can run a future and handle its output on the actor: `Ctx::spawn`
  (`src/device/actor/ctx.rs:181`; the future need not be `Send`).
- MRP: the actor holds `AppleTv`; `tv.mrp()` gives `ratv::mrp::Client`. The call to play given
  songs is `AppleTv::play_apple_music_songs` (ratv `a0f1af7`, pinned with task 4.4).
- Store: `DeviceConfig` (`src/config_store.rs:40`) is what `config.json` and the backup hold;
  every field is in the backup. The type `AirplayPassword` (`src/config_store.rs:115`) is the
  pattern for a secret field. No driver-level setting file exists.
- Setup: own menu actions in `menu_actions()` (`src/setup/mod.rs:1106`), read each time the
  menu shows. `SetupUi::wait_for(page, work)` shows a page while a `Send` future runs and drops it
  when the setup is aborted.
- Web: the library HTTP port answers only artwork (ucr-integration `transport/http.rs:225-232`);
  a driver cannot add a route. The driver runs no listener of its own.
- Country: the library gives drivers only the Remote language (`RemoteInfo::language`, for
  example `de_CH`); it has no country for drivers.
- HTTPS: no HTTP client, no rustls in the driver. ucr-integration uses `reqwest` 0.13 with
  `rustls-no-provider` for its optional artwork download, and notes that such a client "cannot be
  created on a system without root certificates" (ucr-integration `artwork/download.rs:138-140`).
  The Docker image is `FROM scratch` (no CA files).
- remote-sim: the `browse` step expects the root `["apps","up_next"]` and the total 2.

## Goals / Non-Goals

Goals: the behavior in the specs; code that Unfolded Circle can run with their own developer
token; clear errors when a token is missing or refused.

Non-Goals:

- Getting the developer token by a secure store or a CI build (ADR 0027 options A and B).
- Several Apple IDs on one Apple TV (ADR 0026 question 6): one Music User Token per Apple TV.
- Radio stations, music videos, stations of an artist, play of an artist.
- Any Apple Music data in the now playing state (ADR 0016).
- Bringing the Music app to the front. The Music app plays in the background; the maintainer
  wants the screen to keep its app.
- Building the MRP queue command in the driver. ratv builds it (D6).

Chosen differences from PR 227, besides those named in the decisions: no storefront setting for
each device (D7: from the account or the Remote language, not from `country_code`); the Music
User Token is checked every 10 minutes, not every hour (D7); a request has 8 s, not 10 s (D4);
a start song keeps the songs before it in the queue, a song in a container is named by its
catalog id, and there are no library song ids and no song lookup (D5, D6); a token with a line
break inside is refused, not joined (D3); no `Enable Apple Music` setting for each device (the
stored developer token turns it on); no `artist` and `album` search filter, and a search total
only on a first page without more (D4).

## Decisions

### D1. A module `src/apple_music/` with six parts

- `api.rs`: the REST client. Request builders and response parsers are pure functions over
  bytes, so the unit tests need no network. A thin async part sends the requests.
- `browse.rs`: the pages of browse and search, and the requests of one browse or search with
  their shared deadline. The actor keeps what Apple said about the Music User
  Token (`src/device/actor/music.rs`).
- `ids.rs`: media ids, parse and format.
- `qr.rs`: the QR code of the sign-in address as a PNG image (D8).
- `sign_in.rs`: the sign-in listener and its page.
- `token.rs`: the developer token, the Music User Token, the file `apple_music.json`, and the
  character check.

Alternative: put it in `src/device/browse.rs` and `src/device/commands.rs`. Rejected: those stay
free of I/O and of Apple Music details.

### D2. Browse and search run on the actor with `Ctx::spawn`; play runs in the command lane

Browse and search of `am:` ids go to the actor as today. The actor starts the work with
`Ctx::spawn` and answers from its callback. The actor owns the Music User Token of its device,
the storefront it learned and the MRP client, so no other task needs them.

- A browse of `root` is answered at once, as today. With a developer token the answer adds
  `Apple Music` with no request.
- Search: a new `DeviceMsg::Search`, the same way as browse. The handler implements `search` of
  the library media trait.
- Budget: all requests of one browse or search share one deadline of 8 s, below the library
  deadline of 10 s, so the Remote gets the 503 of the spec and not the 408 of the library. When a
  page that needs several requests (D4) reaches the deadline, the browse or the search gets 503;
  no part of the page is sent.
- Bound: at most 4 browses and searches of Apple Music for each device at a time. A 5th gets 503
  with `Apple Music is busy`. The deadline ends each task, so the count goes down by itself, also
  when the library has already answered the Remote.

Play of an `am:` id is a command of the command lane (ADR 0011), as other ids are: answered OK,
then run in order, and it waits for a connect as other commands do. Its run reads the songs of
an album or a playlist from Apple (at most 8 s, D6), then calls ratv. ratv sets no overall limit
on its call (`AppleTv::play_apple_music_songs` at `a0f1af7`), and the driver sets none either.
Each MRP request of the call has the ratv client timeout (5 s by default,
`ClientOptions::timeout`). The call waits up to about 5.7 s between its steps, and ratv saw it
take 0.3 s to about 4 s, and about 2.6 s right after a restart of the Apple TV. A ratv timeout
ends the call, fails the play, and counts toward `Three timeouts in 60 s` as other MRP timeouts
do. The end of the song read and other Apple errors are no command timeout of the Apple TV:
they do not count for the living `Three timeouts in 60 s connect again or close`
(`src/device/actor/mod.rs:99-100`). The play has its own error type beside `ratv::Error`
(`CallError` in `src/device/commands.rs`), and only its ratv part goes to `timed_out`. The
ADR 0011 bound of 10 s (`COMMAND_MAX_WAIT`) counts from the time a command was queued
(`src/device/actor/run.rs:679`), so a command queued behind a play waits for the whole play and
is dropped when that takes more than 10 s with its own wait: after a slow song read, or a slow
Apple TV. The drop is logged with the reason `waited too long` (`src/device/actor/run.rs:886`).
The user then presses the key again. The proof of concept accepts this; a play of a single song
has no read.

Alternative for play: read the songs outside the lane, then queue the play. Rejected by the
maintainer: play and pause could change their order.

### D3. The developer token is one value for the driver

`token.rs` loads `apple_music.json` at start: `{"developer_token": "<token>"}`. The setup writes
it with the library `ConfigStore` (atomic write, as `config.json`). The value goes to each actor
by a `tokio::sync::watch` channel. A change sets the `search` switch of `MediaFeatures`, and the
actor sends the new definition as for other feature changes, also while the Apple TV is not
connected. This is the exception to ADR 0035 that ADR 0039 records. `MediaFeatures::ALL` is a
`const` (`src/entities/media_player.rs:130`); the entity at start gets `ALL` with `search` set
from the stored token, because the entity is built before the first connect, and `next()` keeps
`search` as it is. A device that was given up after too many panics has no actor; its entity
gets the current search features at its next start. `search_media_classes` always has
`directory`, also without a sign-in (PR 227 adds it only with a Music User Token): so a sign-in
does not change the entity, and a library search without a Music User Token goes to the catalog
(spec).

The file name is new. README notes that `settings.json` was an old name; `apple_music.json` does
not clash. PR 227 writes a file of the same name with other keys (`token`, `storefront`) in the
folder of the Python driver; a copy of such a file has no `developer_token`, so it gives no token
and the warning of the spec.

The token is not parsed as a JWT. Its end time is Apple's business: a 401 is the signal (spec:
`A developer token that Apple does not accept`).

Character check for both tokens: 1 to 4096 visible ASCII characters (`!` to `~`) without `"`,
`'`, `<`, `>` and `\`, after the white space at the start and the end, and a `Bearer ` (any
case) at the start (a token copied with its header), are removed. A token with a line break
inside is refused, not joined. The same check runs on a value read from `config.json` or
`apple_music.json`. A JWT (base64url and `.`) and the Music User Tokens seen in PR 227 fit; not
checked for every Music User Token. This keeps a token safe in a header value and in the sign-in
page.

Alternative: an environment variable. Rejected by the maintainer: setting only (ADR 0027
rule 6).

### D4. HTTPS with `reqwest`, rustls and compiled-in roots

- `reqwest` 0.13, `default-features = false`, feature `rustls-no-provider`, as the library uses
  it. `webpki-roots` as a direct dependency: the client gets these roots and no platform
  verifier, so it builds without CA files (Docker `FROM scratch`, the Remote). The exact builder
  call is checked in task 1.1; a unit test builds the client.
- `main` installs `rustls::crypto::ring::default_provider()` before the library starts, so a
  later library feature that needs a provider finds it.
- One `reqwest::Client` for the driver, built once at start, shared by the actors (it is a
  handle). When it cannot be built, the driver logs an error and runs without Apple Music: browse
  shows no `Apple Music` folder and search stays off, as without a token. The specs do not name
  this case (their "while a token is stored" assumes a client); with compiled-in roots it is not
  expected to happen. The provider install fails only when a provider is already installed,
  which is then used.
- No redirects (`redirect::Policy::none()`, as the library artwork client at
  `artwork/download.rs:158`), so no header leaves Apple's host; a 3xx is another status (503).
- Time limits: connect 5 s, each request 8 s, and the shared deadline of D2. A response body over
  2 MiB is refused (read in chunks, stop at the limit). Only `GET` with a JSON answer.
- Headers: `Authorization: Bearer <developer token>`, and `Music-User-Token` only on `/v1/me/`
  paths, so a refused user token does not break the catalog. Both header values are marked
  sensitive.
- Status: 401 on any path means the developer token; 403 on a `/v1/me/` path means the Music User
  Token; 404 on a list or a search means an empty page (PR 227 does the same); 404 on an item
  lookup is 404.
- Page sizes for each request (from PR 227, not checked against Apple docs): library lists and
  tracks 100; charts, search, recently added and the albums of an artist 25; recently played 10.
  A browse page fills its limit with several requests, at most 10, in order, until the limit or
  the end. At the deadline the whole browse gets 503 (D2).
- Total of a page: `meta.total` when Apple gives it; else, at the end of the list (no `next`),
  offset plus count; else none (charts have no `meta.total`, so `Top albums` has a total only on
  its last page).
- Search, as PR 227: `per_kind = max(1, min(25, limit / kinds))`, where `limit` is the page
  limit; one request asks Apple for all kinds (`types=songs,albums,...`, with the prefix
  `library-` for each kind in a library search) with the limit
  `per_kind`, which Apple applies to each kind, and the offset `per_kind * (page - 1)`.
  The results are joined in the order songs, albums, artists, playlists and cut to the page
  limit. The total is `count` on page 1 when no kind has `next` and the join was not cut, else
  none: an earlier page can hold fewer than `limit` items (`per_kind` for each kind), so PR
  227's `limit * (page - 1) + count` can be too big. The
  query is the search text with white space at both ends removed; the 2-character minimum counts
  that text. PR 227 also adds the `artist` and `album` filter values; the library passes only
  `media_classes` (ucr-integration `media.rs:352-365`, `:643-646`), so the driver has no such
  filter (asked in
  [unfoldedcircle/integration-rust-sdk#263](https://github.com/unfoldedcircle/integration-rust-sdk/issues/263)).
- The response types are small `serde` structs with only the fields used (`data`, `next`,
  `meta.total`, `results`, and in `attributes` `name`, `artistName`, `curatorName`, `albumName`,
  `durationInMillis`, `artwork.url`, `playParams.catalogId`, `playParams.id`). An answer that does
  not match them, or a `data` without the item, is an error: 503 and a warning (spec `Other Apple
  Music errors`).
- The catalog id of a song: `playParams.catalogId`, else `playParams.id` when the resource is a
  catalog song; only digits count. A song without `playParams` has none and is left out (D5).
- Item texts, as PR 227: title is `name` (`---` when Apple gives none or an empty one,
  since the library drops an item with an empty title), subtitle is `artistName`,
  else `curatorName` for a playlist; the item fields `artist` and `album` (`albumName`) are set
  when known. Each text is cut to 255 characters, at a character border. The library cuts too
  (`MAX_TEXT`), but logs a warning for each cut; the driver cut keeps those lines out. Tests do
  not check the library cut.
- Paths: `/v1/storefronts/{sf}` (check of the developer token), `/v1/me/storefront`,
  `/v1/catalog/{sf}/charts`, `/v1/catalog/{sf}/search`, `/v1/catalog/{sf}/{type}/{id}` with
  `/tracks` or `/albums`, `/v1/me/library/{type}`, `/v1/me/library/{type}/{id}` with `/tracks` or
  `/albums`, `/v1/me/library/search`, `/v1/me/library/recently-added`, `/v1/me/recent/played`.

Alternative: `hyper-util` client with `hyper-rustls`. Rejected by the maintainer: reqwest as the
library uses it.

### D5. Media ids

All Apple Music ids start with `am:`. A library id starts with `l.`, `p.`, `i.` or `r.`; any
other id is a catalog id (catalog playlists have ids like `pl.<hex>`, albums and songs digits). A
song that is played needs a catalog id of digits.

| Id                       | Item                                                        |
| ------------------------ | ----------------------------------------------------------- |
| `am:`                    | the `Apple Music` directory                                 |
| `am:lib/<folder>`        | `playlists`, `albums`, `artists`, `songs`, `added`, `played` |
| `am:top/<folder>`        | `playlists`, `albums`, `songs`                              |
| `am:<kind>:<id>`         | `album`, `playlist`, `artist`, `song`                       |
| `am:<kind>:<id>/<song>`  | a song of an album or a playlist, `<song>` its catalog id   |
| `am:signin`              | the item `Sign in to Apple Music again`                     |

Media class and type: `am:` has the class `directory`. A folder has the class of what it holds:
`Playlists` and `Top playlists` `playlist`, `Albums` and `Top albums` `album`, `Artists`
`artist`, `Songs` and `Top songs` `track`; `Recently added` and `Recently played` have
`directory`. An item has the class of its kind (`album`, `playlist`, `artist`, `track`). The
media type, as PR 227, is the same word for a folder of one kind and for an item (`album`,
`playlist`, `artist`, `track`), and `music` for `am:` and the two recent folders. `am:` and the
folders can be searched: a search from `am:` is a catalog search. Items themselves cannot be
searched. `am:signin` cannot be browsed or played: both give `Unknown media_id`. A song id
(`am:song:<id>` or `am:<kind>:<id>/<song>`) cannot be browsed: 404 `Unknown media_id`. A song
id must be digits; a library song id (`i.`) is never made.

`<song>` is always the catalog id of the song (`playParams.catalogId` in a library list). A song
item alone carries it too, so its play needs no request and no developer token. An id is at most
255 characters and each id part starts with an ASCII letter or digit and has only ASCII letters,
digits, `.`, `_` and `-` (as PR 227), so `.` and `..` cannot change a URL path; anything else
is `Unknown media_id`. The allowed characters of library ids are from PR 227, not checked against
Apple.

Only resources of the kinds `songs`, `albums`, `artists` and `playlists` (with or without the
`library-` prefix) become items; a music video, a station or any other kind is left out of
browse, of search and of the song list of a play, as PR 227 does. So a page can show fewer items
than Apple counts.

### D6. Play with the ratv call

ratv has a public call that plays given catalog songs in the Music app, with an optional album id
and a start index (`AppleTv::play_apple_music_songs`, ratv `b79676c`, on `main` at `a0f1af7`,
ratv ADR 0052). It sends `PrepareForSetQueue` and `SetPlaybackQueue` in the form of PR 227, with
the start index by `PlayItemInPlaybackQueue` (ratv probe facts in proposal.md - Impact). Task 4.4
moves the ratv pin to `a0f1af7` or later; the driver builds no queue data.

The driver part of a play:

- A song alone: the catalog id from the media id, start index 0.
- An album or a playlist: the songs from `…/tracks` in pages of 100, at most 500 songs, at most
  8 s. This needs the developer token, and for a library item the Music User Token; the errors
  and their texts are in the spec (`Errors while the songs of a play are read`). They are
  `ServiceError`s of the kinds the command lane knows, so the living log rules apply: `not run`
  at info for `Not supported` and `Not found`, `failed` at warning for `Service unavailable`.
  Songs without a catalog id are left out and counted in a debug line. The start song is the
  index of the first song whose catalog id is `<song>` (a song twice in a playlist starts at its
  first place, as PR 227). When it is not in the list, that catalog id is
  played alone. When the time ends, the songs read so far are played, or `Service unavailable:
  Apple Music could not be reached` (warning) when there are none. A 404 on a page of
  `…/tracks` is the end of the list (D4), also on the first page, so an empty or a missing
  playlist gives `No song can be played` (as PR 227). Any other failed request (401, 403,
  another status, network) gives `Apple Music answered <status>` or `Apple Music could not be
  reached`, and nothing plays.
- A play whose first call is not sent (no connection) is sent once more by the living rule
  (`A command that was not sent is sent once more`). The song read runs before the ratv call, so
  the run of the second try reads the songs again; the 10 s since the command came still apply.
- A catalog album passes its catalog id as the album id. A library album (`l.`) and a playlist
  pass none.
- The errors of the ratv call map as other MRP commands do (`src/errors.rs:180-185`): a handler
  status that is not 0 (`ratv::Error::CommandFailed`) is `Not supported: The app did not run the
  command`, another refusal `Not supported: The Apple TV refused the command: <error>`, a missing
  MRP connection `Service unavailable: MRP not connected` (living `command-execution` texts). The
  run checks for an MRP connection before it reads songs, so no Apple request and no lane time is
  spent without one. When the play is the first call of the command, a failed check counts as a
  call that was not sent (`ratv::Error::NotConnected`, `CallError::not_sent` at
  `src/device/commands.rs:500-507`, used only for the first call at `:520`), so the living resend
  applies: a play while MRP joins after a wake waits for the join
  (`src/device/actor/run.rs:891-894`); the text comes only when a resend cannot help. After a
  `TurnOn`, for example when the Apple TV is off (calls `[TurnOn, PlayMusic]`), the play is the
  second call: without MRP it fails with `Service unavailable: MRP not connected` and is not sent
  again, as other MRP calls after a `TurnOn`. When MRP drops while the songs are read, the ratv
  call fails with `Closed`; a play is not a call that is unsent after `Closed`
  (`Call::unsent_when_closed`), so it is not sent again. The ratv call reports a handler status
  as `CommandFailed` (read in the
  ratv source at `a0f1af7`). A refused queue (the probe saw handler status 2 for an unknown song
  id) leaves the Music app without a queue; the driver does not restore it.
  Handler status 104, seen by ratv for an Apple TV user without Apple Music (AppleTV18,1, tvOS
  27.3.1, 2 of 2 calls; not documented by Apple), gets its own text: `Not supported: The Apple
  TV did not play the songs. Does its user have Apple Music?`.
- A folder id (`am:`, `am:lib/<folder>`, `am:top/<folder>`) and `am:signin` cannot be played:
  `Not found: Unknown media_id: "<id>"`, as a broken id.

Alternative: build the queue in the driver with the public `request()` of ratv. Rejected by the
maintainer on 2027-01-01: ratv takes it, so there is no code to throw away.

Alternative: Companion `open_url` with a `music.apple.com` link, then Select (ADR 0026 probe).
Rejected: it depends on the focus of the screen and cannot start at a song.

### D7. The Music User Token and the storefront

- `DeviceConfig` gets `apple_music_user_token: Option<MusicUserToken>`, with a secret type like
  `AirplayPassword` (`Debug` prints `***`). The check of D3. `merged()` (`src/setup/mod.rs:432`)
  takes the token of the device that the setup returns (so a sign-in and a sign-out change it);
  network updates keep the stored token.
- The actor learns the storefront from `/v1/me/storefront` once after a token is set, and keeps
  it in memory. Without a token, or while that request fails, it uses the country part of the
  language of the first Remote that reports one (`IntegrationHandle::remotes`, `RemoteInfo::
  language`, ucr-integration `remotes.rs:95`), read when a request needs it; several Remotes
  with other languages are rare and get the same catalog. Each storefront is checked: 2 ASCII
  letters, made lower case, else `us`. So neither a Remote nor an answer of Apple can change a
  URL path.
- A 403 on a `/v1/me/` path marks the token as refused. The mark ends when the setup stores a new
  token, or after 10 minutes, so a token that works again is found. An accepted token is checked
  again at most every 10 minutes when the Remote opens `am:` (one `/v1/me/storefront` request).
  Both times are 10 minutes, with these two meanings. When that check fails for another reason
  than 401 or 403 (network, time, other status), the folders stay as they were (after a start, a
  token not yet checked counts as accepted, so the library folders show, as PR 227) and a warning
  is logged; only a 403 marks the token.
- A new Music User Token does not reconnect the Apple TV: `update_config` reconnects only for
  credentials, pairing id, address and ids (`src/device/actor/mod.rs:1100-1103`), so waiting
  commands stay. A first setup and a reset keep the token of a matching device, as they keep its
  key (`setup-flow` delta).

### D8. The sign-in page on its own port

The driver opens its own listener only for the time of the sign-in. A phone in the network can
open a port of a driver that runs on the Remote (the maintainer, Open Question 6).

- The three variables are read at each sign-in. A value that cannot be used (a port that is not a
  number from 1 to 65535, an interface that is not an IPv4 address, a URL that does not start with
  `http://` or `https://`) is logged as a warning and the default is used.
- Port: `UC_APPLE_MUSIC_SIGN_IN_PORT`, default 9091. The listener binds on
  `UC_APPLE_MUSIC_SIGN_IN_INTERFACE`, default `0.0.0.0`. It does not follow
  `UC_INTEGRATION_INTERFACE`: on the Remote the driver listens on 127.0.0.1 (ucr-integration
  `openspec/changes/media-artwork/design.md:260-261`; not checked on a device), and the page is
  opened by a browser on a phone or a computer, which is outside the Remote. The wider listener
  lives for at most 5 minutes, behind the nonce.
- Address shown: `UC_APPLE_MUSIC_SIGN_IN_URL` when set (for Docker without the host network),
  else `http://<ip>:<port>`, where `<ip>` is `UC_APPLE_MUSIC_SIGN_IN_INTERFACE` when it is set to
  one address (not `0.0.0.0`), else the local IPv4 address that the system picks for the
  current IPv4 address of the Apple TV (a UDP socket connected to it; no packet is sent). Without
  an IPv4 address of the Apple TV, or when the system gives none, the setup ends with the text of
  the spec. Then `/<nonce>`, 16 random bytes from `ring::rand::SystemRandom` in hex; a `/` at the
  end of `UC_APPLE_MUSIC_SIGN_IN_URL` is removed first.
- QR code: the wait page shows, below its text with the address, a QR code of the whole address
  (`Confirmation::image`, a base64 PNG or JPEG of at most 32768 characters; ucr-integration
  `setup/form.rs:467-470`), so a phone can open it with its camera and the user does not type it
  on the Remote. `qrcodegen` makes the code with the error correction level medium, at most
  version 10 (57 x 57 modules); `qr.rs` writes the PNG: 1-bit grayscale, 6 pixels for each
  module, a quiet zone of 4 modules, zlib with stored deflate blocks, CRC-32 and Adler-32 in the
  code. The largest image (version 10, 390 x 390 pixels) has 26092 base64 characters; a `const`
  check keeps it within the limit. The longest address that the driver makes itself
  (`http://255.255.255.255:65535/` and 32 hex characters) needs version 4. A longer
  `UC_APPLE_MUSIC_SIGN_IN_URL` that needs a version over 10 gives no image and a debug line
  without the address; the text stays. The image holds the nonce: the driver never logs it
  (the library message trace shows it, see Risks).
- Trace: whether the `hyper` server logs the path (with the nonce) or the body (the token) at
  trace is not checked; task 5.3 checks it, and stops for a maintainer decision if it does.
- The server is `hyper` with `http1` and `server`, and `http-body-util`, the versions that the
  library already builds. It runs inside the future of `SetupUi::wait_for`, so an aborted setup
  drops it.
- `GET /<nonce>`: an HTML page that loads MusicKit JS v3 from Apple, calls
  `MusicKit.configure({developerToken, app: {name: "Apple TV integration", build}})` and
  `authorize()`, then posts the token. The developer token is in the page (Apple's model, ADR
  0027), written as a JSON string with `<` escaped; the character check of D3 also applies.
- `POST /<nonce>/token`: body is the token, at most 8 KiB, `text/plain`; a larger body gets 413
  and the wait goes on. A token that fails the
  character check gets 400 and the wait goes on, so a typo of a stranger with the nonce cannot end
  the sign-in. The first token that passes it is the one token: later posts get 409. The driver
  checks it with `/v1/me/storefront` and answers the post with an OK or a failed text, which the
  page shows; the result ends the wait (texts in the `setup-flow` delta: 403, 401, network or time
  limit). The wait ends only after the answer of the post is written, at most 1 s later, so the
  page gets the result before the server is dropped. Any other path or method gets 404.
  `Cache-Control: no-store` and `Referrer-Policy: no-referrer` on each answer.
- Bounds: at most 4 connections (more are closed at once), 10 s to read a request, no keep-alive
  (as the library artwork server), 5 minutes for the whole sign-in. The 5 minutes bound the
  wait for a post; an Apple check that has started ends first (at most 8 s more), and its result
  ends the setup.
- `wait_for` has no time limit of its own; `UC_SETUP_TIMEOUT`, when it is shorter than
  5 minutes, ends the sign-in earlier (ucr-integration `setup/mod.rs:350-351`). A user who goes on
  from the wait page no longer sees the address, while the wait goes on. The Remote UI has its own
  setup time limit on battery (ucr-integration `docs/book/setup/reference.md:257-260`; its length
  is not known), which can also end the sign-in earlier. README says all three.

Alternative: a page on the HTTP port of the library. Rejected by the maintainer on 2027-01-02:
the library has no route for a driver page, and the own port needs no library change.

Alternative for the QR code: the `png` or `image` crate. Rejected by the maintainer: a QR code
needs only uncompressed 1-bit pixels, which take a few lines of code.

### D9. Secrets

- `DeveloperToken` and `MusicUserToken` wrap `ratv::SecretString`; `Debug` prints `***`; the
  value is exposed only to build a header, to write a file, and (the developer token) to write
  the sign-in page.
- Log lines about a request name the kind (`charts`, `library albums`, …) and the status code,
  never the URL (the query has the search text of the user) or a header. Not checked: whether
  `reqwest` or `hyper` log the URL at trace level; task 4.1 checks it with a trace-level test.
  If they do, task 4.1 stops and the maintainer decides; a cap of their level would be a new
  rule for the log levels of other targets (`logging-and-diagnostics`).
- At trace, `tungstenite` logs each setup message in clear text, so the developer token and the
  Music User Tokens in the backup are in it too (`logging-and-diagnostics` delta).
- The token field is a password field. The library hides all `input_values` of a setup answer in
  message tracing (ucr-integration `protocol/trace.rs:23`), and the value of each password field
  on a page (`:27`), so the token is hidden on both ways.

### D10. The setup

- `menu_actions()` adds `MenuAction::new("apple_music_token", "Apple Music developer token")
  .advanced()` and `MenuAction::for_device("apple_music_sign_in", "Sign in to Apple Music")`.
  `action_applies` (ucr-integration `setup/devices/mod.rs:306-315`) lets the sign-in apply to
  each device while a developer token is stored, else only to a device with a Music User Token.
  The library leaves an action out of the menu when it applies to no device, and lists only the
  devices it applies to on the device page.
- Without a developer token the sign-in shows only the page with `Remove the sign-in`: no
  sign-in page, no listener. Without the checkbox the device is returned as it is. So a stored
  Music User Token can still be removed after the developer token is removed (as PR 227 can).
- The token page: an empty field keeps a stored token (also a field that is empty after the trim
  of D3, for example only `Bearer `), the checkbox `Remove the token` removes it
  (as the AirPlay password field keeps its value when empty); with both, the checkbox wins and
  the entered token is not stored. A new token is checked with
  `/v1/storefronts/us` before it is stored.
- The sign-in action returns the device with the new token; the library stores it through
  `merge`. While the device has a token, the action first shows the page with the checkbox
  `Remove the sign-in` (as PR 227 `Remove current media user token`); a checked box returns the
  device without the token, which also ends the 10-minute mark of D7 and drops the learned
  storefront. The token is checked at the post (D8), so the store check of a device needs no new
  reason.
- The backup note is one text of the library flow (`backup.note`, set once at start; ucr-integration
  `setup/devices/runner.rs:755`), so it always names the Apple Music sign-ins.
- The pairing flow gets no Apple Music step (PR 227 adds an optional page after each pairing):
  the two menu actions are the only way in.
- The driver adds no text code to the 503 answers of browse and search. The library adds the code
  of the device state to each 503 (ucr-integration `engine/core.rs:1364-1374`, living `A 503
  answer names why the device cannot be used`), so an Apple Music 503 while the Apple TV is away
  has `DEVICE_UNREACHABLE`. Accepted for the proof of concept; tests do not expect "no code".
- Error kinds of the setup ends (tasks 5.2 to 5.4 check them):

  | Text                                                        | Kind                  |
  | ----------------------------------------------------------- | --------------------- |
  | `Apple Music did not accept the sign-in.` (403)              | `AUTHORIZATION_ERROR` |
  | `Apple Music did not accept the developer token.` (401)      | `AUTHORIZATION_ERROR` |
  | `Apple Music could not be reached.`                         | `CONNECTION_REFUSED`  |
  | `The sign-in to Apple Music did not end in time.`           | `TIMEOUT`             |
  | `The sign-in page could not be started on port <port>.`     | `OTHER`               |
  | `The address of the sign-in page is not known. ...`         | `OTHER`               |
  | A failed write of `apple_music.json`                        | `OTHER`               |

  The token page shows its texts on the page again and does not end the setup.

## Risks / Trade-offs

Failure Mode Analysis (touches files in the config folder, the actor task lifecycle, and the
command lane):

- [`apple_music.json` cannot be written] → the setup ends with the store error text, as a failed
  `config.json` write does; the old token stays.
- [`apple_music.json` is not valid JSON] → no token, a warning names the file; the setup can write
  a new one.
- [The actor stops (removal, driver stop, panic) while a browse task runs] → the task is dropped
  with the actor context; a waiting browse gets the 503 `DEVICE_STOPPED` answer as today.
- [A slow play holds the command lane] → the song read is at most 8 s and each MRP request of the
  ratv call at most the client timeout; a command queued behind it is dropped after 10 s (ADR
  0011), logged, and the user presses again.
- [A host in the network holds the 4 sign-in connections] → each is closed after 10 s without a
  request; a steady attack can block the sign-in for its 5 minutes. Accepted: the nonce is not
  needed for it, but it needs a host in the same network during the sign-in.
- [Message tracing of the setup page] → the shown address with the nonce is a text of the page,
  and its QR code an image, which the library does not hide in message tracing. The nonce ends
  with the sign-in, so a traced nonce is of no use later.
- [MRP drops during a play] → the ratv call fails and is logged; a call that was sent in part is
  not retried (a call that was not sent at all is sent once more, D6).
- [A Disconnect during a play, for example a standby of the Remote] → the Disconnect waits
  `DISCONNECT_WAIT` (2 s) for the running command, then closes. The ratv call can end between
  its steps, so the new queue may be set and the Music app paused. Accepted.
- [A panic in the Apple Music code] → it restarts only its device (ADR 0008).
- [A large JSON answer] → refused over 2 MiB, 503.
- [Apple changes the queue format] → the ratv call fails and is logged; browse still works.
- [The sign-in port is in use] → the setup ends with its text (spec).
- [Someone in the network opens the sign-in page] → they need the nonce; they can read the
  developer token from it, which ADR 0027 accepts; they can post one token, which is checked
  with Apple before it is stored.
- [Many connections to the sign-in page] → 4 at most, 10 s each to send a request.
- [The plain `http` page] → the Music User Token crosses the local network once without
  encryption (ADR 0026 consequence).
- [Roots in the binary get old] → a `cargo update` of `webpki-roots` renews them; a release
  carries them.

Bounds: each request 8 s (connect 5 s); one browse or search 8 s in all, at most 10 list requests;
body 2 MiB; 4 browses and searches of Apple Music per device; song read of a play 8 s, 500 songs
(5 requests); sign-in 5 minutes, 4 connections, 10 s per request, one token, body 8 KiB; tokens 1
to 4096 characters; token check and refused mark 10 minutes; media ids 255 characters; QR code
at most version 10, its image 26092 base64 characters at most.

## Migration Plan

- Files of earlier versions load unchanged; without `apple_music.json` nothing changes for the
  user.
- Rollback: an earlier version keeps `apple_music_user_token` as an unknown field and ignores
  `apple_music.json`.
- Verification target, default features: unit tests for ids, parsers, request building, paging,
  the token file and the character check, the features switch, the setup pages (the
  `SetupSession` of a `TestRemote` from `ucr-integration-testing`), the actor browse and search
  paths with a fake API (a local `hyper` test server with a base URL set by the test), the play
  plan, and the sign-in listener. remote-sim: the
  `browse` step with and without a token file, and a step `apple_music_play` that plays one
  catalog song (`am:song:<id>`) through the driver with no token. Albums and a start at a later
  song need the song read from Apple, so they are covered by unit tests and by the ratv probe
  facts; ratv tests its own call. The Apple Music API itself and the sign-in page are not tested
  by the maintainer.

## Open Questions

1. Does MusicKit JS `authorize()` work on a plain `http` page from a LAN address (ADR 0026
   question 4)? A developer token can name the web origins that may use it (an `origin` claim,
   from general knowledge, not checked); such a token would not work on a LAN address, so the
   README says to make the token without it.
2. Does an item play when the Apple ID that signed in is not the Apple ID of the Apple TV user
   (ADR 0026 question 5)?
3. Can the library give the Remote country to drivers? Asked in
   [unfoldedcircle/integration-rust-sdk#263](https://github.com/unfoldedcircle/integration-rust-sdk/issues/263),
   with the `artist` and `album` search filter (D4).
4. Does MusicKit JS keep the Music User Token in the browser storage of the page origin
   (`http://<ip>:9091`), where a later page on that origin could read it? If so, the page clears
   it after the post. Not checked.
5. Are the page sizes of D4 Apple's limits? From PR 227, not checked against Apple docs.
6. Answered by the maintainer: a phone in the network can open a port of a driver that runs on
   the Remote (ADR 0026 question 7). The driver binds on all addresses (D8). Not checked: whether
   a user can set the variables of a driver on the Remote.
7. What does Apple's sign-in page show about the app and its owner (ADR 0026 question 8)?
8. Decided by the maintainer: after the developer token is removed, `Sign in to Apple Music`
   stays for each device with a Music User Token, with only its remove page (D10).
