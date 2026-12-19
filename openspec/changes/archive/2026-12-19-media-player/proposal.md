# Proposal

## Why

The media player is the main entity of an Apple TV on the Remote: it shows what plays, its
progress bar and its image, and it takes the playback, navigation and volume commands. Its
behavior was described only by the code, `docs/ARCHITECTURE.md` and commit messages. This change
records the behavior at `3ba1d3e` as specs, so that later changes can build on it (backfill, see
ADR 0001).

## What Changes

No code changes. The change records the existing behavior:

- The features, simple commands and state of the media player, its attributes, the mapping of
  its commands to the Apple TV, browsing (Apps and Up Next) and play media.
- The position and the length: whole seconds with the time of that second, and the pre-filter
  that leaves out positions that give the Remote nothing new.
- The image: Apple CDN URLs as they are, image bytes in the artwork store of the library, which
  image shows with which item, and the cache limit.

Not in this change: when a command is answered and how it runs (`command-execution`),
press-and-hold (`press-and-hold`), when updates are sent, when the state is read again, and the
clear of now playing at the Home Screen and of an old paused item when the Apple TV wakes
(`device-state-sync`), and what happens when a Remote goes to standby or leaves it
(`remote-presence`).

## Capabilities

### New Capabilities

- `media-player`: features, simple commands, state, attributes, command mapping, browse and play
  media of the media player.
- `media-position`: the position, its time and the length, and which position updates are sent.
- `media-artwork`: the image of the current item, its source, its URL and the image cache.

### Modified Capabilities

None.

## Impact

- Integration API (`uc_api` v0.24.0): entity type `media_player` with its features, options
  (`simple_commands`, `stable_id_support`) and attributes, `entity_command`, `browse_media` and
  its `media_browse` answer, `search_media` (not offered), and `GET /artwork/<name>/normal` on
  the WebSocket port.
- Apple TV protocols: MRP now playing (metadata, position, rate, duration, artwork id and URL,
  Up Next, languages, shuffle, repeat), MRP artwork request, MRP volume and output devices,
  Companion now playing with image data, Companion power state, app launch and the HID keys.
- No behavior here depends on a tvOS version.
- Library features: `artwork` of `ucr-integration` (artwork store). No new dependencies. No work
  in ratv or ucr-integration.
