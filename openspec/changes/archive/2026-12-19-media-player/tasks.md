# Tasks

Backfill: the code exists at `3ba1d3e`. The tasks record what was checked.

## 1. Media player entity and commands

- [x] 1.1 `src/entities/media_player.rs`: definition, state, attributes and command mapping; unit tests `state_mapping`, `unknown_volume_is_left_out`, `off_clears_the_media`, `missing_texts_are_empty_while_on`, `title_falls_back_to_the_app_name`, `episode_title_is_media_title`, `repeat_and_shuffle_modes`, `map_commands_with_params`, `invalid_commands`, `named_commands`
- [x] 1.2 `src/device/commands.rs`: volume, source, sound mode, track and play media calls; unit test `play_media_ids`
- [x] 1.3 `src/device/browse.rs`: Apps and Up Next; unit tests `browse_root_and_apps`, `up_next_needs_ids`, `paging_edges` and the paging property test
- [x] 1.4 Covered by the remote-sim steps `playback`, `volume`, `sleep_clear`, `home_source`, `browse` (they need a real Apple TV)

## 2. Position

- [x] 2.1 `src/entities/media_player.rs`: the position pair; unit tests `position_pair_has_the_time_of_the_whole_second`, `position_time_is_mrp_time`, `position_and_length`
- [x] 2.2 `src/driver/position.rs`: the pre-filter; unit tests `same_position_and_time_is_not_sent`, `a_playing_pair_with_the_same_start_is_not_sent`, `a_state_change_with_the_same_start_still_sends_the_pair`, `a_forgotten_pair_sends_the_next_pair`, `a_media_clear_forgets_the_pair_and_the_length`, `actor_pairs_of_one_mrp_value_are_sent_once`, and the allocation checks
- [x] 2.3 `src/driver/link.rs`: forget the sent pair when a Remote leaves standby and at `Connected`
- [x] 2.4 Covered by the remote-sim steps `position_sends`, `item_position`, `wake_flicker` (they need a real Apple TV)

## 3. Artwork

- [x] 3.1 `src/device/state.rs`: the shown image, the loading hold and the short item rule
- [x] 3.2 `src/device/actor/artwork.rs`: fetch, load and the image seen before; unit tests `loaded_image_is_shown_and_remembered`, `new_item_keeps_the_old_image_until_the_load_ends`, `image_of_an_older_item_is_not_shown`, `cached_image_is_shown_until_mrp_connects`, `image_that_cannot_be_read_is_not_shown`, `no_player_answer_keeps_the_image`, `no_image_after_a_short_item_keeps_its_image`, `fetch_error_clears_the_older_image`
- [x] 3.3 `src/main.rs`: artwork store limit of 16 MB; `src/driver/manager.rs`: clear the images of a removed device, test `removed_device_has_no_artwork`
- [x] 3.4 Covered by the remote-sim steps `artwork`, `wake_artwork` (they need a real Apple TV)

## 4. Records

- [x] 4.1 Copy the specs to `openspec/specs/<capability>/spec.md` and run `openspec validate --specs --strict`; it passes
- [x] 4.2 No new `CHANGELOG.md` entry: the behavior shipped before; the existing entries describe it.

## Workflow follow-up

- Archived on adoption day as part of the backfill (ADR 0001 point 6); no pull request implements it.
