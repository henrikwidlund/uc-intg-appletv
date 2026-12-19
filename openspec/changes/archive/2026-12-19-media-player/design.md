# Design

## Context

See proposal.md - Why. This change records existing behavior; the design describes where it
lives and why it is built this way.

Current State Analysis, measured at commit `3ba1d3e` (`main`):

- Definition: `media_player::entity` (`src/entities/media_player.rs:100`) with the 35 features of
  `FEATURES` (`src/entities/media_player.rs:58`, the volume features last), the 21 simple
  commands of `SimpleCommand` (`src/entities/media_player.rs:32`), device class `tv`, and stable
  ids for browse only (`with_stable_ids`, `src/entities/media_player.rs:109`).
- State: `media_player::state` (`src/entities/media_player.rs:113`).
- Attributes: `media_player::change` (`src/entities/media_player.rs:195`) builds a
  `PlayerChange` for the dirty groups (`METADATA_GROUPS`, `APP_GROUPS`, `POSITION_GROUPS`,
  `ARTWORK_GROUPS`, `MEDIA_GROUPS`, `src/entities/media_player.rs:261` to `:278`). Texts:
  `metadata`, `title`, `shown_title`, `current_app`, `media_type`
  (`src/entities/media_player.rs:282`, `:362`, `:373`, `:382`, `:402`). Volume:
  `Snapshot::volume_percent` (`src/device/state.rs:907`).
- Commands: `media_player::parse` (`src/entities/media_player.rs:557`) maps a library command to
  an `Action`; `simple_command` (`src/entities/media_player.rs:642`); `unknown`
  (`src/entities/media_player.rs:637`). `Planner::plan` (`src/device/commands.rs:91`) turns an
  action into Apple TV calls when the command runs: volume (`:138`), source (`:157`), subtitle
  cycle (`:184`), play media (`play_media`, `:364`).
- Browse: `browse::browse` (`src/device/browse.rs:23`), answered by the actor from its snapshot
  (`src/device/actor/mod.rs:739`). Prefixes `app:` and `queue:` (`src/device/browse.rs:12`,
  `:14`). The library checks the paging (page from 1, limit 10 by default, at most 100) and
  answers `search_media` with 501, because the driver implements no search.
- Position: `position_pair` and `cocoa_timestamp` (`src/entities/media_player.rs:312`, `:330`)
  build the pair from the MRP position, time stamp and rate (`Snapshot::position`,
  `src/device/state.rs:870`). The pre-filter `PositionFilter` (`src/driver/position.rs`):
  `same_start` with `SAME_START_TOLERANCE` = 1 ms (`:32`, `:20`), `same_position` (`:66`),
  `apply` (`:110`), `forget_pair` (`:101`). The link calls `forget_pair` when a Remote leaves
  standby (`src/driver/link.rs:155`) and at `Connected` (`src/driver/link.rs:214`).
- Artwork: `ARTWORK_SIZE` = 480 (`src/device/state.rs:25`); CDN URL or fetch in
  `Snapshot::set_artwork` (`src/device/state.rs:683`); which image shows in
  `Snapshot::shown_artwork` (`src/device/state.rs:696`), the loading hold
  (`hold_while_loading`, `:735`) and the short item rule (`keep_artwork`, 2 s, `:968`); the image
  seen before for an item, `ItemArtwork::KEEP` = 32 (`src/device/state.rs:1081`). The actor side
  is `src/device/actor/artwork.rs`: `update_artwork` (`:98`), `start_artwork_fetch` with
  `tv.artwork(ARTWORK_SIZE, 0)` (`:276`, `:296`), `artwork_fetched` (`:311`), `load_artwork`
  with the artwork id as key (`:460`), `artwork_loaded` (`:485`), `no_player` (`:526`).
- Artwork store: `ARTWORK_CACHE_MB` = 16 (`src/main.rs:43`), set at `src/main.rs:102`. The
  manager clears the store scope of a removed device (`src/driver/manager.rs:628`).
