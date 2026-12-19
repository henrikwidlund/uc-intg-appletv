# Proposal

## Why

A new item without an image can keep the image of a short item before it, for example the channel
logo that a TV app shows for a moment before the program. After a fetch that finds no image, this
image comes before the image seen before for the item. While the item waits for MRP, the order was
the reverse. So the same item could show one image while it waits and another after the fetch.
After a fetch with no image, the image of the short item was also remembered for the item. When
the item had an image seen before, it then had two images and kept none, so its image was lost.

## What Changes

- While an item waits for MRP, the image of a short item before comes before the image seen before
  for the item, in the order of a fetch that finds no image.
- A waiting item does not remember the image of the short item for itself: the fetch can still
  find an image.
- After a fetch with no image, the image of the short item is remembered for the item only when no
  image was seen before for it.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `media-artwork`: modified requirements "A fetch that finds no image" and "An item that waits
  for MRP".

## Impact

- Integration API messages: `entity_change` with `media_image_url` of the media player.
- Apple TV protocols: the MRP now playing artwork request; Companion now playing info.
- No tvOS version dependency.
- Code: `src/device/actor/artwork.rs` and its tests, `CHANGELOG.md`.
- No work needed in ratv or in the library.
- No new dependencies.
