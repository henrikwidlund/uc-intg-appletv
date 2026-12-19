# Tasks

Backfill: the code exists at `3ba1d3e`. The tasks record what was checked.

## 1. Entity set, ids and names

- [x] 1.1 `src/entities/mod.rs`: entity kinds, ids, names and `change`; unit tests `entities_are_accepted`, `entity_ids`, `entity_ids_fit_the_limit`, `each_entity_has_a_change_for_all_groups`, `no_change_without_attributes`
- [x] 1.2 `src/driver/manager.rs`: add one entity of each kind for a device, one after the other, and stop at the first error; give them a new name on a rename; tests of the manager for a rename by setup and by a found name
- [x] 1.3 Covered by the remote-sim step `entities` (it needs a real Apple TV)

## 2. Selects and sensors

- [x] 2.1 `src/entities/select.rs`: options, current option, unique names, commands and `resolve`; unit tests `resolve_options`, `names_are_unique`, `subtitles_have_off_option`, `subtitles_auto_is_named_auto`, `shuffle_and_repeat_options_match_their_modes`, `select_commands`, `state_follows_the_connection`
- [x] 2.2 `src/entities/sensor.rs`: sensor values; unit tests `audio_format_names`, `episode_text`, `live_without_duration`, `binary_sensor_values`, `playback_speed_without_rate_options`
- [x] 2.3 `src/device/state.rs`: output groups and app order; unit test `output_combinations_have_whole_sizes_only`
- [x] 2.4 `src/device/commands.rs`: select commands become Apple TV calls when they run
- [x] 2.5 `src/device/actor/playing.rs`: the app select drops the opened app after a later screen change or a connect without a player
- [x] 2.6 Covered by the remote-sim steps `states`, `values`, `app_select`, `languages`, `speed` (they need a real Apple TV)

## 3. Records

- [x] 3.1 Copy the specs to `openspec/specs/<capability>/spec.md` and run `openspec validate --specs --strict`; it passes
- [x] 3.2 No new `CHANGELOG.md` entry: the behavior shipped before; the existing entries describe it.

## Workflow follow-up

- Archived on adoption day as part of the backfill (ADR 0001 point 6); no pull request implements it.
