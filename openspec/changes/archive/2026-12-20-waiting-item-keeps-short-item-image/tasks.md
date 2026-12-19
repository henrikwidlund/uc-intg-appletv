# Tasks

## 1. The order for a waiting item

- [x] 1.1 In `src/device/actor/artwork.rs`, `wait_for_mrp_artwork` shows the image seen before for the item only when `Snapshot::keep_artwork` is false; update its doc
- [x] 1.2 In `artwork_fetched`, remember the image of the short item only when `ItemArtwork::get` gives no image for the item key
- [x] 1.3 Change `cached_image_is_shown_until_mrp_connects` to a long item before, and add `short_item_comes_before_the_cached_image`: a waiting item and a fetch with no image both keep the image of the short item, and the image seen before stays remembered

## 2. Records

- [x] 2.1 Add a `CHANGELOG.md` entry under Fixed
- [x] 2.2 Write the `media-artwork` delta (modified requirements "A fetch that finds no image" and "An item that waits for MRP") and run `openspec validate --changes --strict`; the archive merges it into `openspec/specs/`

## Workflow follow-up

- Archived after commit `2b79563` on `main`; no pull request implements it.
