# Design

## Context

Current State Analysis, measured at commit `b3365f9` (`main`). See proposal.md - Why for the
motivation.

- `src/device/actor/artwork.rs` (1557 lines).
  - `AppleTvActor::artwork_fetched`, arms for a fetch with no image (`:348-375`): an image of this
    item stays (`:348`); else the image of a short item before (`Snapshot::keep_artwork`, `:354`)
    with the hold `ShortItem`, and the shown image is remembered for the item (`:361`); else the
    image seen before for the item (`show_cached`); else no image. The remember at `:361` turns
    an item key with an image seen before into a key with no image.
  - `AppleTvActor::wait_for_mrp_artwork` (`:407`): `show_cached` first, then
    `Snapshot::keep_short_item_artwork`, which sets the hold `ShortItem` when `keep_artwork` allows
    it and ends the hold otherwise. It remembers nothing.
  - Test `cached_image_is_shown_until_mrp_connects` (`:615`) pins the old order.
- `src/device/state.rs`: `Snapshot::keep_short_item_artwork` (`:771`), `Snapshot::keep_artwork`
  (`:970`), `ItemArtwork::remember` (`:1085`): a key that gets a second, different image keeps
  none.
- `openspec/specs/media-artwork/spec.md`: "A fetch that finds no image" (`:106`) and "An item that
  waits for MRP" (`:144`) state the two orders.

## Goals / Non-Goals

**Goals:**

- One order for an item without an image, while it waits and after a fetch with no image.

**Non-Goals:**

- A shared helper for both paths: the fetch path logs each case and remembers the kept image, so a
  helper would hide only one condition.
- Changes to the order of the fetch path or to the rule for a failed fetch or load.

## Decisions

- **The short item comes first while the item waits.** `wait_for_mrp_artwork` shows the image seen
  before only when `keep_artwork` is false; else `keep_short_item_artwork` sets the hold. Owner
  decision. Alternative: change the fetch path to the wait order (the channel logo would not stay
  for an item with an image seen before, which is the case the short-item hold is made for).
- **A waiting item does not remember the kept image.** The fetch comes later. If it finds an image,
  `ItemArtwork::remember` would see two images for the key and keep none, so the next play of the
  item would lose its image seen before. Alternative: remember as the fetch path does (simpler to
  read side by side, but loses the cache in this case).
- **A fetch with no image remembers the kept image only for an item with no image seen before.**
  The fetch path checks `ItemArtwork::get` before `remember`. A key with an image keeps it, so the
  next play of the item still finds it. A key that got more than one image (`get` gives none)
  goes through `remember`, which keeps none. Owner decision. Alternative: a new `ItemArtwork`
  method that remembers only for an unknown key (one more method for one caller).

## Risks / Trade-offs

- [The short item was a wrong guess, for example a short song before the next] → The image of the
  item before shows until the fetch ends, as after a fetch with no image. The fetch replaces it.

Bounds: none new.

## Migration Plan

- Verification: the unit tests `cached_image_is_shown_until_mrp_connects` and
  `short_item_comes_before_the_cached_image` in `src/device/actor/artwork.rs`, default features.
- Nothing to migrate: no stored data changes.

## Open Questions

None.
