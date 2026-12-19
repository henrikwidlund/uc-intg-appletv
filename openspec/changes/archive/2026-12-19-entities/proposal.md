# Proposal

## Why

The entities are what a Remote user sees of an Apple TV: their ids are in activities and pages,
their names are on the screen, and the selects and sensors show the state of the Apple TV. Until
now this was described only by the code and `docs/ARCHITECTURE.md`. This change records the
behavior at `3ba1d3e` as specs, so that later changes can build on it (backfill, see ADR 0001).

## What Changes

No code changes. The change records the existing behavior:

- The set of 26 entities of each Apple TV, their ids, names, order and device classes.
- The 10 selects: options, current option, unique names, the commands, and how a refused command
  is reported.
- The 13 sensors: the 7 that show the current option of a select, the text sensors, and the
  binary sensors for live content and volume control.

Not in this change: the media player (change `media-player`), the remote entity
(`remote-entity`), the voice assistant (`siri-voice`), how commands run and are answered
(`command-execution`), and when changes are sent (`device-state-sync`).

## Capabilities

### New Capabilities

- `entity-model`: which entities each Apple TV has, their ids, names, order and device classes.
- `selects-and-sensors`: the options and commands of the selects and the values of the sensors.

### Modified Capabilities

None.

## Impact

- Integration API (`uc_api` v0.24.0): `get_available_entities`, `get_entity_states`,
  `entity_change`, the entity types `select` and `sensor`, and the select commands
  `select_option`, `select_first`, `select_last`, `select_next` and `select_previous`.
- Apple TV protocols: MRP now playing (languages, chapters, Up Next, playback rates, shuffle,
  repeat, audio format), MRP volume and output devices, Companion app list, accounts and power
  state.
- No behavior here depends on a tvOS version.
- No new dependencies. No work in ratv or ucr-integration.
