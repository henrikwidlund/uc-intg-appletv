# Spec Delta

## MODIFIED Requirements

### Requirement: A fetch that finds no image
When a fetch finds no image, the driver SHALL show the first of these that exists: the image that
this item showed already; the image of the item before, if that item lasted less than 2 s, counted
from its last new artwork id when it got one; the image seen before for the item; no image. Some
apps send a channel logo with a short first item, then the program without an image. The image of
the item before SHALL be remembered for this item only when no image was seen before for it.

#### Scenario: A channel logo before the program
- **WHEN** a TV app shows an item with a channel logo for 1 s, then the program, and the fetch
  for the program finds no image
- **THEN** the program shows the channel logo

#### Scenario: No image and a long item before
- **WHEN** the fetch for a new item finds no image, the item showed no image yet, the item before
  lasted 1 min, and no image was seen before for the item
- **THEN** `media_image_url` is empty

#### Scenario: A channel logo before a program with an image seen before
- **GIVEN** a program with a title and no artist or album showed an image that the driver served
- **WHEN** a TV app shows an item with a channel logo for 1 s, then the program, and the fetch for
  the program finds no image
- **THEN** the program shows the channel logo, and the image seen before for the program stays
  remembered

### Requirement: An item that waits for MRP
An item whose image must be fetched SHALL wait while MRP is not connected or the first now playing
value over MRP is not used yet (see `device-state-sync`). While it waits, the driver SHALL show the
first of these that exists, as after a fetch that finds no image: the image that this item showed
already; the image of the item before, if that item lasted less than 2 s; the image seen before for
the item; no image. It SHALL NOT remember the image of the item before for this item.

#### Scenario: MRP is not connected yet
- **GIVEN** a program with a title and no artist or album showed an image that the driver served
- **WHEN** the program plays again after an item that lasted 1 min, while only Companion is
  connected and no image data comes
- **THEN** the media player shows the image seen before for the program until MRP can fetch it

#### Scenario: A channel logo before a program that waits for MRP
- **GIVEN** a program with a title and no artist or album showed an image that the driver served
- **WHEN** a TV app shows an item with a channel logo for 1 s, then the program, while only
  Companion is connected and no image data comes
- **THEN** the media player shows the channel logo until MRP can fetch the image of the program
