# Design

## Context

Current State Analysis, measured at commit `3b33e02` (`main`). See proposal.md - Why for the
motivation.

- `src/driver/position.rs:67-97`: `PositionFilter::same_position` returns `false` when the state
  or the length of the change is not the known one (`:76-80`), before it compares the pair with the
  sent pair (`:81-84`). So an identical pair is sent again with a new state or length.
- `same_start` (`:32-37`) and its tolerance of 1 ms (`:20`), `forget_pair` (`:102-104`) and the
  clear of the media in `apply` (`:119-122`) are not part of the change.
- Tests: `a_state_change_with_the_same_start_still_sends_the_pair` (`:292`) has 5 cases. 2 of
  them have the identical pair: `PAUSED` with the same pair, and a new length with the same pair.
- Living spec `media-position`: 3 requirements name the behavior. "A pair that gives the Remote
  nothing new is left out" says "A new state or length SHALL always send the pair". "A resume
  sends a new time" says that a change of the state sends the pair again. The scenario "The next
  song with the same position values and a new length" of "A new item sends the position" expects
  the pair for the same position and time stamp.

## Goals / Non-Goals

**Goals:**

- A pair with the position and the time of the sent pair is never sent again.

**Non-Goals:**

- The same-start rule and its tolerance, `forget_pair`, the clear of the media.
- A new time for a pair that the driver does not send (no restamp).

## Decisions

- **The compare with the sent pair comes first in `same_position`**, before the compare of the
  state and the length. Nothing else in the function changes. Alternative: keep the order and send
  the pair with the time of now. Rejected: the driver does not make up a time, and the Remote has
  the right pair.
- **Scenarios that change:**
  - "The next song with the same position values and a new length": the Remote gets the new
    length and no pair. In practice the time stamp of a new item differs from the one before, so
    the pair is not identical and is sent; the scenario "The next song at the same position" covers
    that case and does not change.
  - "Play after pause" does not change: the Apple TV reports a new time stamp at the resume, so the
    pair is not identical. The requirement text gets the exception for an equal pair.
  - A new scenario "The state changes and the pair is the sent one" in "A pair that gives the
    Remote nothing new is left out".

## Risks / Trade-offs

- [A Remote counts from an old time after a state change] → The time of an identical pair is the
  time that the Remote has, so a new send would change nothing. A pair with another time is still
  sent with a new state or length.

## Migration Plan

- Bounds: none new. The tolerance of the same-start check stays 1 ms.
- Verification: unit tests, default features:
  `the_sent_pair_is_not_sent_again_with_a_new_state_or_length` (fails without the change),
  `a_state_change_with_the_same_start_still_sends_the_pair` (now without the 2 identical cases),
  and the other tests of `src/driver/position.rs`. No remote-sim test: an identical pair with a
  new state cannot be forced on a real Apple TV.
- Nothing to migrate. A rollback reverts the commit.

## Open Questions

None.
