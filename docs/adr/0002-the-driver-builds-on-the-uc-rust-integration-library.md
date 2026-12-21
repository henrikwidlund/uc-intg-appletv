# ADR 0002 — The driver builds on the UC Rust integration library, not on its own Integration API server

|                |                                                        |
| -------------- | ------------------------------------------------------ |
| **Status**     | Accepted                                               |
| **Supersedes** | — (none)                                               |
| **Date**       | 2026-12-19                                             |
| **Deciders**   | uc-intg-appletv maintainers                            |
| **Related**    | change `driver-runtime`, PR #31 (`d4bc42d`), `6b2d05c`, docs/ARCHITECTURE.md "Components" |

## Context

A driver for the Remote must serve the Integration API: a WebSocket server, the mDNS
announcement, the sessions of each Remote with standby and subscriptions, the entity states,
the setup runs, the voice sessions, and images for the media player. Until PR #31 the driver
had all of this as its own code: an actix WebSocket server, a controller, JSON entity code, its
own setup pages and its own logger.

Unfolded Circle maintains the UC Rust integration library (`ucr-integration`,
unfoldedcircle/integration-rust-sdk) for this. It covers the same parts, and other drivers use it.

PR #31 and the commits in it say what moved, not why the driver moved. The reasons below name
their source; a reason without one is reconstructed.

## Decision

**The library serves the Integration API.** It runs the WebSocket server, the mDNS
announcement, the Remote sessions with standby and subscriptions, the entity states, the setup
runs (see ADR 0009), the voice sessions, the artwork store, the log output with the log level
page, message tracing, and the configuration files.

**The driver keeps what is specific to the Apple TV:** one device actor per Apple TV with its
own connect loop, the use of ratv, the entity values and commands, and the setup steps of an
Apple TV.

**The library is pinned to a commit.** No release of the library has the crate yet; the driver
and the library share one `uc_api` version. A library bump is its own commit and is checked
against the driver (for example `6b2d05c`, the bump to library commit `a27ce7a`).

Reasons:

- Less own code that must follow the Integration API and be reviewed. The maintainer
  (2026-12-12): "use the new code in the lib and remove what we have here ...".
- The driver drops its own actix code for the plain Tokio library. The maintainer (2026-12-11): "we
  should plan how to move from our manually rolled actix to the pure tokio sdk".
- (reconstructed) The same behavior as other drivers of the Remote, for example the common setup
  pages, which the library has in many languages.
- (reconstructed) Fixes and features of the library reach the driver with a bump.

Alternatives considered:

- **Keep the own actix server and controller.** Rejected for the reasons above. It was the
  approach until PR #31.
- **An own HTTP listener for the images.** Used during the work on PR #31, while the library had
  no image store. Replaced by the artwork store of the library ("Use the artwork store of the
  library" in `d4bc42d`).
- **An own logger.** Kept during the work on PR #31, because the library logger then lost debug
  lines in the log export of the Remote and could not set debug for the driver only. Replaced
  when the library could do both (unfoldedcircle/integration-rust-sdk#155 and #162; "Use the
  logger of the library" in `d4bc42d`).

## Consequences

**Positive**

- The driver code is about the Apple TV; the Integration API code is shared with other drivers.
- The common setup pages are translated.
- Tests of the driver use the test Remote of the library (`TestRemote` in `ucr-integration-testing`).

**Negative / costs**

- The pin is a git commit, not a release. Each bump can change behavior that users see, for
  example setup texts, and needs a check.
- A need of the driver that the library does not cover waits for Unfolded Circle or needs a
  workaround in the driver.
- Behavior of the library is part of what users see, so the specs of this driver describe some
  of it, as observed at the pinned commit.