- Tests: 24 tests (1 property test) in `src/entities/media_player.rs`, 4 tests (1 property test)
  in `src/device/browse.rs` (the property test checks the paging), 16 tests (0 property tests) in
  `src/driver/position.rs` (4 of them allocation checks), 20 tests (0 property tests) in
  `src/device/actor/artwork.rs`.

## Goals / Non-Goals

**Goals:**

- Record the media player attributes and commands as the Remote sees them.
- Record the position rules, which took several fixes (`9682c62`, `b59a0b2`, `f737865`,
  `64decd2`) and must not regress.
- Record which image shows with which item, which also took several fixes.

**Non-Goals:**

- How a command waits, runs and is answered, and press-and-hold (`command-execution`,
  `press-and-hold`).
- When the actor reads the state again and when updates go out (`device-state-sync`).
- The HTTP serving, scaling and cache eviction of images, which the library does.

## Decisions

### Volume features are fixed

The feature list never changes while the driver runs. See ADR 0014.

### The position is a whole second with the time of that second

The Remote keeps counting the position by itself from the position and its time, and each send
resets the count. A rounded position with the time of the send made the bar move back and forth
by up to 0.5 s (`f737865`). The pair of a whole second and the time at which the Apple TV was
at that second is the same for each value in that second, so the pre-filter can leave it out.
Alternative: send a fraction of a second. Not possible: the library takes the position in whole
seconds.

### A pre-filter in the link

The library sends an attribute only when it changed, but a new pair with the same start is a change
for it. The pre-filter (`64decd2`) keeps the last sent pair, state and length and leaves out a pair
that the Remote would count to anyway. It forgets the pair when a Remote leaves standby and at each
new connection, because the library sends the kept pair to a Remote that leaves standby, which can
show it as the current position. Alternative: the library keeps counting from a kept pair. Not
available: the library keeps the pair as the driver reports it.

### Media cleared only while asleep

While the Apple TV is asleep, the media attributes are `null`: the item from before the sleep is
not playing. While the Apple TV is not connected, the attributes stay, so the Remote does not
show empty values for a moment when the connection comes back. Unknown volume and mute are left
out, because the library has no `null` for them.

### Image bytes to the library store, CDN URLs as they are

See ADR 0015. The artwork id names a kept image, so the same image keeps its URL and is not
stored twice.

### The driver shows what the Apple TV reports

The media player shows the item and state that the Apple TV reports, also when it looks odd, for
example the first track paused at 0:00 after an album ends. See ADR 0016.

## Risks / Trade-offs

Failure Mode Analysis (connection, Remote standby, files in the data folder):

- [The Remote shows an old position after its standby] → the pre-filter forgets the sent pair when
  the Remote leaves standby and at each `Connected`; the next pair is sent.
- [An image fetch over a connection that closes] → when MRP closes, the item waits for MRP and the
  fetch is made again over the next MRP connection; meanwhile the image of this item shows, else
  the image seen before for the item, else the image of a short item before, else no image. When
  the whole connection closes, the shown image stays until the next connect
  (`artwork_connection_closed`).
- [An image the library cannot read, for example HEIC] → a warning, and the image seen before for
  the item or no image.
- [The image cache fills the data folder] → bound of 16 MB by default; the least recently used
  images are removed; an image that cannot be kept is sent in the message.
- [A removed device leaves images] → the manager clears its scope of the store after the entities
  are removed.
- [A browse while the Apple TV is not connected] → answered from the last known state; no request
  is sent.

Bounds: the position start tolerance of 1 ms; 32 items in the memory of images seen before; the
short item rule of 2 s; the image cache of 16 MB; a browse page of at most 100 items (library).

## Migration Plan

Nothing to migrate. Verification target: the unit tests named above (`cargo test --locked`,
default features, with the `artwork` feature of the library). Covered by the remote-sim steps
`position_sends`, `item_position`, `playback`, `volume`, `artwork`, `wake_artwork`,
`wake_flicker`, `sleep_clear`, `home_source` and `browse` (they need a real Apple TV).

## Open Questions

None.
