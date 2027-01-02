# Device notes

Behavior of the Apple TV and of tvOS that the driver or its tests depend on. This page is an
index: each row links to the text that describes the behavior and what the driver does with it.
Add a row when a new behavior is seen on a real device.
[ADR 0019](adr/0019-a-fix-for-an-unseen-apple-tv-case-waits-for-device-evidence.md) says when
such a behavior gets a fix.

The tested devices and tvOS versions are in [README.md, Requirements](../README.md#requirements).
The column "tvOS" names a version only where the linked text names one.

| Behavior | tvOS | Described in |
|----------|------|--------------|
| With HDMI CEC, the Apple TV reports no volume level and no mute, and cannot set the mute. | | [README.md, Volume](../README.md#volume) |
| The Apple TV does not report the app in front and the current account. | | [README.md, Apps and accounts](../README.md#apps-and-accounts) |
| A play/pause command goes to the app that plays or has a paused item. The Play/Pause key goes to the app on the screen. | | [README.md, Playback](../README.md#playback) |
| Fast-forward and rewind depend on the app. | | [README.md, Playback](../README.md#playback) |
| Siri stops listening after about 5 seconds of silence. | | [README.md, Siri](../README.md#siri) |
| With _Require Password_ on, the Apple TV shows no PIN in a pairing. | | [README.md, AirPlay password](../README.md#airplay-password) |
| The Apple TV locks its password check after 7 wrong AirPlay passwords. How long the lock lasts is not known. | | [ARCHITECTURE.md, Refused AirPlay password](ARCHITECTURE.md#refused-airplay-password) |
| With _Allow Access_ on _Only People Sharing This Home_, the Apple TV refuses the connection for the media info. | | [ARCHITECTURE.md, Home-only access](ARCHITECTURE.md#home-only-access) |
| Right after a wrong PIN, the Apple TV refuses a new pairing for a short time. | | [ARCHITECTURE.md, Pairing](ARCHITECTURE.md#pairing) |
| A sleeping Apple TV refuses the end of a fast forward or rewind. | | [ARCHITECTURE.md, Lost ends](ARCHITECTURE.md#lost-ends) |
| The key up of Menu or Home wakes the Apple TV, also without its key down. | | [ARCHITECTURE.md, Lost ends](ARCHITECTURE.md#lost-ends) |
| tvOS can ignore a Wake key. | | [ARCHITECTURE.md, Wake](ARCHITECTURE.md#wake) |
| The Apple TV can keep the media controls of a paused app whose item it no longer has, and sends no change for that. | | [ARCHITECTURE.md, Reads and polls](ARCHITECTURE.md#reads-and-polls) |
| The Apple TV keeps a paused item as now playing after the user went to the Home Screen. | | [ARCHITECTURE.md, Home Screen clear](ARCHITECTURE.md#home-screen-clear) |
| Siri over MRP gave no answer in tests. | 27.2.1 | `siri_wake` in [remote-sim, Checks in detail](../tools/remote-sim/README.md#checks-in-detail) |
| A Siri that is held past the end of listening can leave the dimmed Siri overlay on the Apple TV. | 27.2.1 | [remote-sim, Siri checks](../tools/remote-sim/README.md#siri-checks) |
| The Apple TV app lists commands, but not shuffle or not repeat. | 27.2.1 | `unlisted` in [remote-sim, Checks in detail](../tools/remote-sim/README.md#checks-in-detail) |
| A new queue of the Music app plays in the background. An app that played is paused and stays on the screen. | 27.3.1 | [ARCHITECTURE.md, Apple Music](ARCHITECTURE.md#apple-music) |
| After a start song of a new queue, _Previous_ goes to the songs before it. | 27.3.1 | [ARCHITECTURE.md, Apple Music](ARCHITECTURE.md#apple-music) |
| A queue with a song id that Apple does not know is refused. The Music app stops, and its old queue is gone. | 27.3.1 | [ARCHITECTURE.md, Apple Music](ARCHITECTURE.md#apple-music) |
| A queue works while the Music app does not run. The Apple TV does not check the album id of a queue. A queue for a user without an Apple Music subscription was refused with handler status 104. | 27.3.1 | [ARCHITECTURE.md, Apple Music](ARCHITECTURE.md#apple-music) |
