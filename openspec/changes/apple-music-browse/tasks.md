# Tasks

Phase 1 comes first. Phases 2 and 3 depend on 1 and share no files, so they can run in parallel.
Phase 4 depends on 2 and 3; its task 4.4 also waits for the ratv call (see proposal.md - Impact).
Phase 5 depends on 2, 3 and 4.1. Phase 6 depends on 4 and 5. Phase 7 comes last.

## 1. Dependencies, token types and the issue at ucr-integration

- [x] 1.1 Add `reqwest` 0.13 (`default-features = false`, `rustls-no-provider`), `rustls` 0.23
      with `ring`, `ring`, `webpki-roots`, and `hyper` (`http1`, `server`), `hyper-util` and
      `http-body-util` (the versions of ucr-integration) to `Cargo.toml`. Find the reqwest 0.13
      builder call that takes the `webpki-roots` roots without a platform verifier. Check each
      license in the lock file; add only the ones that `deny.toml` does not allow yet (expected:
      ISC, CDLA-Permissive-2.0) and report them to the maintainer before the commit. Update
      `THIRD-PARTY-LICENSES.md` with `tools/third-party-licenses.sh`. Verify: `cargo deny --locked
      check` and `tools/third-party-licenses.sh --check` pass, and a unit test builds the client.
- [x] 1.2 Install the `ring` crypto provider in `main` before the library starts. Verify: a unit
      test that builds the shared client after the install; the driver starts (`cargo run`, one
      start, log line `Listening on`).
- [ ] 1.3 Check that one `reqwest` and one `rustls` are in the tree (`cargo tree -d`), and that
      the musl build still links (CI, or locally if the target is installed). A test builds the
      client in a child process whose `SSL_CERT_FILE` and `SSL_CERT_DIR` point to an empty folder
      (`Command::env`, as in `src/panics.rs:306`; `set_var` is unsafe and `unsafe_code` is
      forbidden), to show that it needs no CA files (design D4, Docker `FROM scratch`).
