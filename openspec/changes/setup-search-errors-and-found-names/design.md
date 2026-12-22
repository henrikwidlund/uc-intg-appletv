# Design

## Context

Current State Analysis, measured at commit `3b33e02` (`main`). See proposal.md - Why for the
motivation.

- `src/setup/mod.rs:166`: `Found::new` copies the identifier, the name, the model and the further
  identifiers of an mDNS answer as they are.
- `src/config_store.rs:74`: `DeviceConfig::check` accepts a name and an identifier only when
  `is_one_line(text, 255)` is true (`src/logging.rs:75`): at most 255 characters, no control
  character, no U+2028 or U+2029. It accepts an empty identifier.
- `src/setup/mod.rs:422`: `checked` ends the setup with `OTHER` for a device that fails the check.
  It runs after the PIN.
- `src/setup/mod.rs:583`, `:605`, `:316`: the log lines `pairing with`, `paired with` and
  `linked to` write the found name and model as they are.
- `src/setup/pages.rs:35`: the options page has the item `Not in the list: no change` with the
  value `""`. `configure` (`src/setup/mod.rs:301`) links to the found Apple TV with that id.
- `src/device/discovery.rs:103`: `apply` takes the found name and identifiers at each connect.
  `src/driver/manager.rs:773`: a device that then fails the check logs `found values not saved`.
- `src/setup/mod.rs:558`: `discovery_failed` always gives `SetupError::other`. `setup_error`
  (`:531`) gives `timeout` and `connection_refused` for a failed pairing.
- `src/setup/mod.rs:665`: `pair_again` awaits `Network::find` with no page. `configure_device`
  (`:688`) and `start_pairing` (`:628`) show a page with `ui.wait_for`.
- Tests: `search_and_store_errors_have_kind_and_text` and
  `failed_steps_end_the_setup_with_their_error` (`src/setup/tests.rs`) expect `OTHER` for a failed
  scan. No test configures a device or pairs again with a failed scan.

## Goals / Non-Goals

**Goals:**

- A found name or model never breaks a log line and never fails the setup after the PIN.
- A found Apple TV that cannot be stored or chosen safely is not offered.
- A failed search has the error kind of its error, and `Pair a device again` shows a page
  during its search.

**Non-Goals:**

- Changing an identifier: a changed identifier would not match the Apple TV on the network.
- The check of a stored device and the reader of `config.json` stay as they are.

## Decisions

- **One cleaning function for the setup and the running driver.** `logging::one_line` removes the
  characters that `breaks_line` names and cuts to a limit; `config_store::clean_text` calls it
  with the limit of the check, so a cleaned text always passes the check. A text that needs no
  change is not copied. Alternative: escape the characters. Rejected: the pages would show the
  escapes.
- **A found Apple TV always has a name in the setup.** `found_name` gives the cleaned name, else
  the cleaned model, else `Apple TV`. `Found::from_parts` calls it, so the pages, the log and the
  stored device have the same name. A name that is not empty is not copied a second time.
  Alternative: store the empty name. Rejected: the choice page and the Remote would show a device
  without a name.
- **Identifiers are filtered, not cleaned.** `config_store::usable_id` is true for an identifier
  that is not empty and passes the check. `Found::from_parts` leaves out a device whose main
  identifier is not usable, and drops such further identifiers. `discovery::apply` skips them too: else the
  running driver would add an identifier that the setup dropped, and warn at each connect.
- **ADR 0019.** No test device showed a name with a control character, an identifier that the
  check refuses, or an empty identifier. This is the small fix that cannot make the result worse:
  a name that is fine is not changed, and an Apple TV whose identifier fails the check could not
  be stored. An Apple TV with an empty identifier is left out by choice: it could be stored, but
  the options page linked a device to it by mistake. `Pair a device again` for such a stored
  device ends with the not-found error.
- **The search error kind follows the root cause.** `discovery_failed` gives `timeout` for
  `Timeout` and `NoAnswer`, `connection_refused` for `Io` and `NoEndpoints`, else `other`, as
  `setup_error` does. The text stays `SEARCH_FAILED`.
- **The search page of `pair_again` is its own requirement** in the `setup-flow` delta
  (`Pair a device again shows the search page`); `Pair a device again keeps the device` stays as
  it is.
- **`pair_again` reuses the search page** of `configure_device` (`Searching for Apple TV devices`,
  id `scan`) through `ui.wait_for`. The library shows it only when the search takes longer than
  its page delay.

## Risks / Trade-offs

- [Two Apple TVs get the same name after the cleaning] → The choice page also shows the address,
  and the options page the identifier.
- [A name of only control characters becomes empty] → The setup takes the cleaned model as the
  name, or `Apple TV` when the model is empty too (`found_name` in `src/setup/mod.rs`); the
  running driver keeps the stored name.
- [An Apple TV with a main identifier that fails the check cannot be set up] → It could not be
  stored before either. No test device showed one.
- [An Apple TV with an empty main identifier cannot be set up, and a stored device of one ends
  `Pair a device again` with the not-found error] → Chosen: the options page linked a device to
  it by mistake. No test device showed one.
- [A Remote treats `TIMEOUT` or `CONNECTION_REFUSED` of a search in another way than `OTHER`] →
  A failed pairing gives the same kinds today.

## Migration Plan

- Bounds: none new. The 255 character limit of the check now also cuts a found name.
- Verification: unit tests, default features: `one_line_removes_line_breaks_and_cuts` and the
  property test `one_line_gives_one_line` (`src/logging.rs`),
  `found_texts_pass_the_check_of_a_device`, `found_parts_are_cleaned_and_bad_ids_left_out`,
  `search_and_store_errors_have_kind_and_text`,
  `failed_steps_end_the_setup_with_their_error`, `options_page_after_a_failed_search_has_no_list`,
  `pairing_again_with_a_failed_search_ends_the_setup`, `pairing_again_shows_the_search_page`
  (`src/setup/tests.rs`), `update_cleans_the_name_and_skips_bad_ids`
  (`src/device/discovery.rs`). No remote-sim test: a real Apple TV does not give such a name, and
  a failed search needs a broken network.
- Nothing to migrate. A rollback reverts the commit.

## Open Questions

None.
