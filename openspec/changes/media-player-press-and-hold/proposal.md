# Proposal

## Why

A held button on the media player entity is a stream of taps. A user who maps a button to the
media player, and not to the remote entity, gets no long press, no fast forward that ends at the
release and no real key hold. The remote entity has this behind `UC_PRESS_AND_HOLD` (ADR 0012).
The UC Rust integration library (`ucr-integration`) now offers press-and-hold for a media player
too.

## What Changes

- With `UC_PRESS_AND_HOLD` on, the media player entity has the feature `press_and_hold`.
- A held media player command acts as the same held command of the remote entity: a key stays
  down until the release, fast forward and rewind run until the release, volume and
  `SKIP_FORWARD` and `SKIP_BACKWARD` repeat, each other command runs once, also `next` and
  `previous`.
- With the switch off, nothing changes.
- The log line at the start names press-and-hold, not the remote entity.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `press-and-hold`: the switch covers the media player; new requirements for a held media player
  command and for `stop_send` on the media player.
- `media-player`: a new requirement: the feature `press_and_hold` when the switch is on. The
  requirement for the 35 features points to it.
- `driver-runtime`: the text of the log line at the start.

## Impact

- Integration API messages: `entity_command` of a media player with `press: true`, and `stop_send`
  with the held command (Integration API 0.22, `uc_api` v0.27.0). A Remote that does not send them
  sends taps and repeats, as today.
- Apple TV protocols: none new. The held actions use the calls of the remote entity's holds.
- No tvOS version dependency.
- Code: `src/entities/media_player.rs`, `src/driver/handlers.rs`, `src/driver/manager.rs`,
  `src/main.rs`, their tests, comments in `src/entities/remote.rs`, `src/configuration.rs` and
  `src/device/`,
  `tools/remote-sim` and its `README.md`, `README.md`, `docs/ARCHITECTURE.md`, `CHANGELOG.md`.
- No work needed in ratv. The library has the API at `a71ff9a`.
- No new dependencies.