- [x] 1.4 Draft the ucr-integration issue: the Remote country for drivers and the `artist` and
      `album` search filter (design D4, Open Question 3). Show the draft to the maintainer; post
      only after the maintainer says so. Put the link in proposal.md. Posted as
      [unfoldedcircle/integration-rust-sdk#263](https://github.com/unfoldedcircle/integration-rust-sdk/issues/263).
- [x] 1.5 `src/apple_music/token.rs`: `DeveloperToken`, `MusicUserToken` (`Debug` is `***`, the
      character check of design D3), and `apple_music.json` load and store with the library
      `ConfigStore`. Unit tests: missing file, broken file (warning names the file), round trip,
      `Debug` output, each refused character, trimmed white space, a `Bearer ` and a `bearer `
      prefix, 4096 and 4097 characters, valid JSON without `developer_token` (the PR 227 file).

## 2. The pure Apple Music parts (`src/apple_music/`, no I/O)

- [x] 2.1 `ids.rs`: parse and format the ids of design D5, with the 255-character limit, the
      allowed characters, library and catalog ids (`pl.` is catalog). Unit tests: every kind, a
      song in a container, broken ids, an id part `.` or `..` or with `-` first, a proptest that
      `parse` never panics and that `format` then `parse` gives the same id.
- [x] 2.2 `api.rs` request builders and response parsers: charts, search (catalog and library,
      the split of the limit between kinds), library folders, an item with its `tracks` or
      `albums`, storefront, `/v1/storefronts/{sf}`; the page sizes and the page fill of design D4
      (at most 10 requests); `MediaItem` mapping (title, subtitle, duration, artwork URL 480x480,
      browsable and playable flags, songs without a catalog id left out); the storefront check (2
      ASCII letters, else `us`). Status mapping: 401 anywhere is the developer token, 403 on
      `/v1/me/` is the Music User Token, 404 on a list or a search is an empty page, 404 on an item
      is 404. Unit tests from JSON fixtures written from Apple's documented response shape, the
      status cases, the paging of `Top albums` page 2 limit 50, an empty library, a storefront
      `../me` from a Remote language.

## 3. Stored data and features

- [x] 3.1 `DeviceConfig` gets `apple_music_user_token` (skip if `None`), with the check and the
      replaced-value warning of the spec; `merge` takes the token of the setup's device, network
      updates keep the stored token. Unit tests: the
      scenarios of the `device-store` delta.
- [x] 3.2 `MediaFeatures` gets the `search` switch; `FEATURES` gets `SearchMedia` and
      `SearchMediaClasses` right after `BrowseMedia`; the entity sets `search_media_classes`, and
      its stable ids are `Always` for search too (with the comment at `media_player.rs:196`). The
      driver passes the developer token to each actor by a `watch` channel; a change sends the
      new definition, also while the Apple TV is not connected (ADR 0039). Unit tests: the
      features with and without a token, a change while disconnected, a change keeps the entity,
      a rename and a restart after a panic keep the search features, the feature order and the
      press-and-hold count with a token (the `media-player` delta).

## 4. Browse, search and play

- [x] 4.1 The async part of `api.rs`: one shared `reqwest::Client`, the time limits and the
      shared 8 s deadline, the body limit, sensitive headers, log lines without tokens, URLs or
      query text. Unit tests against a local `hyper` test server with a base URL set by the test:
      OK, 401, 403, 404 on a list and on an item, a 3xx that is not followed, a slow answer (the
      8 s deadline, paused Tokio time), a body over the limit, a body that cannot be read, a
      client that cannot be built (no Apple Music, the driver runs); a test at trace level that
      the log has no token and no search text (the `logging-and-diagnostics` delta; if `reqwest`
      or `hyper` log the URL, stop and ask the maintainer, design D9). Pure tests: totals (a
      search total only on page 1 without `next` and without a cut join), search split and join,
      item texts (`---`, `curatorName`, 255 characters), catalog id source.
- [x] 4.2 Browse of `root` with the `Apple Music` folder, and of `am:` ids with `Ctx::spawn`: the
      bound of 4, the storefront rule, the refused-token item and its 10-minute mark, the 10-minute
      check of an accepted token (an unchecked token after a start counts as accepted), 404 for
      `am:` without a developer token and for library ids without a Music User Token, the Remote
      language from `IntegrationHandle::remotes`, items of other kinds left out, the media
      classes of design D5, 404 for a browse of a song id and of `am:signin`, a network error in
      the 10-minute check keeps the folders, a new Music User Token does not reconnect. Unit tests
      on the actor with the fake server: each browse scenario of the `apple-music` delta, and
      `Apple Music is busy`.
- [x] 4.3 `DeviceMsg::Search` and `search` of the media browser handler. Unit tests: catalog and
      library search, a library search without a Music User Token goes to the catalog, a 403 in a
      library search gives `Sign in to Apple Music again`, the class filter, the kind of the
      folder without a class, all kinds with only `directory`, a catalog search from `am:` and from
      `root`, `apps` and `up_next`, a short query with no request, 501 without a token, the log
      line of a failed search.
- [x] 4.4 Waits for the ratv call. Move the ratv pin (check the range for other driver changes).
      `play_media` with `am:` ids in the command lane: a song from its id with no request; the
      songs of an album or playlist (pages of 100, at most 500, at most 8 s, the start index by
      catalog id, a start song not in the list plays alone, album id only for a catalog album);
      the ratv call; its errors logged. Unit tests: no MRP connection gives its text with no
      Apple request, a play while MRP joins plays after the join with no Apple request before,
      the plan for each id kind, a library album and a playlist without album id,
      an album without a developer token, a library album without a Music User Token, a 401 and
      a network error in the song read, a 404 on the first and on a later page, a music video
      left out, the other errors of the spec with their log lines and levels, a refused queue
      (`The app did not run the command`), a folder id and `am:signin` (`Unknown media_id`), the
      8 s read (a first page that hangs gives `Apple Music could not be reached`), three hanging
      song reads in 60 s do not reconnect (a ratv timeout after them counts), the order with a
      `pause` behind it, a `pause` dropped behind a slow play (a song with a ratv call of 11 s), a
      send once more after the MRP join that reads the songs in its own run, handler status 104
      with its own text, and what reaches ratv. ratv gives no test tools for the call, so the play
      is tested with an own fake of the ratv call, and the lane tests run the command lane of the
      actor with that fake in place of the Apple TV; the device run (remote-sim
      `apple_music_play`, task 7.1) checks the real path. `am:` ids are not opened as apps.
      Update `CHANGELOG.md`, `README.md` (Features, Apple Music) and `docs/ARCHITECTURE.md`
      (Browse, Apple Music, Limits) for play.
- [x] 4.5 Add the handler test `search_goes_to_the_actor` next to `browse_goes_to_the_actor`;
      check that the allocation tests (`alloc_`) still pass. The actor loop polls the token
      watch on each turn with no allocation.

## 5. Setup

- [x] 5.1 Menu actions `Apple Music developer token` (advanced) and `Sign in to Apple Music`
      (only with a token). Unit tests with the test Remote of `ucr-integration-testing`: the menu
      with and without a token.
- [x] 5.2 The developer token page: the note, `A token is stored.`, the empty field keeps the
      token, the checkbox `Remove the token`, the character check, the check with
      `/v1/storefronts/us` (fake server). The new texts are Rust constants, as in `pages.rs`:
      `locales/en_US.json` holds only library keys. Unit tests: the `setup-flow` scenarios of the
      token page (also another status, a `Bearer ` prefix, and a field with only white space or
      only `Bearer `, which keeps the token), a failed write of `apple_music.json` (kind `OTHER`,
      design D10), and that message tracing shows `***` for the field.
- [x] 5.3 `sign_in.rs`: the listener on `UC_APPLE_MUSIC_SIGN_IN_PORT` (default 9091) and
      `UC_APPLE_MUSIC_SIGN_IN_INTERFACE` (default `0.0.0.0`, not `UC_INTEGRATION_INTERFACE`), the
      shown address (`UC_APPLE_MUSIC_SIGN_IN_URL`, else the IPv4 LAN address toward the Apple TV,
      else the text of the spec), the nonce, the page with MusicKit JS and the escaped developer
      token, a post that fails the character check (400, the wait goes on), a later post (409),
      the post answered after the Apple check, the 8 KiB limit, 404 for other paths, 4
      connections, 10 s per request, no keep-alive, the 5-minute limit, and the drop on abort.
      Unit tests: a client posts to the right and a wrong path, a broken token then a good one, a
      second token, a body over 8 KiB (413, the wait goes on), a fifth connection, a slow
      request, a port in use, no known address, the time limit (paused Tokio time), the page
      escapes `<`, `Cache-Control: no-store` and `Referrer-Policy: no-referrer` on each answer,
      the page gets the answer of its post, the shown address with a set interface, a bad value
      of each of the three variables (a pure parse function that takes the values; warning,
      default used), a `/` at the end of the URL,
      the error kinds of design D10, and a test at trace level that no log line has the posted
      token or the nonce (if one does, stop and ask the maintainer, design D8).
- [x] 5.4 The sign-in action: with a stored token first the page with `Remove the sign-in` (a
      checked box removes the token and ends the setup), then wait with `SetupUi::wait_for`,
      store the token with the device. Unit tests: the `setup-flow` scenarios for the sign-in (an
      accepted token, 403, 401, another status and a network error with their texts and the
      error kinds of design D10), a sign-out (then the catalog uses the Remote language and the
      refused mark is gone), and a new sign-in over an old one.
- [x] 5.6 Without a developer token, the sign-in applies only to an Apple TV with a Music User
      Token (`action_applies`), and shows only the page with `Remove the sign-in` (design D10,
      Open Question 8). Unit tests: no developer token and no Music User Token (no action), no
      developer token and one of two Apple TVs with a token (the action for that Apple TV, no
      device page, only the page with the checkbox, no request), the sign-in kept without the
      checkbox, removed with it, and then no action; with a developer token as in 5.1 and 5.4.
- [x] 5.7 `src/apple_music/qr.rs`: the QR code of the sign-in address as a base64 PNG below the
      text of the wait page (design D8), with `qrcodegen` (MIT, approved by the maintainer; update
      `THIRD-PARTY-LICENSES.md`). Unit tests: the PNG signature, the `IHDR` fields, each CRC, the
      zlib stream inflates (a stored-block inflate in the test) to rows that draw each module with
      its quiet zone, CRC-32, Adler-32 and base64 values, the largest image within the limit of
      the library, no image for a longer address, and the wait page carries the image.
- [x] 5.5 The one backup note (`backup.note` in `locales/en_US.json`) with the Apple Music
      sign-ins, and a first setup and a reset keep the
      Music User Token of a matching device. Unit tests: the `setup-backup-restore` scenarios and
      `A reset keeps the sign-in`.

## 6. Docs, CHANGELOG and remote-sim

- [x] 6.1 `CHANGELOG.md` under `## [Unreleased]`: one line, for example "Browse, search and play
      Apple Music (needs your own MusicKit developer token; not tested yet)." Verify:
      `tools/release.sh --check-notes`.
- [x] 6.2 `README.md`: features, a short Apple Music section (what it needs, the two menu
      actions, the sign-in port and its three variables, that `UC_SETUP_TIMEOUT` under 5 minutes
      ends the sign-in earlier, as the Remote UI time limit on battery can, that the address is
      gone after going on from the wait page, the
      backup, a developer token without an `origin` limit (design Open Question 1), that it is
      a proof of concept and not tested with a real developer token), files
      (`apple_music.json`), Docker (the sign-in port). Verify: `python3
      tools/openspec-version.py`.
- [x] 6.3 `docs/ARCHITECTURE.md`: Browse (the Apple Music folder, requests to Apple, search),
      media player features (ADR 0039), files on disk, setup pages, backup, source layout, limits,
      build features (the crypto provider). Doc comments of the new module.
- [x] 6.4 `docs/development.md`: how to try it with your own developer token, and the fake API
      server of the tests. `docs/device-notes.md`: the queue behavior seen on the Apple TV (plays
      in the background, start index, a refused queue clears it). The queue facts come
      from ratv (its device notes and its developers).
- [x] 6.5 `tools/remote-sim`: the `browse` step accepts the root with `Apple Music` when a token
      file exists; a new step `apple_music_play` with `--song-id` that plays one catalog song
      through the driver (`am:song:<id>`, no token). The step sends the command and logs it with
      its time. Update `tools/remote-sim/README.md`. Verify: remote-sim fmt, clippy and tests.
- [ ] 6.6 Run the full check set of `docs/development.md` once, after a full review finds
      nothing new.
- [x] 6.7 In the pull request: set ADR 0039 to accepted, and update `docs/adr/README.md`: the
      index rows (0035 "part superseded by 0039", 0039 "Accepted; supersedes part of 0035"), the
      "(proposed)" mark of 0039 in the media player topic, and the place of 0039 under the topic
      for Apple Music browse, which stays proposed; and the "proposed" mark of 0039 in
      `docs/ARCHITECTURE.md` (Media player features). Verify: `python3 tools/openspec-version.py`.

## 7. Device tests

- [x] 7.1 Ask the maintainer, then run remote-sim `apple_music_play` against the Apple TV: one
      song through the driver, once with the Music app running and once with it closed. Check
      that the screen keeps its app. Record the results in ADR 0026, Probe results.
- [ ] 7.2 Not done by the maintainer: a run with a real developer token and a sign-in that
      answers design Open Questions 1, 2, 4, 5 and 7: the sign-in on a plain `http` page,
      another Apple ID, the token in the browser storage (clear it after the post when it is
      there), the page sizes, and what Apple's sign-in page shows. Also check that the wait page
      shows the QR code and that a phone camera opens the address. Leave open for Unfolded
      Circle; ADR 0026 and ADR 0027 stay proposed until then.

## Workflow follow-up

- Archive the change after the pull request has merged to `main`, with task 7.2 still open as a
  note in the archive summary, or keep the change open until 7.2 is done (maintainer decides).
