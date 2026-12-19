# media-artwork Specification

## Purpose

Defines which image the media player shows for the current item, where the image comes from, and
how the driver keeps and serves images that the Apple TV sends without a URL.

## Requirements

### Requirement: Apple image URLs are sent as they are
When the app gives an image URL, the driver SHALL send it in `media_image_url` as it is, with no
download. A URL template with a size SHALL get the size 480 x 480.

#### Scenario: A song with a CDN image
- **WHEN** the Music app gives an image URL template for the song
- **THEN** `media_image_url` is that URL with the size 480 x 480

### Requirement: Image bytes are served by the driver
When the app gives no image URL, the driver SHALL use the image that Companion sends with the
item, or else fetch the image over MRP at a width of 480. It SHALL scale and keep the image, serve
it on the WebSocket port as `/artwork/<name>/normal`, and send that URL in `media_image_url`.
Each Remote SHALL get the URL with the address that it is connected to, unless
`UC_ARTWORK_BASE_URL` sets the start of the URLs.

#### Scenario: An app without an image URL
- **GIVEN** `UC_ARTWORK_BASE_URL` is not set
- **WHEN** an app plays an item with no image URL, and Companion sends a JPEG image for it
- **THEN** `media_image_url` is a URL of the driver with the address that the Remote uses, and a
  GET of it returns the image

### Requirement: The same artwork id keeps its URL
The driver SHALL name a kept image by the artwork id of the Apple TV, so the same image keeps the
same URL and is not stored twice. An image without an artwork id SHALL be named by its data.

#### Scenario: An item plays again
- **WHEN** an item with no image URL plays again with the same artwork id as before
- **THEN** `media_image_url` is the same URL as before

### Requirement: Image cache size limit
The kept images SHALL be in the folder `artwork` of the data folder, at most 16 MB (16,000,000
bytes) by default. `UC_ARTWORK_CACHE_SIZE_MB` SHALL set another limit; by a rule of the library,
`0` keeps at most 8 MiB in memory only, and a value that cannot be read stops the start (see
`driver-runtime`). At the limit, the images not used for the longest time SHALL be removed. An
image that cannot be kept SHALL be sent in the message, and is not shown when it is too large.

#### Scenario: The cache is full
- **WHEN** the default limit applies and a new image would make the kept images larger than
  16 MB
- **THEN** the driver removes the images that were not used for the longest time

#### Scenario: A cache size that cannot be used
- **WHEN** the driver starts with `UC_ARTWORK_CACHE_SIZE_MB` set to `abc`
- **THEN** the driver does not start (see `driver-runtime`)

### Requirement: Image formats
Only JPEG, PNG, WebP and GIF images SHALL be shown. An image in another format, for example
HEIC, SHALL NOT be shown: the rule for a failed fetch or load applies.

#### Scenario: A HEIC image
- **WHEN** the Apple TV sends a HEIC image for the item
- **THEN** the driver logs the warning `[<name>] artwork failed: <reason>` and does not show
  the image

### Requirement: No image while nothing is known to play
The driver SHALL show an image only while a playback state is known. Without an image, it SHALL
send an empty `media_image_url` while the Apple TV is awake. While it is asleep, the clear of the
media attributes applies (see `media-player`).

#### Scenario: Nothing plays any more
- **WHEN** the Apple TV is awake and reports no playback state any more
- **THEN** `media_image_url` is empty

### Requirement: The image of the item before stays while the new one loads
When a new item starts and its image is fetched or loaded, the image that showed before SHALL stay
while the fetch or load runs. When Companion sent the image and the item has an image seen before,
that image SHALL show during the load. A result for an item that no longer plays, or one
that started before a newer image update, SHALL NOT be used.

#### Scenario: The next song
- **GIVEN** the image of a song shows
- **WHEN** the next song starts and the fetch of its image runs
- **THEN** the image of the song before stays while the fetch runs

### Requirement: An image seen before for the item
The driver SHALL remember the image of the last 32 items, by title, artist and album. It SHALL
remember only images that it serves itself, never Apple image URLs. Items without title, artist
and album SHALL get no image seen before. An item key that got more than one image SHALL keep no
image.

#### Scenario: One title with different images
- **GIVEN** two programs with the same title and no artist or album showed different images
  that the driver served
- **WHEN** a program with this title plays again while only Companion is connected and no image
  data comes
- **THEN** the media player shows no image seen before for the program

### Requirement: A fetch that finds an image
When a fetch over MRP finds an image, the driver SHALL load it, remember it for the item, and show
it. When the load fails, the rule for a failed fetch or load applies.

#### Scenario: An image from MRP
- **WHEN** an app plays an item with no image URL and no image data, and the fetch finds a JPEG
  image
- **THEN** `media_image_url` is a URL of the driver for that image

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

### Requirement: A fetch or load that fails
When a fetch fails, other than by a closed connection or the answer that no app plays, or a load
fails, other than at the removal of the device or the stop of the driver, the driver SHALL log the
warning `[<name>] artwork failed: <reason>`. It SHALL then show the first of these that exists: the
image that this item showed already; the image seen before for the item; no image. The image of the
item before SHALL NOT stay, also when that item lasted less than 2 s.

#### Scenario: A failed fetch after a short item
- **WHEN** the fetch for a new item fails, the item showed no image yet, the item before lasted
  1 s, and no image was seen before for the item
- **THEN** the driver logs the warning `[<name>] artwork failed: <reason>` and `media_image_url`
  is empty

### Requirement: The answer that no app plays
When the Apple TV answers a fetch that no app plays, the shown image SHALL stay, also when it is
the image of the item before.

#### Scenario: No app plays
- **WHEN** a new item starts while the image of the item before shows, its fetch starts at once,
  and the Apple TV answers the fetch that no app plays
- **THEN** the image of the item before stays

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

### Requirement: An item with no metadata gets no image
An item without title, subtitle, artist, album, series name and artwork id, and with no image URL
or image data, SHALL get no image, and the image of the item before SHALL NOT stay. Some apps send
such an item when they close their player.

#### Scenario: An app closes its player
- **WHEN** the Apple TV reports an item with no metadata, no artwork id, no image URL and no image
  data
- **THEN** the driver clears the image

### Requirement: A fetch over a connection that closes
When MRP closes during a fetch and the connection stays open, the fetch SHALL NOT count as failed:
the item waits for MRP, and the fetch SHALL be made again over the next MRP connection. When the
whole connection closes during a fetch, the driver SHALL start the fetch again at the next
connect, or the item waits for MRP.

#### Scenario: MRP closes during a fetch
- **WHEN** MRP closes while the image of the current item is fetched, and MRP connects again
- **THEN** the driver fetches the image again and logs no warning

### Requirement: Images of a removed device are deleted
When a device is removed, the driver SHALL delete its kept images. The images of other devices
SHALL stay. When the images cannot be deleted, the driver SHALL log
`[<name>] cannot remove the artwork: <reason>` and still remove the device.

#### Scenario: Remove one of two devices
- **WHEN** the setup removes one of two configured Apple TVs
- **THEN** the kept images of that Apple TV are deleted and the images of the other stay

#### Scenario: The images cannot be deleted
- **WHEN** the setup removes an Apple TV and its kept images cannot be deleted
- **THEN** the driver logs the warning `[<name>] cannot remove the artwork: <reason>`, and the
  Apple TV is still removed
