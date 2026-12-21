# ADR 0015 — Image bytes go to the library artwork store; Apple CDN URLs go to the Remote as they are

|                |                                                                                        |
| -------------- | -------------------------------------------------------------------------------------- |
| **Status**     | Accepted                                                                               |
| **Supersedes** | — (none)                                                                               |
| **Date**       | 2026-12-19                                                                             |
| **Deciders**   | uc-intg-appletv maintainers                                                            |
| **Related**    | change `media-player`, ADR 0002, PR #31 (`d4bc42d`), `541ea65`, `18075cd`              |

## Context

The Remote shows the image of the playing item from the URL in `media_image_url`. An Apple TV
gives the image in one of two ways:

- Many Apple apps give a URL of the Apple image server (CDN), often as a template with the size
  in it. The Remote can load this URL itself.
- Other apps give no URL. Then the image comes as bytes: with the item over Companion, or from a
  fetch over MRP. The Remote cannot load bytes, so the driver must give it a URL that it serves,
  or put the image into the message.

The URL of a served image must have an address that the Remote can reach. A driver that listens
on all interfaces does not know this address from its own settings. `541ea65` took the address
of the Remote connection for this reason.

During the move to the UC Rust integration library (PR #31, squash `d4bc42d`), the driver first
served images with an HTTP listener of its own, on its own port (`UC_ARTWORK_PORT`). In the same
pull request it moved to the artwork store of the library, which loads, scales, keeps and serves
images on the WebSocket port, and gives each Remote the URL with the address that it is connected
to. The own listener, its port setting and its image store were removed. The own listener existed
only because Unfolded Circle declined an HTTP route in the library at first (a maintainer note of
2026-12-12). The commit gives what the library does, not why it was chosen. The maintainer
(2026-12-18): "should we use the artwork feature from the lib also? it can scale the images for us
and such". The maintainer (2026-12-12), for the whole move: "use the new code in the lib and remove
what we have here ...". So the library scales the images, and the driver drops its own code for
HTTP, limits and file handling. Reason (reconstructed), also: one port instead of two.

`18075cd` set the size limit to 16 MB: the library default of 100 MB is more than the Remote
needs for the images of a few Apple TVs. A choice of 2026-12-18 took 16 MB over 24 MB and 32 MB:
the same as the Android TV driver, and the least flash use on the Remote.

The choice to send CDN URLs as they are, with no download through the driver, was made on
2026-12-18 and not written in a commit. A maintainer note of 2026-12-18 gives the reason: no gain
for users today, and more dependencies and code.

## Decision

**Image bytes go to the artwork store of the library.** The driver loads the bytes from
Companion, or from an MRP fetch at a width of 480, into the store of its device. The artwork id
of the Apple TV names the image, so the same image keeps its URL. The store keeps the images in
the folder `artwork` of the data folder, up to 16 MB by default (`UC_ARTWORK_CACHE_SIZE_MB`
changes it), and serves them as `GET /artwork/<name>/normal` on the WebSocket port, with the
address that each Remote is connected to. The images of a removed device are deleted.

**Apple CDN URLs go to the Remote as they are.** A URL template gets the size 480 x 480. The
driver does not download these images and does not serve them.

Alternatives considered:

- **An own HTTP listener for the images.** Used for a short time during the move to the library,
  then replaced: code for HTTP, limits and files that the library has. Reason (reconstructed),
  also: a second port.
- **Download CDN images and serve them from the store.** Rejected: the Remote loads the URL
  itself, so this gives the user nothing today, and it needs more dependencies and more code.
- **Put every image into the message as data.** Rejected: large messages, more than 100 KB for each
  image change (a choice of 2026-12-12); the library does this only for an image that it cannot
  keep.

## Consequences

**Positive**

- One port for the Integration API and the images.
- CDN images cost the driver no memory, disk or traffic.
- The same artwork id gives the same URL, so the Remote can use its own cache.

**Negative / costs**

- A CDN URL works only when the Remote can reach the Apple image server.
- Image bytes take up to 16 MB in the data folder by default.
- A proxy between the Remote and the driver needs `UC_ARTWORK_BASE_URL`.
