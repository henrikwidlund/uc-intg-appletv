# ADR 0039 — The search features follow the Apple Music developer token

|                |                                                                          |
| -------------- | ------------------------------------------------------------------------ |
| **Status**     | Accepted, supersedes part of ADR-0035                                    |
| **Supersedes** | [ADR 0035](0035-the-media-player-features-follow-what-the-apple-tv-reports.md), only this part: the paragraph that starts "A feature changes only when the Apple TV reports its value" (also its sentences on the features when the driver adds the Apple TV, and after a rename and a restart), for the features `search_media` and `search_media_classes` only. |
| **Date**       | 2027-01-01                                                               |
| **Deciders**   | uc-intg-appletv maintainers                                              |
| **Related**    | change `apple-music-browse`, capability `media-player`, [ADR 0026](0026-the-driver-browses-the-apple-music-library-with-the-rest-api.md), [ADR 0027](0027-how-the-musickit-developer-token-reaches-the-driver.md), [ADR 0035](0035-the-media-player-features-follow-what-the-apple-tv-reports.md) |

## Context

The media player gets Apple Music search (ADR 0026). Search needs a MusicKit developer token,
which the user enters in the setup (ADR 0027). Without a token, a search cannot work, so the
media player should not offer it.

ADR 0035 says that a feature changes only when the Apple TV reports its value, and that the
media player keeps its features while the Apple TV is not connected. The Apple TV does not report
anything about search: the developer token is a setting of the driver. A user who enters the
token while the Apple TV is asleep or away expects the search on the Remote at once.

## Decision

**The features `search_media` and `search_media_classes` follow the stored Apple Music developer
token, not the Apple TV.**

- While a token is stored, the media player lists both features. While none is stored, it lists
  neither.
- A token that the setup stores or removes changes the features at once, also while the Apple TV
  is not connected.
- When the driver adds the Apple TV, the media player has the search features only while a token
  is stored. A rename and a restart after a panic keep them as the stored token says.
- All other features keep the rules of ADR 0035.

Reason: a choice of the maintainer on 2027-01-01. This decision does not depend on Apple, so it is
accepted with the pull request that builds it, not after the run with a real developer token that
ADR 0026 and ADR 0027 wait for.

Alternatives considered:

- **Always list the search features.** Rejected: without a token every search fails.
- **A scope note that ADR 0035 covers only the features that the Apple TV reports.** Rejected: it
  would read an accepted ADR in a new way without a record.

## Consequences

**Positive**

- The Remote shows search only when it can work.
- The features change without waiting for the Apple TV.

**Negative / costs**

- One more reason for a new definition of the media player, also while the Apple TV is away.
