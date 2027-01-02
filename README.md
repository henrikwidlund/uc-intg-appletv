# Apple TV integration for Remote Two/3 (Rust)

Integration driver for the [Unfolded Circle](https://www.unfoldedcircle.com/) Remote Two and
Remote 3. It controls Apple TV devices on the local network with the
[ratv](https://github.com/henrikwidlund/ratv) library.

The driver id is `appletv_rs`, so it can run next to the Apple TV integration that comes with the
Remote.

Contents:

- [Terms](#terms)
- [Features](#features)
- [Compared to the built-in Apple TV integration](#compared-to-the-built-in-apple-tv-integration)
- [Requirements](#requirements)
- [Install on the Remote](#install-on-the-remote)
  - [AirPlay password](#airplay-password)
  - [Update](#update)
- [Setup options](#setup-options)
- [Simple commands](#simple-commands)
  - [Buttons of the remote entity](#buttons-of-the-remote-entity)
- [Apple Music](#apple-music)
  - [Sign-in page](#sign-in-page)
- [Run on a computer](#run-on-a-computer)
  - [Docker](#docker)
- [Known limits](#known-limits)
  - [Volume](#volume)
  - [Media player controls](#media-player-controls)
  - [Playback](#playback)
  - [Apps and accounts](#apps-and-accounts)
  - [Remote commands](#remote-commands)
  - [Audio outputs](#audio-outputs)
  - [Siri](#siri)
- [Troubleshooting](#troubleshooting)
- [Debug log](#debug-log)
- [Backup and restore](#backup-and-restore)
- [Details](#details): how the driver works inside
  - [Network and wake-up](#network-and-wake-up)
  - [Files](#files)
  - [Press-and-hold](#press-and-hold)
  - [Log format](#log-format)
  - [systemd journal](#systemd-journal)
- [Build](#build)
  - [Release](#release)
  - [Version string](#version-string)
  - [Development](#development)
  - [Device tests](#device-tests)
- [Links](#links)
- [Credits](#credits)
- [License](#license)

## Terms

- **Remote**: the Unfolded Circle Remote Two or Remote 3.
- **Apple TV**, **device**: a device is one configured Apple TV with its entities. "Apple TV" is
  the box itself, also one that is only found on the network.
- **Entity**: what the Remote shows and controls for a device, for example the media player and
  the remote entity.
- **Standby**: always the standby of the Remote. An Apple TV sleeps or is asleep.
- **Hold**, **release**: a hold is a held button of the Remote, and the release is its end.
- **`hold` value**: the `hold` parameter of a command of the remote entity, a time. It is not a
  hold as above.

## Features

- **Media player**: power, playback, seek, fast forward and rewind, skip, chapters, volume and mute,
  repeat and shuffle, audio track and subtitles, captions on and off, navigation, swipes, channel
  up and down, Guide, Context Menu, Play/Pause hold, App Switcher, Control Center, Screensaver,
  like and dislike, app list, audio outputs, browse (apps and Up Next) and play media.
  Browse, search and play of [Apple Music](#apple-music) with your own developer token (not
  tested yet).
  It shows title, artist, album, artwork, position, duration and media type. When an item has no
  image, it shows the icon of the app that plays it. The simple command `CLEAR_IMAGE_CACHE` makes
  the driver forget the images that it remembers for items.
- **Remote**: on, off and toggle, buttons, hold, repeat and button sequences. It has a UI page
  with App Switcher, Screensaver, Control Center and Guide.
- **Selects**: app, audio output, audio language, subtitles, account, chapter, Up Next, playback
  speed, shuffle and repeat.
- **Sensors**: app, audio output, audio language, subtitles, playback speed, shuffle and repeat
  (the same values as the selects), episode, genre, content rating, audio format, live content and
  volume control. The playback speed sensor also shows the speed when the select is empty.
- **Voice assistant**: Siri with the voice button of the Remote.

One pairing with one PIN covers all features.

## Compared to the built-in Apple TV integration

- One PIN for the pairing instead of two.
- Siri with the voice button.
- Repeat, shuffle, audio track, subtitles, browse and play media on the media player. The built-in
  integration has repeat and shuffle turned off.
- Mute and unmute as separate commands, and the mute state is shown. The built-in integration has
  only mute toggle and does not report the mute state. With HDMI CEC, mute and unmute are hidden
  and the mute state is not shown.
- More selects and sensors. The built-in integration has only the app and the audio output.
- A hold time and a delay for remote commands. The built-in integration has only repeat.
- Playback updates come when the Apple TV sends them. The driver asks for playback data only when
  the Remote or the Apple TV wakes. It reads the lists of apps, accounts and AirPlay devices every
  5 minutes. The built-in integration also asks the Apple TV every 10 seconds what plays.
- Entities keep their state while the Remote is in standby. They do not show as unavailable when
  it wakes up.
- _Pair a device again_ in the setup (_Advanced setup_).
- A log level choice in the setup (_Advanced setup_).

The built-in integration has some things that this driver does not have:

- It comes with the Remote firmware and is updated with it.
- The setup is in more languages. In the setup of this driver, the common pages are translated,
  the Apple TV pages are in English only.
- A Top Menu command.

The driver id and the entity ids are different, so activities must be set up again after a change
from one integration to the other.

## Requirements

- Apple TV HD (4th generation) or Apple TV 4K (all generations). Older models, and devices that do
  not report a model, are not shown in the setup.
  Tested with an Apple TV 4K (1st generation) on tvOS 26.6.1 and an Apple TV from 2026 (AppleTV18,1)
  on tvOS 27.3.
- The Apple TV and the Remote (or the computer that runs the driver) are on the same network or
  use an mDNS reflector.
  Multicast DNS (mDNS) must not be blocked.
- On the Apple TV, in the AirPlay settings: set _Allow Access_ to _Everyone_ or to
  _Anyone on the Same Network_. With _Only People Sharing This Home_, the Apple TV refuses the
  driver. See [Troubleshooting](#troubleshooting).
- For the voice assistant, Siri must be on in the Apple TV settings: Settings > General > Siri.
- A fixed IP address for the Apple TV (DHCP reservation) is recommended. The driver then finds the
  Apple TV faster after a restart.

## Install on the Remote

1. Download `uc-intg-appletv-rs-<tag>-aarch64.tar.gz`, for example
   `uc-intg-appletv-rs-v1.2.3-aarch64.tar.gz`, from the
   [releases](https://github.com/henrikwidlund/uc-intg-appletv/releases).
2. Web configurator: Integrations > Add new > Install custom. Choose the file.
3. Start the setup of _Apple TV (Rust)_. On the first page, leave _Advanced setup_ off.
4. The setup searches the network. When it finds nothing, a page says so: check the
   [requirements](#requirements) and choose _Next_ to search again.
5. Choose the Apple TV and enter the PIN that the TV shows. When the Apple TV announces that
   _Require Password_ is on in its AirPlay settings, it shows no PIN: the page
   _AirPlay password_ shows in place of the PIN page. Enter the AirPlay password of the Apple TV
   there. See [AirPlay password](#airplay-password). When the Apple TV announces that
   _Allow Access_ is _Only People Sharing This Home_ in its AirPlay settings, the setup does not
   start the pairing and ends with a text that names the setting.
6. Set the options of the Apple TV. See [Setup options](#setup-options).

Start the setup again to add, remove or configure a device, or to reset the configuration.
Tick _Advanced setup_ on the first page for more: enter the IP address of the Apple TV, back up,
restore, pair a device again, or change the log level. _Remove all devices and set up
again_ starts a new setup. When an Apple TV is paired in it, all other devices are removed.

When an Apple TV rejects the pairing of the driver, the list of devices in the setup shows it
with `!` and _Pair again_. Pair it with _Pair a device again_: tick _Advanced setup_ on the first
page to see it.

When the Apple TV allows only people of its home, the list of devices in the setup shows the
device with `!` and _Change Allow Access on the Apple TV_. See
[Troubleshooting](#troubleshooting).

A first setup replaces the configured devices when it pairs an Apple TV or restores a backup. A
setup that is canceled keeps them. The devices are listed in the order in which they were added.

### AirPlay password

An Apple TV with _Require Password_ on in its AirPlay settings asks for the AirPlay password each
time the driver connects for the media info. Without the right password, the keys, the power
commands and the apps work. The artist, the album, the volume state and the outputs are missing,
and seek, stop, shuffle and repeat do nothing.

- A pairing shows the page _AirPlay password_ in place of the PIN page when the Apple TV
  announces the setting. The Apple TV shows no PIN then. The driver stores the password with the
  device.
- The password has 1 to 255 characters. It is used as entered, also with a space at the end.
- When the Apple TV does not accept the password, the page shows again. The third password that
  the Apple TV does not accept ends the setup.
- _Pair a device again_ asks for the password each time, also when one is stored.
- _Configure a device_ has the field _AirPlay password_ to enter the password later, or again.
  See [Setup options](#setup-options).
- When the Apple TV asks for a password that the driver does not have, or does not accept the
  stored one, the list of devices in the setup shows the device with `!` and
  _AirPlay password needed_. See [Troubleshooting](#troubleshooting).

### Update

Install the new version the same way: _Install custom_ with the new file. Or use the
[Integration Manager](https://github.com/JackJPowell/uc-intg-manager) by JackJPowell.
The configuration and the entities stay.

After an update, add the media player and remote entities again to get new features, UI pages and
simple commands. The Remote keeps the lists that it got when the entity was added. Only the
volume, mute, shuffle, repeat and search features of the media player change while the driver
runs. See [Known limits](#known-limits) and [Apple Music](#apple-music).

## Setup options

For each Apple TV, on the page after the PIN or the AirPlay password and in
_Configure a device_:

- _Change volume on all connected devices_ is on by default. While the media player shows the
  volume slider, the slider then changes all AirPlay outputs that play with the Apple TV, and the
  volume shows their average. Turn it off to change only the Apple TV.

With _Advanced setup_ ticked on the first page, the page also has:

- _IP address (leave empty to search the network)_: leave it empty to find the Apple TV by
  search.
- _When nothing plays, play/pause goes to the app on the screen_ is on by default. Play/pause
  then presses the Play/Pause key when the Apple TV reports that nothing plays, for example
  right after an app was opened. Turn it off to always send the play/pause media command. See
  [Known limits](#known-limits).

Without _Advanced setup_, the play/pause option keeps its value. An IP address that you entered
stays while the Apple TV still has it, or while the search does not find the Apple TV. When the
Apple TV has another address, or when you choose another Apple TV in _Apple TV on the network_,
the driver uses the address that the search found. A link to another Apple TV always ends the
entered address.

_Configure a device_ has two more fields:

- _Apple TV on the network_ links the configured device to an Apple TV that the search found.
  _Not in the list: no change_ keeps the link. It is shown when the Apple TV of the device is
  not in the list. After a tvOS update, choose the Apple TV in the list.
  When the search finds no Apple TV that can be linked, the field is not shown.
- _AirPlay password_ stores the AirPlay password of the Apple TV. Leave it empty to keep the
  stored password. The field is shown when the search found the Apple TV and it announces that
  _Require Password_ is on, when the device is marked with _AirPlay password needed_, or when a
  password is stored. The setup does not check the password. A connected device that a Remote
  uses tries it at once, another device at its next connect. See
  [AirPlay password](#airplay-password).

For the driver, with _Change the log level_ when you run the setup again with _Advanced setup_:

- _Log level_ sets how much the driver writes to the log. See [Debug log](#debug-log).

## Simple commands

An activity or a macro sends a simple command by its name. The media player has these simple
commands:

| Simple command                                                         | What it does                                                                      |
|------------------------------------------------------------------------|-----------------------------------------------------------------------------------|
| `APP_SWITCHER`, `SCREENSAVER`, `CONTROL_CENTER`                        | Open the App Switcher, the screensaver or Control Center.                         |
| `SKIP_FORWARD`, `SKIP_BACKWARD`                                        | Skip forward or backward by the interval of the app.                              |
| `FAST_FORWARD_BEGIN`, `FAST_FORWARD_END`, `REWIND_BEGIN`, `REWIND_END` | Start or end fast forward or rewind.                                              |
| `SWIPE_LEFT`, `SWIPE_RIGHT`, `SWIPE_UP`, `SWIPE_DOWN`                  | Swipe on the touch surface.                                                       |
| `PLAY`, `PAUSE`                                                        | Play or pause.                                                                    |
| `PLAY_PAUSE_KEY`                                                       | Press the Play/Pause key.                                                         |
| `PLAY_PAUSE_HOLD`                                                      | Hold the Play/Pause key for 1 second. Some apps open a menu for the focused item. |
| `LIKE`, `DISLIKE`                                                      | Like or dislike the item.                                                         |
| `NEXT_CHAPTER`, `PREVIOUS_CHAPTER`                                     | Go to the next or the previous chapter.                                           |
| `CAPTIONS_TOGGLE`                                                      | Turn the captions of the playing item on or off.                                  |
| `CLEAR_IMAGE_CACHE`                                                    | Forget the images that the driver remembers for items.                            |

The remote entity has the same simple commands, and these: `BACK`, `HOME`, `MENU`,
`CONTEXT_MENU`, `GUIDE`, `CURSOR_UP`, `CURSOR_DOWN`, `CURSOR_LEFT`, `CURSOR_RIGHT`,
`CURSOR_ENTER`, `CHANNEL_UP`, `CHANNEL_DOWN`, `VOLUME_UP`, `VOLUME_DOWN`, `MUTE`, `UNMUTE`,
`MUTE_TOGGLE`, `PREVIOUS`, `PLAY_PAUSE`, `NEXT` and `STOP`. `MENU` opens Control Center.

### Buttons of the remote entity

The remote entity maps the buttons of the Remote to these commands by default:

| Button                              | Command                                                                   |
|-------------------------------------|---------------------------------------------------------------------------|
| Back, Home                          | `BACK`, `HOME`                                                            |
| D-pad up, down, left, right, middle | `CURSOR_UP`, `CURSOR_DOWN`, `CURSOR_LEFT`, `CURSOR_RIGHT`, `CURSOR_ENTER` |
| Volume up, volume down, Mute        | `VOLUME_UP`, `VOLUME_DOWN`, `MUTE_TOGGLE`                                 |
| Channel up, channel down            | `CHANNEL_UP`, `CHANNEL_DOWN`                                              |
| Prev, Play, Next, Stop              | `REWIND_BEGIN`, `PLAY_PAUSE`, `FAST_FORWARD_BEGIN`, `STOP`                |
| Menu                                | `CONTEXT_MENU`                                                            |
| Power                               | The `toggle` command of the entity.                                       |

Prev starts rewind and Next starts fast forward. They do not go to the previous or the next
item: `PREVIOUS` and `NEXT` do that. A rewind or fast forward runs until `REWIND_END` or
`FAST_FORWARD_END`, or until a playback command such as play/pause ends it.

## Apple Music

With your own MusicKit developer token, the media browser has the folder _Apple Music_, and the
media player can search and play Apple Music. This is a proof of concept. It is not tested with
a real developer token.

What it needs:

- A MusicKit developer token. Only a member of the paid Apple Developer Program can make one. The
  driver comes with no token.
- For the library: a sign-in to Apple Music for each Apple TV, on a computer or a phone in the
  same network. See [Sign-in page](#sign-in-page).
- Make the token without a limit to web origins. A token with such a limit cannot work on the
  sign-in page, which has a local network address. This is from general knowledge and not
  checked.

The setup has two menu actions for it:

- _Apple Music developer token_, with _Advanced setup_. Enter the token. White space at both ends
  and a `Bearer ` at the start are removed. The driver checks the token with Apple before it
  stores it. An empty field keeps the stored token, and _Remove the token_ removes it.
- _Sign in to Apple Music_, while a developer token is stored. Choose the Apple TV. The page
  shows an address and its QR code: open it, and sign in with the Apple ID of the Apple TV. For an
  Apple TV that is signed in, a page with _Remove the sign-in_ comes first. Without a developer
  token the action stays for an Apple TV that is signed in, with only that page, so the sign-in
  can still be removed.

What the media browser shows:

- _Apple Music_ has _Top playlists_, _Top albums_ and _Top songs_ of the catalog. After a
  sign-in, it has _Playlists_, _Albums_, _Artists_, _Songs_, _Recently added_ and
  _Recently played_ of the library first.
- The catalog is the one of the country of the Apple ID. Without a sign-in, it is the country of
  the language of the Remote, for example `ch` for `de_CH`, and else `us`.
- When Apple no longer accepts the sign-in, the item _Sign in to Apple Music again_ takes the
  place of the library. The catalog still works. The driver asks Apple again after 10 minutes,
  or after a new sign-in.
- Songs without a catalog id, for example songs that the user uploaded, are left out. Music
  videos and stations are left out too. So a page can have fewer items than Apple counts.
- A search finds songs, albums, artists and playlists in the catalog. In a library folder of an
  Apple TV that is signed in, it searches the library. A search needs at least 2 characters.

What a play does:

- A play of a song, an album or a playlist replaces the queue of the Music app on the Apple TV
  and starts it. The screen keeps its app: the Music app plays in the background, and an app
  that played is paused.
- A song of an album or a playlist starts at that song, and _Previous_ goes to the songs before
  it. The queue has at most the first 500 songs. A start song after them plays alone.
- A single song, for example from a search, needs no request to Apple, so it plays also without
  a developer token. An album or a playlist needs the developer token, and one of the library
  also the sign-in.
- An artist cannot be played. A play needs the MRP connection of the Apple TV.

Limits and errors:

- All requests of one browse or search have 8 seconds. After that, or when a request fails, the
  Remote gets an error and the log has a warning with the kind of request and the status. A list
  that Apple does not find is an empty page.
- The song read of a play has 8 seconds too. When the time ends, the songs read so far play.
  When the Apple TV does not take the queue, the Music app can stop, and the log says
  `The app did not run the command`.
- When the user of the Apple TV has no Apple Music, the Apple TV refused the queue in tests. The
  log then says `The Apple TV did not play the songs. Does its user have Apple Music?`.
- When Apple does not accept the developer token, each browse and search fails, and the log says
  `Apple Music did not accept the developer token`. Enter a new token.
- Each Apple TV runs at most 4 Apple Music browses and searches at a time. One more gets the
  error `Apple Music is busy`.
- The search features follow the developer token: they show as soon as a token is stored, and go
  away when it is removed, also while the Apple TV is not connected.
- The driver never writes the developer token or a Music User Token to the log. A `RUST_LOG` with
  the trace level for `tungstenite` does, see [Debug log](#debug-log).

The developer token is in `apple_music.json`, not in the backup: after a restore on another
driver, enter it again. The sign-ins are in the backup. See [Files](#files) and
[Backup and restore](#backup-and-restore).

### Sign-in page

The setup opens a small web page of the driver for the sign-in. It loads MusicKit JS from Apple,
signs you in and sends the Music User Token back to the driver. The driver checks the token with
Apple, and the page shows the result.

- The page runs only while the setup waits for the sign-in, at most 5 minutes. It takes one
  token.
- The address has a random part, so only a person who sees the setup page can open it. The page
  is plain `http`: the Music User Token crosses the local network once without encryption.
  Anyone who opens the page can read the developer token in it.
- The wait page shows the address as a text and as a QR code, for the camera of a phone. A very
  long `UC_APPLE_MUSIC_SIGN_IN_URL` gets no QR code.
- The message trace (`UC_API_MSG_TRACING`) shows the address and its QR code. Do not share such a
  log while a sign-in waits.
- When the port is in use, the setup ends with
  `The sign-in page could not be started on port <port>.`
- A `UC_SETUP_TIMEOUT` under 5 minutes ends the sign-in earlier. The Remote also ends a setup
  after a time of its own while it does not charge; how long is not known.
- The address shows only on the wait page of the setup. After you go on from that page, the
  address is not shown again, but the sign-in page still waits until its time ends.

| Variable                           | Default            | Description                                                |
|------------------------------------|--------------------|------------------------------------------------------------|
| `UC_APPLE_MUSIC_SIGN_IN_PORT`      | `9091`             | Port of the sign-in page.                                  |
| `UC_APPLE_MUSIC_SIGN_IN_INTERFACE` | all IPv4 addresses | IPv4 address that the sign-in page listens on.             |
| `UC_APPLE_MUSIC_SIGN_IN_URL`       | none               | Start of the address that the setup shows, see below.      |

The page listens on all IPv4 addresses by default, also when `UC_INTEGRATION_INTERFACE` sets
another address. The setup shows the address with its random part at the end:

- `UC_APPLE_MUSIC_SIGN_IN_URL` when it is set, for example `http://nas.example:9091` for Docker
  without host networking. A `/` at the end is removed.
- Else `http://<address>:<port>`. The address is `UC_APPLE_MUSIC_SIGN_IN_INTERFACE` when it is
  set to one address, else the IPv4 address of the driver in the network of the Apple TV.
- When no address is known, the setup ends with
  `The address of the sign-in page is not known. Set UC_APPLE_MUSIC_SIGN_IN_URL.`

The variables are read at each sign-in. A value that cannot be used is logged as a warning, and
the default is used: a port that is not 1 to 65535, an interface that is not an IPv4 address, or
a URL that does not start with `http://` or `https://`.

## Run on a computer

The driver can also run on a computer as an external integration. The Remote finds it with mDNS.

Each release has binaries for Linux and Windows, for amd64 and arm64.
The Linux binaries are static and run on any distribution.
Unpack the archive and start `uc-intg-appletv` (`uc-intg-appletv.exe` on Windows).
To build and run it from the source code:

```shell
cargo run --release
```

Ctrl-C stops the driver. On Linux and macOS, SIGTERM stops it too.

After the driver starts, add it on the Remote:

1. Web configurator: Integrations > Add new > Add new integration.
2. Wait until _Apple TV (Rust)_ shows up in the dialog, and choose it.
3. The setup starts. Do it as in [Install on the Remote](#install-on-the-remote), from step 3.

Without `UC_INTEGRATION_WEBSOCKET_TOKEN`, the driver does not check who connects. Each client that
can reach the WebSocket port can send commands, run the setup and read the backup with the pairing
keys, the AirPlay passwords and the Music User Tokens. Set the token, and still run the driver
only on a network that you trust: the connection is not encrypted, so others on the network can
read the token, the commands, the backup, and an AirPlay password or an Apple Music developer
token that is entered in the setup.

The driver reads these environment variables:

| Variable                         | Default             | Description                                                                 |
|----------------------------------|---------------------|-----------------------------------------------------------------------------|
| `UC_CONFIG_HOME`                 | working directory   | Folder for the configuration files. See [Files](#files).                    |
| `UC_DATA_HOME`                   | `UC_CONFIG_HOME`    | Folder for the cache files, and the image cache in its folder `artwork`.    |
| `UC_INTEGRATION_INTERFACE`       | all IPv4 addresses  | IP address to listen on.                                                    |
| `UC_INTEGRATION_HTTP_PORT`       | `9090`              | WebSocket port. Also the port of the images, see below.                     |
| `UC_INTEGRATION_WEBSOCKET_TOKEN` | none                | Token a Remote must send to connect, for a driver not on the Remote.        |
| `UC_ARTWORK_CACHE_SIZE_MB`       | `16`                | Size limit of the image cache in MB. `0`: at most 8 MiB, in memory only.    |
| `UC_ARTWORK_BASE_URL`            | none                | Start of the image URLs, see below.                                         |
| `UC_DISABLE_MDNS_PUBLISH`        | `false`             | `true` or `1`: do not announce the driver with mDNS.                        |
| `UC_MDNS_LOCAL_HOSTNAME`         | `appletv-rs.local.` | Host name in the mDNS announcement.                                         |
| `UC_SETUP_TIMEOUT`               | none                | Setup timeout in seconds. `0` or not set: no limit.                         |
| `UC_CLIENT_NAME`                 | host name           | Name shown on the Apple TV for the pairing. Control characters are removed. |
| `UC_PRESS_AND_HOLD`              | off                 | `1` or `true`: press-and-hold, for tests. See [details](#press-and-hold).   |
| `UC_API_MSG_TRACING`             | off                 | Log the WebSocket messages at debug level: `all`, `in` or `out`.            |
| `UC_LOG_LEVEL`                   | `info`              | Log level: `trace`, `debug`, `info`, `warn` or `error`.                     |
| `RUST_LOG`                       | none                | Log level and levels per target, for example `info,uc_intg_appletv=debug`.  |

An empty variable counts as not set. Without `UC_CLIENT_NAME` and without a usable host name, the
name is `Remote`. The variables of the Apple Music sign-in page are in
[Sign-in page](#sign-in-page).

When `UC_INTEGRATION_INTERFACE`, `UC_INTEGRATION_HTTP_PORT`, `UC_ARTWORK_CACHE_SIZE_MB` or
`UC_ARTWORK_BASE_URL` has a value that cannot be used, the driver does not start and logs an error.
A `UC_SETUP_TIMEOUT` that is not a whole number of seconds is logged as an error, and the setup has
no time limit.
Except for `UC_ARTWORK_BASE_URL`, a value with spaces cannot be used for these four variables.
`UC_INTEGRATION_INTERFACE` must be an IP address, for
example `192.168.1.20` or `::`, without brackets. A host name or an interface name does not work.

The driver serves the images that the Apple TV sends without a URL on the WebSocket port. JPEG,
PNG, WebP and GIF images are shown. The image URLs have the address that the Remote is connected
to. Set `UC_ARTWORK_BASE_URL` when a proxy is between the Remote and the driver, for example
`https://nas.example:8443/driver`: each image URL then starts with it. An image that cannot be
kept in the cache is sent in the message, and is not shown when it is too large for that.

The level in `RUST_LOG` is used before `UC_LOG_LEVEL`. A `RUST_LOG` with a part that is not
valid is ignored with a warning in the log. A log level that was chosen in the setup overrides
both variables, see [Debug log](#debug-log). mDNS lines below info level are logged only when
`RUST_LOG` has a level for `mdns_sd`. Lines of the WebSocket crates `tungstenite` and
`tokio_tungstenite` below info level are logged only for the crate that `RUST_LOG` has a level
for.

The messages of `UC_API_MSG_TRACING` are debug lines with the target `ucr_integration::msg`. They
are logged when the log level has them: with a debug level from the setup or from `UC_LOG_LEVEL`,
or with `RUST_LOG=info,ucr_integration::msg=debug`.

### Docker

Tags publish the image `henrikwidlund/uc-intg-appletv` on Docker Hub, for amd64 and arm64.
Each release has an image tag with its version, for example `0.0.3`. The image tag `latest` is
the newest stable release.

```shell
docker run -d --name uc-intg-appletv --network host \
  -v uc-intg-appletv:/data henrikwidlund/uc-intg-appletv:latest
```

- The configuration is in `/data`. Keep `UC_CONFIG_HOME` at `/data`.
- `UC_INTEGRATION_WEBSOCKET_TOKEN` sets a token that a Remote must send to connect. Without the
  variable, the driver does not check who connects. See the note about the token in
  [Run on a computer](#run-on-a-computer).
- The WebSocket port is 9090. Set `UC_INTEGRATION_HTTP_PORT` to change it.
- The image runs as user `65532`. A named volume works as it is. For a folder on the host, give
  that user write access.
- `--network host` lets the driver find the Apple TV and announce itself with mDNS. It works on
  Linux only.
- Without host networking, publish the WebSocket port with `-p 9090:9090` and add
  `-e UC_DISABLE_MDNS_PUBLISH=true`. Add the driver to the Remote with the IP address of the
  computer. Enter the IP address of the Apple TV in the setup (_Advanced setup_).
- The [Apple Music sign-in page](#sign-in-page) uses port 9091. Without host networking, also
  publish it with `-p 9091:9091` and set `UC_APPLE_MUSIC_SIGN_IN_URL` to the address of the
  computer with that port.
- The image has no shell. To change a setting, use the variables in the table above.

## Known limits

### Volume

The media player shows the volume controls that the Apple TV reports:

| The Apple TV reports                                                    | The media player shows                       |
|-------------------------------------------------------------------------|----------------------------------------------|
| It cannot change the volume.                                            | No volume controls.                          |
| It can change the volume, without the `ABSOLUTE` capability (HDMI CEC). | The volume up and down keys and mute toggle. |
| It can change the volume, with the `ABSOLUTE` capability.               | The keys, mute toggle and the volume slider. |

The Apple TV reports the `ABSOLUTE` capability when it plays on AirPlay speakers or a HomePod.

Mute and unmute show only when the Apple TV can change the volume and reports the `MUTE`
capability.

- Volume control works only if the Apple TV can change the volume: of the TV or receiver with
  HDMI CEC, or of AirPlay speakers or a HomePod that it plays on. Otherwise the media player
  does not show the volume controls. The volume buttons and simple commands of the remote entity
  stay, but they do nothing. A volume command from an activity still comes to the driver: for
  set volume and set mute, the driver writes a log line. The _Volume control_ sensor shows off.
- With HDMI CEC, the Apple TV reports no volume level and cannot set the mute. The media player
  then shows only the volume up and down keys and mute toggle. Mute toggle presses the Mute key.
  The volume slider of the Remote 3 is a hardware control, so it stays, but it does nothing.
- With HDMI CEC, the Apple TV does not report the mute, so the Remote does not show whether the
  sound is muted. Mute and unmute from an activity or the remote entity do nothing, and the
  driver writes no log line for them.

### Media player controls

- The media player shows shuffle and repeat only while the app has them. For example, a radio
  station in the Music app has neither. While nothing plays, they stay as they were for the last
  item.
- When the volume, mute, shuffle or repeat controls change, an open media player screen shows the
  change only after it is opened again.
- A newly added Apple TV shows all media player controls until it reports what it supports. While
  the Apple TV is not connected, the media player keeps the controls it had last.
- A control on an activity page that uses a hidden media player feature, for example the volume
  slider while the Apple TV does not report `ABSOLUTE`, is not shown until the Apple TV reports
  the feature again.

### Playback

- Play/pause goes to the app that plays or has a paused item, also when another app is on the
  screen. When nothing plays, it presses the Play/Pause key, which goes to the app on the screen.
  On the Home Screen it then does nothing. With the setup option off, the Apple TV decides: it
  can start music in the background, and an app that was just opened can need several presses.
  `PLAY_PAUSE_KEY` always presses the key.
- Metadata, artwork and playback speeds depend on the app. Many apps send only some of them.
  For example, the Apple TV app sends genre and content rating, and season and episode for shows.
  The Music app sends the genre.
- The playback speed select is empty when the app reports no speed other than 1x or does not allow
  a speed change. Only speeds up to 2x are listed.
- Fast-forward and rewind depend on the app. In Disney+ they skip forward and back instead.
  HBO Max and Netflix do not support them. Skip works in all three.

### Apps and accounts

- The Apple TV does not report the app in front. The app select shows the app opened through the
  driver or the app that plays media.
- The Apple TV does not report the current account. The account select shows the last account chosen
  through the driver.

### Remote commands

- For remote commands, `repeat` is at most 20, `hold` at most 10 seconds and `delay` at most
  5 seconds. A higher value is lowered to the limit. A `repeat` of 4 runs once: the Remote sends
  4 for a held button.
- Command parameters must have the right type and range. For example, a number as text or a
  volume above 100 gives an error. The remote limits above are lowered, not refused.
- A button sequence (`send_cmd_sequence`) with a `repeat` value sends the whole sequence that
  many times: `A B` with a repeat of 2 is `A B A B`. It can have at most 200 presses: the number
  of entries in `sequence` times the repeat value that the driver uses. A sequence with more
  presses is refused.
- A new command for the Apple TV ends a button sequence, a repeat or a hold that still runs. The
  new command then runs. The Remote going to standby ends it too. `stop_send` is not supported
  without `UC_PRESS_AND_HOLD`. In a macro or an activity, add a delay after a sequence, so that
  the next command for the same Apple TV does not end it.

### Audio outputs

- The audio output list starts with the Apple TV alone. Then come the groups of the Apple TV with
  1, 2, 3 and 4 other devices. A group size is in the list only if all groups of that size fit in
  64 entries in total; the first size that does not fit ends the list. The current group is
  always in the list: if it is missing, it is added as the last entry.

### Siri

- When the Apple TV sleeps, ask Siri right after you press the voice button. The Apple TV gets
  what you say after it woke up. Siri stops listening after about 5 seconds of silence, so a
  question that you ask only when Siri shows on the TV can be lost. Press the voice button again
  then.

## Troubleshooting

- **The Apple TV is not in the setup list**: the search finds Apple TV devices on the same
  network as the Remote (or the computer that runs the driver), or through an mDNS reflector.
  Check that mDNS is not blocked between the Apple TV and the Remote, or tick _Advanced setup_ on
  the first page of the setup and enter the IP address of the Apple TV. Only Apple TV HD and
  Apple TV 4K are shown. See [Requirements](#requirements). When you run the setup again, an Apple
  TV that is already configured is not shown.
- **The pairing does not work**: in the AirPlay settings of the Apple TV, set _Allow Access_ to
  _Everyone_ or to _Anyone on the Same Network_. With _Only People Sharing This Home_, the setup
  ends with
  _The Apple TV allows only people of its home. Change "Allow Access" in its AirPlay settings
  and try again._ Change the setting, wait a few seconds and start the setup again.
- **No artist, album, volume or outputs, and _Allow Access_ is _Only People Sharing This
  Home_**: the Apple TV refuses the connection for the media info. The keys, the power commands
  and the apps work. The list of devices in the setup shows the device with `!` and
  _Change Allow Access on the Apple TV_, and the page of the device in _Configure a device_
  says so too. Set _Allow Access_ to _Everyone_ or to _Anyone on the Same Network_. The media
  info comes back the next time the Remote wakes or connects to the Apple TV; no setup is
  needed.
- **The list of devices in the setup shows the Apple TV with `!` and _Pair again_**: the Apple TV
  rejects the pairing of the driver. Run the setup again, tick _Advanced setup_ on the first page
  and choose _Pair a device again_. With only one configured device, the setup shows the list of
  devices only in _Remove a device_.
- **The Apple TV shows no PIN**: _Require Password_ is on in the AirPlay settings of the Apple
  TV. Start the setup again: it then asks for the AirPlay password in place of the PIN. Or turn
  the setting off for the pairing.
- **No artist, album, volume or outputs, and _Require Password_ is on**: the Apple TV asks for
  the AirPlay password, and the driver has none or the Apple TV does not accept the stored one.
  The list of devices in the setup shows the device with `!` and _AirPlay password needed_.
  Run the setup again and use _Configure a device_. The page of the device shows
  _The Apple TV asks for an AirPlay password._ Enter the password in the field
  _AirPlay password_. With only one configured device, _Configure a device_ shows no list of
  devices; the page of the device still shows the text.
  - The Apple TV locks its password check after 7 wrong passwords. It shows nothing on its
    screen. How long the lock lasts is not known.
  - The driver does not try a stored password again that the Apple TV did not accept. It tries
    again when the password is entered again in _Configure a device_ (also the same one), when
    the device is paired again or gets another address in the setup, or when the driver starts
    again.
  - So enter the password again after it was changed on the Apple TV, after the setting was
    turned off and on, and after a lock has ended.
  - A device without a stored password tries again when a Remote wakes.
- **The Apple TV is not found after a tvOS update**: run the setup again, use
  _Configure a device_ and choose it in _Apple TV on the network_. The entity ids stay the same.
- **Siri does nothing**: Siri must be on in Settings > General > Siri on the Apple TV.
- **No volume controls, or volume does nothing**: the media player shows only the volume
  controls that the Apple TV reports. When the Apple TV cannot change the volume (no HDMI CEC,
  no AirPlay speakers and no HomePod), the media player shows no volume controls. With HDMI CEC,
  it shows the volume up and down keys and mute toggle; the volume slider of the Remote 3 then
  does nothing.
  For volume control, the Apple TV must control the TV or receiver with HDMI CEC, or play on
  AirPlay speakers or a HomePod. See [Volume](#volume).
- **The Apple TV stays unavailable after an error in the driver**: after such an error, the driver
  starts the Apple TV again, at most 3 times in 10 minutes. After the next error it stays
  unavailable. To start it again, run the setup again and finish _Configure a device_ for the
  Apple TV, or restart the driver. Then add the log to a
  [bug report](https://github.com/henrikwidlund/uc-intg-appletv/issues/new/choose): it has
  the error lines.
- **Other errors**: turn on the [debug log](#debug-log) and add the log to a
  [bug report](https://github.com/henrikwidlund/uc-intg-appletv/issues/new/choose).

## Debug log

For an error report, turn on the debug log: run the setup again, tick _Advanced setup_ on the
first page, choose _Change the log level_ and then _Debug for this driver only_.

The driver, ratv and ucr-integration then write more lines to the log. It takes effect at once and
stays on after a restart. When you are done, choose the _Default_ item the same way. Debug and
trace levels make the driver slower.

The list also has the levels _error_, _warn_, _info_, _debug_ and _trace_ for the whole log, and
_Trace for this driver only_. A chosen level overrides `UC_LOG_LEVEL` and `RUST_LOG`. Levels that
`RUST_LOG` sets for other targets stay.

With a `RUST_LOG` that has the trace level for `tungstenite`, for example
`RUST_LOG=info,tungstenite=trace`, the WebSocket library logs every message between the Remote
and the driver in full. Such a log holds the values of a setup, the PIN, the AirPlay password,
the Apple Music developer token and the data of a backup: do not share it. No level of the list
and no `UC_LOG_LEVEL` logs these messages.

[Log format](#log-format) explains the log lines.

## Backup and restore

Run the setup again on the Remote, tick _Advanced setup_ on the first page, and choose
_Back up the configuration_. The driver shows the configured devices in a text field. Copy the
text and keep it in a safe place.

To restore, tick _Advanced setup_ on the first page and choose _Restore a backup_, in the menu
or on the next page of a new setup. Paste the text. It replaces all configured devices. An empty
list removes all devices. The options of each Apple TV are in the backup, the log level is
not. A backup made with a version before 0.0.4-pre05 cannot be restored: make a new backup
after the update.

The backup contains the pairing keys, the AirPlay passwords and the Apple Music sign-ins (Music
User Tokens) of the Apple TV devices. Do not share it. The Apple Music developer token is not in
the backup: after a restore on another driver, enter it again. The driver never writes the
backup data, an AirPlay password or an Apple Music token to the log, but a `RUST_LOG` with the
trace level for `tungstenite` does, see [Debug log](#debug-log). The messages of
`UC_API_MSG_TRACING` show the backup data, the PIN, the AirPlay password and the Apple Music
developer token as `***`.

## Details

This part explains how the driver works inside. Most users do not need it.

### Network and wake-up

The driver uses two protocols of the Apple TV. Companion is the protocol of the iPhone remote.
MRP (Media Remote Protocol) gives most of the playback data.

- With an IP address in the setup (_Advanced setup_), the driver asks that address directly. This
  also works when the Apple TV is in another network (VLAN) and only mDNS is forwarded between
  the networks.
- If the Apple TV gets a new IP address, the driver finds it on the network and saves the new
  address. With an entered IP address, the driver uses the found address until it stops or you
  change the address in the setup, and keeps the entered address in the configuration.
- After the Remote wakes up, the driver connects to the last address first. While the network of the
  Remote starts, it tries again every 50 ms for up to 3 seconds. A connect step without an answer in
  0.5 seconds is started again once. If the Remote wakes while a connect runs and that connect
  fails, the driver tries again at once.
- A command that comes while the driver connects waits up to 10 seconds for the connection.
  After that, the command is dropped.
- The driver connects Companion first. Commands and Siri wait at most 0.5 seconds for MRP.
- The driver connects again at once when a connection that was up for 30 seconds or more is lost,
  when 3 commands or state reads time out within 60 seconds, and after a new pairing, address,
  device ids or play/pause option. The entities keep their state, and become unavailable only if
  that connect fails.
  After that, the wait between tries grows from 0.5 to 5 seconds.

### Files

The driver keeps its files in two folders. `UC_CONFIG_HOME` sets the folder of the configuration
files and `UC_DATA_HOME` the folder of the cache files, see
[Run on a computer](#run-on-a-computer).

- `config.json` contains the pairing keys, the AirPlay passwords and the Apple Music sign-ins
  (Music User Tokens), as plain text. On Linux and macOS, only the owner can read it.
- The folder of `config.json` also holds `log_level.json` (a log level that was chosen in the
  setup), and `apple_music.json` with the Apple Music developer token, as plain text. On Linux
  and macOS, only the owner can read `apple_music.json`. It is not in the backup.
- The cache files of the devices are in `UC_DATA_HOME`, and the images in its folder `artwork`.
  At the start, the driver moves cache files of earlier versions from `UC_CONFIG_HOME` to
  `UC_DATA_HOME`.
- The images that were not used for the longest time are removed at the size limit. The app icons
  are in `artwork/kept` and take at most 10 MB more, on disk also when
  `UC_ARTWORK_CACHE_SIZE_MB` is `0`.
- A `config.json` that cannot be read, or that has a device without a valid identifier, key or
  pairing key (for example a key that does not belong to its identifier), is moved to
  `config.json.bad-<time>` with an error in the log. The time is in UTC, for example
  `20261219T101500Z`. Only the newest 3 of these files are kept. The driver then starts without
  devices.
- A device whose key an earlier device has is skipped.
- Another value of a device that cannot be used takes its default with a warning in the log.
- The value `siri_mode` of a device, which earlier versions stored, is dropped.
- A name that cannot be used is replaced by the identifier. A known identifier that cannot be
  used is dropped.
- An AirPlay password that cannot be used (not a text, empty, or longer than 255 characters) is
  dropped with a warning in the log.
- A Music User Token that cannot be used (not a text, or it fails the check of the characters) is
  dropped with a warning in the log.
- Fields that the driver does not know are kept.
- A `log_level.json` that cannot be read is ignored with a warning in the log.
- An `apple_music.json` that cannot be read, or whose token fails the check of the characters,
  gives no developer token, with a warning in the log that names the file.
- A `settings.json` from an earlier version is not used and can be deleted.

### Press-and-hold

`UC_PRESS_AND_HOLD` is for tests. With `1` or `true`, the remote entity and the media player take
a held button as one hold:

- The cursor keys, Select, Back, Home and the key of `PLAY_PAUSE_KEY` stay down until the button
  is released, as a long press on the Apple TV remote.
- Fast forward and rewind run until then.
- Volume up, volume down, skip forward and skip backward repeat until then.
- Each other command runs once.
- A hold of one entity ends a hold of the other entity of the same Apple TV.

It is off by default: the Remote sends a tap at the press of a physical button, before the hold.
A held command that runs once can therefore run twice: a held `play_pause` then changes nothing,
and a held `next` skips two tracks.

It needs a Remote firmware newer than 2.15.0 (Integration API 0.22): firmware 2.15.0 and older
does not know the feature `press_and_hold` and sends a held button as repeated commands. It is
not checked yet that a Remote sends a hold for a button of the media player.

A value other than `1`, `true`, `0`, `false` or an empty value keeps press-and-hold off, and the
driver logs a warning.

### Log format

The log goes to the standard output. Log line layout:
`<UTC time> <level> <spans>: <target>: <message> <fields>`, for example
`2026-11-26T22:04:31.442817Z  INFO device{name="Living Room"}:
uc_intg_appletv::device::actor::connect: [Living Room] connected in 80 ms (scan)` (one line). A
line without spans has no `<spans>: ` part. In a terminal, the lines have colors. Lines in the
[systemd journal](#systemd-journal) have a shorter layout.
Nested spans are joined with `:`, for example
`device{name="Living Room"}:session{protocol="apple tv" id=1}:session{protocol="mrp" id=3
addr=192.168.1.20:49152}` (one line).

- `device{name=...}`: the Apple TV that the driver works with.
- `setup`: the search and the pairing in the setup.
- `conn{id=... peer=...}`: a Remote connection. ucr-integration adds it to the lines of the
  connection task. `id` is the number of the connection, `peer` the address of the Remote. Other
  lines of ucr-integration about a connection have the field `conn=<id>`.
- `session{...}`: the ratv connection, pairing or connect. Each session gets its own `id`, so all
  lines of one connection have the same `id`.

`device` and `setup` spans start only when the driver logs at debug or trace level: with a debug or
trace level from the setup or from `UC_LOG_LEVEL`, or with `RUST_LOG` set to
`info,uc_intg_appletv=debug`. `session` spans are on at every level and `conn` spans when info
lines are on, so warnings show their connection. A `RUST_LOG` that has levels only for some
targets, for example `ratv::mrp=debug`, keeps the other targets at the default level, so these
spans stay.

A connection keeps the spans it got when it connected. After the log level changes, or after the
Apple TV is renamed, its lines show the new spans from the next connect.

### systemd journal

On Linux, the output can go to the systemd journal. systemd then sets `JOURNAL_STREAM` for the
driver. When `JOURNAL_STREAM` is set and not empty, each log line starts with a priority prefix
such as `<4>`:

- The journal gets the level of each entry, and `journalctl -p warning` shows only warnings and
  errors.
- The log export of the Remote leaves out the debug priority. So info lines get the notice
  priority, and debug and trace lines get the info priority. `journalctl -p info` shows debug
  lines too.
- The text of the line has no time and no level name: the journal has the time of each entry, and
  the priority is the level. Layout: `<N><spans>: <target>: <message> <fields>`, for example
  `<5>device{name="Living Room"}: uc_intg_appletv::device::actor::connect: [Living Room] connected
  in 80 ms (scan)` (one line).
- Each line break or NUL character in a message, its fields or its spans becomes a space, so that
  a message stays one entry.
- The output of a panic gets the default priority of the journal.

## Build

For developers. How to build the driver from the source code:
[docs/development.md, Build](docs/development.md#build).

### Release

How a version tag makes a release: [docs/development.md, Release](docs/development.md#release).

### Version string

How a build gets its version and release date:
[docs/development.md, Version string](docs/development.md#version-string).

### Development

The tools to install and the check commands:
[docs/development.md, Development](docs/development.md#development).

### Device tests

The tests with a real Apple TV and a real Remote:
[docs/development.md, Device tests](docs/development.md#device-tests).

## Links

- [CHANGELOG.md](CHANGELOG.md): the changes of each version.
- [docs/development.md](docs/development.md): build, release, checks and device tests.
- [CONTRIBUTING.md](CONTRIBUTING.md): how to help.
- [AGENTS.md](AGENTS.md): project rules for AI agents and developers.
- [SECURITY.md](SECURITY.md): how to report a security problem.
- [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md): rules for the community.
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md): parts, states and data flow.
- [docs/workflow.md](docs/workflow.md): how changes are planned and decisions are recorded.
- [docs/adr/README.md](docs/adr/README.md): the architecture decision records (ADRs).
- [openspec/README.md](openspec/README.md): how work is planned with OpenSpec.
- [tools/remote-sim/README.md](tools/remote-sim/README.md): device tests without a Remote.
- [docs/device-notes.md](docs/device-notes.md): Apple TV and tvOS behavior that the driver
  depends on, with links to the text that describes it.

## Credits

Parts of the code come from the
[Home Assistant integration](https://github.com/unfoldedcircle/integration-home-assistant) by
Unfolded Circle, which also uses the MPL-2.0 license.

This project is not made or supported by Apple or Unfolded Circle. Apple TV, tvOS and Siri are
trademarks of Apple Inc. Other names are the property of their owners.

## License

[MPL-2.0](LICENSE).

The licenses of the third-party software in the driver are in
[THIRD-PARTY-LICENSES.md](THIRD-PARTY-LICENSES.md). The release archives contain this file, and
the Docker image has it in `/licenses/`.
