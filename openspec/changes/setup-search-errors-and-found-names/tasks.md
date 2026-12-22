# Tasks

## 1. Found names and identifiers

- [x] 1.1 Add `logging::one_line`, `config_store::clean_text` and `config_store::usable_id`; use them in `Found::from_parts` (`src/setup/mod.rs`), with `found_name` for a name that is empty after the cleaning, and in `apply` (`src/device/discovery.rs`); write found names and models with `RemoteText` in the log lines of both files
- [x] 1.2 Tests: `one_line_removes_line_breaks_and_cuts` and the property test `one_line_gives_one_line` (`src/logging.rs`), `found_texts_pass_the_check_of_a_device` and `found_parts_are_cleaned_and_bad_ids_left_out` (`src/setup/tests.rs`), `update_cleans_the_name_and_skips_bad_ids` (`src/device/discovery.rs`)

## 2. Search errors and the search page

Phase 2 shares `src/setup/mod.rs` and `src/setup/tests.rs` with phase 1: run it after phase 1.

- [x] 2.1 Give the error kind of the error in `discovery_failed`, and show the search page in `pair_again` with `ui.wait_for` (`src/setup/mod.rs`)
- [x] 2.2 Tests: update `search_and_store_errors_have_kind_and_text` and `failed_steps_end_the_setup_with_their_error`, which fail without the change; add `options_page_after_a_failed_search_has_no_list`, `pairing_again_with_a_failed_search_ends_the_setup` and `pairing_again_shows_the_search_page` (`src/setup/tests.rs`)
- [x] 2.3 No remote-sim test: a real Apple TV gives no such name, and a failed search needs a broken network

## 3. Records

Phase 3 depends on phases 1 and 2: it describes their behavior. No shared files.

- [x] 3.1 Update `docs/ARCHITECTURE.md`
- [x] 3.2 Add the `CHANGELOG.md` entry
- [x] 3.3 Write the `setup-flow` deltas (with the added requirements `A found Apple TV without a name gets one` and `Pair a device again shows the search page`) and the `device-store` deltas and run `openspec validate --changes --strict`; the archive merges them into `openspec/specs/`
