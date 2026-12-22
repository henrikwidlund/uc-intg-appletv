# Tasks

## 1. Leave out the sent pair

- [x] 1.1 Move the compare with the sent pair before the compare of the state and the length in `PositionFilter::same_position` (`src/driver/position.rs`) and update its doc
- [x] 1.2 Tests: add `the_sent_pair_is_not_sent_again_with_a_new_state_or_length`, which fails without the change; take the 2 identical cases out of `a_state_change_with_the_same_start_still_sends_the_pair`
- [x] 1.3 No remote-sim test: an identical pair with a new state cannot be forced on a real Apple TV

## 2. Records

Phase 2 depends on phase 1: it describes its behavior. No shared files.

- [x] 2.1 Update the position section of `docs/ARCHITECTURE.md`
- [x] 2.2 Add the `CHANGELOG.md` entry
- [x] 2.3 Write the `media-position` delta and run `openspec validate --changes --strict`; the archive merges it into `openspec/specs/`
