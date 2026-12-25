# Apple TV integration for Remote Two/3 (Rust)

Integration driver for the [Unfolded Circle](https://www.unfoldedcircle.com/) Remote Two and
Remote 3. It controls Apple TV devices on the local network with the
[ratv](https://github.com/henrikwidlund/ratv) library.

The driver id is `appletv_rs`, so it can run next to the Apple TV integration that comes with the
Remote.

Contents:

- [Features](#features)
- [Compared to the built-in Apple TV integration](#compared-to-the-built-in-apple-tv-integration)
- [Requirements](#requirements)
- [Install on the Remote](#install-on-the-remote)
  - [Update](#update)
- [Setup options](#setup-options)
- [Run on a computer](#run-on-a-computer)
  - [Docker](#docker)
- [Known limits](#known-limits)
- [Troubleshooting](#troubleshooting)
- [Debug log](#debug-log)
- [Backup and restore](#backup-and-restore)
- [Details](#details): how the driver works inside
  - [Network and wake-up](#network-and-wake-up)
  - [Log format](#log-format)
  - [systemd journal](#systemd-journal)
- [Build](#build)
  - [Development](#development)
  - [Device tests](#device-tests)
- [Links](#links)
- [Credits](#credits)
- [License](#license)

## Features

- **Media player**: power, playback, seek, fast forward and rewind, skip, chapters, volume and mute,
  repeat and shuffle, audio track and subtitles, navigation, swipes, channel up and down, Guide,
  Context Menu, Play/Pause hold, App Switcher, Control Center, Screensaver, like and dislike,
  app list, audio outputs, browse (apps and Up Next) and play media.
  It shows title, artist, album, artwork, position, duration and media type.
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
  only mute toggle and does not report the mute state.
- More selects and sensors. The built-in integration has only the app and the audio output.
- A hold time and a delay for remote commands. The built-in integration has only repeat.
- Playback updates come when the Apple TV sends them. The driver asks for playback data only when
  the Remote or the Apple TV wakes. It reads the lists of apps, accounts and AirPlay devices every
  5 minutes. The built-in integration also asks the Apple TV every 10 seconds what plays.
- Entities keep their state while the Remote sleeps. They do not show as unavailable when it wakes
  up.
- _Pair a device again_ in the setup (_Advanced setup_).
- _Siri protocol_ setting for each Apple TV and a log level choice in the setup (_Advanced setup_).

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
  on tvOS 27.2.1.
- The Apple TV and the Remote (or the computer that runs the driver) are on the same network or
  use an mDNS reflector.
  Multicast DNS (mDNS) must not be blocked.
- On the Apple TV, in the AirPlay settings: set _Allow Access_ to _Anyone on the Same Network_.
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
5. Choose the Apple TV and enter the PIN that the TV shows.
6. Set the options of the Apple TV. See [Setup options](#setup-options).

Start the setup again to add, remove or configure a device, or to reset the configuration.
Tick _Advanced setup_ on the first page for more: enter the IP address of the Apple TV, back up,
restore, pair a device again, or change the log level. _Remove all devices and set up
again_ starts a new setup. When an Apple TV is paired in it, all other devices are removed.

When an Apple TV rejects the pairing of the driver, the list of devices in the setup shows it
with `!` and _Pair again_. Pair it with _Pair a device again_: tick _Advanced setup_ on the first
page to see it.

A first setup replaces the configured devices when it pairs an Apple TV or restores a backup. A
setup that is canceled keeps them. The devices are listed in the order in which they were added.

### Update

Install the new version the same way: _Install custom_ with the new file. Or use the
[Integration Manager](https://github.com/JackJPowell/uc-intg-manager) by JackJPowell.
The configuration and the entities stay.

After an update, add the media player and remote entities again to get new features, UI pages and
simple commands. The Remote keeps the lists that it got when the entity was added.

## Setup options

For each Apple TV, on the page after the PIN and in _Configure a device_:

- _Change volume on all connected devices_ is on by default. The volume slider then changes all
  AirPlay outputs that play with the Apple TV, and the volume shows their average. Turn it off to
  change only the Apple TV.

With _Advanced setup_ ticked on the first page, the page also has:

- _IP address (leave empty to search the network)_: leave it empty to find the Apple TV by
  search.
- _Siri protocol_: keep it at _Auto_. Siri then uses Companion, the protocol of the iPhone remote,
  and MRP only when Companion is not connected. _MRP only_ is only for finding errors. See
  [Network and wake-up](#network-and-wake-up) for the protocols.

Without _Advanced setup_, the Siri protocol keeps its value. An IP address that you entered stays
while the Apple TV still has it, or while the search does not find the Apple TV. When the Apple TV
has another address, or when you choose another Apple TV in _Apple TV on the network_, the driver
uses the address that the search found. A link to another Apple TV always ends the entered address.

_Configure a device_ has one more field:

- _Apple TV on the network_ links the configured device to an Apple TV that the search found.
  _Not in the list: no change_ keeps the link. It is shown when the Apple TV of the device is
  not in the list. After a tvOS update, choose the Apple TV in the list.
  When the search finds no Apple TV that can be linked, the field is not shown.

For the driver, with _Change the log level_ when you run the setup again with _Advanced setup_:

- _Log level_ sets how much the driver writes to the log. See [Debug log](#debug-log).

## Run on a computer

The driver can also run on a computer as an external integration. The Remote finds it with mDNS.

Each release has binaries for Linux and Windows, for amd64 and arm64.
The Linux binaries are static and run on any distribution.
Unpack the archive and start `uc-intg-appletv` (`uc-intg-appletv.exe` on Windows).
To build and run it from the source code:

```shell
cargo run --release
```

After the driver starts, add it on the Remote:

1. Web configurator: Integrations > Add new > Add new integration.
2. Wait until _Apple TV (Rust)_ shows up in the dialog, and choose it.
3. The setup starts. Do it as in [Install on the Remote](#install-on-the-remote), from step 3.

The driver reads these environment variables:

| Variable                         | Default             | Description                                                                 |
|----------------------------------|---------------------|-----------------------------------------------------------------------------|
| `UC_CONFIG_HOME`                 | working directory   | Folder for the configuration files.                                         |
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
| `UC_PRESS_AND_HOLD`              | off                 | `1` or `true`: press-and-hold, for tests. See below.                        |
| `UC_API_MSG_TRACING`             | off                 | Log the WebSocket messages at debug level: `all`, `in` or `out`.            |
| `UC_LOG_LEVEL`                   | `info`              | Log level: `trace`, `debug`, `info`, `warn` or `error`.                     |
| `RUST_LOG`                       | none                | Log level and levels per target, for example `info,uc_intg_appletv=debug`.  |

An empty variable counts as not set. Without `UC_CLIENT_NAME` and without a usable host name, the
name is `Remote`.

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
`RUST_LOG` has a level for `mdns_sd`.

The messages of `UC_API_MSG_TRACING` are debug lines with the target `ucr_integration::msg`. They
are logged when the log level has them: with a debug level from the setup or from `UC_LOG_LEVEL`,
or with `RUST_LOG=info,ucr_integration::msg=debug`.

`UC_PRESS_AND_HOLD` is for tests. With `1` or `true`, the remote entity and the media player take
a held button as one hold. The cursor keys, Select, Back, Home and the key of `PLAY_PAUSE_KEY`
stay down until the button is released, as a long press on the Apple TV remote. Fast forward and
rewind run until then. Volume up, volume down, skip forward and skip backward repeat until then.
Each other command runs once. It is off by default: the Remote sends a tap at the press of a
physical button, before the hold. A held command that runs once can therefore run twice: a held
`play_pause` then changes nothing, and a held `next` skips two tracks. A hold of one entity ends
a hold of the other entity of the same Apple TV. It needs a Remote firmware newer than 2.15.0
(Integration API 0.22): firmware 2.15.0 and older does not know the feature `press_and_hold` and
sends a held button as repeated commands. It is not checked yet that a Remote sends a hold for a
button of the media player. A value other than `1`, `true`, `0`, `false` or an empty value keeps
press-and-hold off, and the driver logs a warning.

`config.json` contains the pairing keys. On Linux and macOS, only the owner can read it.
The folder also holds `log_level.json` (a log level that was chosen in the setup). The cache files
of the devices are in `UC_DATA_HOME`, and the images in its folder `artwork`. At the start, the
driver moves cache files of earlier versions from `UC_CONFIG_HOME` to `UC_DATA_HOME`. The images
that were not used for the longest time are removed at the size limit. A `config.json` that cannot
be read, or that has a device without a valid identifier, key or pairing key (for example a key that
does not belong to its identifier), is moved to `config.json.bad-<time>` with an error in the log.
The time is in UTC, for example `20261219T101500Z`. Only the newest 3 of these files are kept. The
driver then starts without devices. A device whose key an earlier device has is skipped. Another
value of a device that cannot be used, for example an unknown _Siri protocol_ from a newer version,
takes its default with a warning in the log. A name that cannot be used is replaced by the
identifier. A known identifier that cannot be used is dropped. Fields that the driver does not know
are kept.
A `log_level.json` that cannot be read is ignored with a warning in the log. A `settings.json`
from an earlier version is not used and can be deleted.

Without `UC_INTEGRATION_WEBSOCKET_TOKEN`, the driver does not check who connects. Each client that
can reach the WebSocket port can send commands, run the setup and read the backup with the pairing
keys. Set the token, and still run the driver only on a network that you trust: the connection is
not encrypted, so others on the network can read the token, the commands and the backup.

### Docker

Tags publish the image `henrikwidlund/uc-intg-appletv` on Docker Hub, for amd64 and arm64.
Each release has an image tag with its version, for example `0.0.3`. The image tag `latest` is
the newest stable release.

```shell
docker run -d --name uc-intg-appletv --network host \
  -v uc-intg-appletv:/data henrikwidlund/uc-intg-appletv:latest
```

- The configuration is in `/data`. Keep `UC_CONFIG_HOME` at `/data`.
- The WebSocket port is 9090. Set `UC_INTEGRATION_HTTP_PORT` to change it.
- The image runs as user `65532`. A named volume works as it is. For a folder on the host, give
  that user write access.
- `--network host` lets the driver find the Apple TV and announce itself with mDNS. It works on
  Linux only.
- Without host networking, publish the WebSocket port with `-p 9090:9090` and add
  `-e UC_DISABLE_MDNS_PUBLISH=true`. Add the driver to the Remote with the IP address of the
  computer. Enter the IP address of the Apple TV in the setup (_Advanced setup_).
- The image has no shell. To change a setting, use the variables in the table above.

## Known limits

- Volume control works only if the Apple TV can change the volume of the TV or receiver (HDMI CEC).
  Otherwise the volume controls stay on the Remote, but they do nothing. For set volume and mute,
  the driver writes a log line. The _Volume control_ sensor shows off.
- With HDMI CEC, the Apple TV reports no volume level. The Remote then shows no current volume, or
  the last one it got. With _Change volume on all connected devices_ and speakers in the group, it
  shows the average volume of the speakers. Volume up and down work.
- The Apple TV does not report the app in front. The app select shows the app opened through the
  driver or the app that plays media.
- The Apple TV does not report the current account. The account select shows the last account chosen
  through the driver.
- Metadata, artwork and playback speeds depend on the app. Many apps send only some of them.
  For example, the Apple TV app sends genre and content rating, and season and episode for shows.
  The Music app sends the genre.
- The playback speed select is empty when the app reports no speed other than 1x or does not allow
  a speed change. Only speeds up to 2x are listed.
- Fast-forward and rewind depend on the app. In Disney+ they skip forward and back instead.
  HBO Max and Netflix do not support them. Skip works in all three.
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
- The audio output list starts with the Apple TV alone. Then come the groups of the Apple TV with
  1, 2, 3 and 4 other devices. A group size is in the list only if all groups of that size fit in
  64 entries in total; the first size that does not fit ends the list. The current group is
  always in the list: if it is missing, it is added as the last entry.

## Troubleshooting

- **The Apple TV is not in the setup list**: the search finds Apple TV devices on the same
  network as the Remote (or the computer that runs the driver), or through an mDNS reflector.
  Check that mDNS is not blocked between the Apple TV and the Remote, or tick _Advanced setup_ on
  the first page of the setup and enter the IP address of the Apple TV. Only Apple TV HD and
  Apple TV 4K are shown. See [Requirements](#requirements). When you run the setup again, an Apple
  TV that is already configured is not shown.
- **The pairing does not work**: in the AirPlay settings of the Apple TV, set _Allow Access_ to
  _Anyone on the Same Network_.
- **The Apple TV is not found after a tvOS update**: run the setup again, use
  _Configure a device_ and choose it in _Apple TV on the network_. The entity ids stay the same.
- **Siri does nothing**: Siri must be on in Settings > General > Siri on the Apple TV. Keep
  _Siri protocol_ of the Apple TV at _Auto_ (_Configure a device_ in the setup, with
  _Advanced setup_).
- **Volume does nothing**: the Apple TV must control the TV or receiver with HDMI CEC. See
  [Known limits](#known-limits).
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

At the level _trace_ for the whole log, the WebSocket library (`tungstenite`) logs every message
between the Remote and the driver in full. This is also the case with `UC_LOG_LEVEL=trace`, and
with a `RUST_LOG` that has the trace level for `tungstenite`. Such a log holds the values of a
setup, the PIN and the data of a backup: do not share it. _Trace for this driver only_ does not
log these messages.

[Log format](#log-format) explains the log lines.

## Backup and restore

Run the setup again on the Remote, tick _Advanced setup_ on the first page, and choose
_Back up the configuration_. The driver shows the configured devices in a text field. Copy the
text and keep it in a safe place.

To restore, tick _Advanced setup_ on the first page and choose _Restore a backup_, in the menu
or on the next page of a new setup. Paste the text. It replaces all configured devices. An empty
list removes all devices. The options of each Apple TV are in the backup, the log level is
not. A backup of an earlier version cannot be restored: make a new backup after the update.

The backup contains the pairing keys of the Apple TV devices. Do not share it. The driver never
writes the backup data to the log, but the level _trace_ for the whole log does, see
[Debug log](#debug-log). The messages of `UC_API_MSG_TRACING` show the backup data and the PIN
as `***`.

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
- The driver connects Companion first. Commands wait at most 0.5 seconds for MRP. Siri in the
  _MRP only_ mode waits for the MRP connect, also at most 10 seconds.
- The driver connects again at once when a connection that was up for 30 seconds or more is lost,
  when 3 commands or state reads time out within 60 seconds, and after a new pairing, address or
  device ids. The entities keep their state, and become unavailable only if that connect fails.
  After that, the wait between tries grows from 0.5 to 5 seconds.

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

Needs Rust 1.100 or later. `rust-toolchain.toml` pins the version for builds and checks. Install
it with `rustup toolchain install`.

```shell
cargo build --release
```

The default feature `mdns` announces the driver with mDNS. A build with `--no-default-features`
does not announce it.

The release build for the Remote is a static binary for `aarch64-unknown-linux-musl`, built on
an arm64 Linux host with `RUSTFLAGS="-C target-cpu=cortex-a55"`, the CPU of the Remote. It needs
no toolchain download. It is built with `--no-default-features`, which leaves out the mDNS
announcement of the driver: the Remote turns the announcement off for a driver that it runs. The
search for Apple TVs with mDNS is not part of that feature and stays. See
`.github/workflows/build.yml`.
A tag like `v1.2.3` creates a GitHub release with the archive
for the Remote and binaries for Linux and Windows, for amd64 and arm64.
A tag with `-`, like `v1.2.3-beta.1`, creates a pre-release.
Push the tag with git and let the workflow create the release. Do not publish the release in
the GitHub release page: a published release takes no new files, so the workflow cannot add them.
The tag needs a section for its version, without the `v`, in `CHANGELOG.md`, and the section needs
text. Without it, the build, the GitHub release and the Docker images stop. Both workflows check
it with `tools/release.sh --check-notes <tag>`.
A tag that is not a version like `v1.2.0` or `v1.2.0-pre01`, or that is too long (see below),
stops the build, the GitHub release and the Docker images. Both workflows check it with
`tools/release.sh --check-tag <tag>`. Delete such a tag: while it exists, builds of later commits
on `main` can fail.
The commit of the tag must be on `main`. If it is not, nothing is released and no Docker image is
pushed.
The CI run on `main` for the commit of the tag must pass. Both workflows wait for it, at most 20
minutes. Without a passed run, no release is published and the Docker image gets no tag.

`tools/release.sh [--dry-run] <version>` does these steps: it moves `[Unreleased]` in
`CHANGELOG.md` to a section for the version, opens the editor, commits, adds the tag, and after a
yes pushes `main` and the tag. `--dry-run` shows the change to `CHANGELOG.md` and changes no file.
It stops when the version is longer than 15 characters (pre-release) or 14 characters (stable), so
that dev builds after the tag fit in 20 characters.

The `driver.json` of an install archive allows a version of at most 20 characters, and all builds
use this rule. `build.rs` counts bytes: a version tag is ASCII, so each character is one byte. A
commit after a tag gets `<tag>g<hash>` after a pre-release tag (for example
`0.0.4-pre02g515633c`), or `<tag>-g<hash>` after a stable tag (for example `0.0.4-g515633c`).
The hash is cut to fit. The build fails when fewer than 4 hash characters fit.
A tagged commit gets the tag. When `git describe` finds no version tag, the version is the commit
hash; `build.rs` cuts it to fit.

The version is `UC_VERSION` when it is set, without a leading `v`. The Docker workflow sets it to
the image version, and the build of the Remote package sets it on each run with the rule above.
Without `UC_VERSION`, `build.rs` makes the version from `git describe` with the same rule. A build
gets `+d` at the end when the build inputs (`src`, `resources`, `locales`, `.cargo`, the Cargo
files, `rust-toolchain.toml` and the build scripts) have changes that are not committed, or files
that git does not track. Files that git ignores do not count. After a tag, the mark takes the room
of hash characters and is left out when fewer than 4 hash characters would be left. On a tagged
commit, it is left out when the version would be longer than 20 bytes. A build without git data has
the version `<Cargo.toml version>-non-git`. A version that is longer than 20 bytes stops the build.

`UC_RELEASE_DATE` (`YYYY-MM-DD`) sets the release date. The release and Docker workflows set it to
the build date. Without it, the date of `resources/driver.json` is used. The driver does not start
with a date in another form.

### Development

How the driver works: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

Comments wrap at 100 columns. Stable rustfmt cannot do this, so `tools/fmt-comments.sh` formats
the code and wraps the comments with nightly rustfmt of a fixed date. CI checks it. The pre-commit
hook in `.githooks` checks it before each commit, once it is turned on with
`git config core.hooksPath .githooks`.

```shell
rustup toolchain install
rustup component add rustfmt clippy llvm-tools-preview
rustup toolchain install "$(tools/fmt-comments.sh --toolchain)" --profile minimal --component rustfmt
cargo install cargo-llvm-cov cargo-audit cargo-deny
cargo install --locked --features cli "cargo-about@$(tools/third-party-licenses.sh --version)"
git config core.hooksPath .githooks
test "$(sed -nE 's/^FROM rust:([0-9.]+)-.*/\1/p' Dockerfile)" = "$(sed -nE 's/^channel = "(.*)"/\1/p' rust-toolchain.toml)"
cargo fmt --all --check
tools/fmt-comments.sh --check
tools/spdx-check.sh
tools/release.sh --check-notes "v$(sed -nE 's/^## \[([0-9][^]]*)\].*/\1/p' CHANGELOG.md | head -n 1)"
cargo clippy --locked --all-targets -- -D warnings
cargo clippy --locked --all-targets --no-default-features -- -D warnings
cargo clippy --locked --all-targets --features sensitive-logs -- -D warnings
cargo test --locked --no-fail-fast
RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps --document-private-items
tools/third-party-licenses.sh --check
cargo fmt --all --check --manifest-path tools/remote-sim/Cargo.toml
cargo clippy --locked --all-targets --manifest-path tools/remote-sim/Cargo.toml -- -D warnings
cargo test --locked --manifest-path tools/remote-sim/Cargo.toml --no-fail-fast
RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps --document-private-items --manifest-path tools/remote-sim/Cargo.toml
cargo llvm-cov --locked --all-features --summary-only --ignore-filename-regex '(test_support|tests)\.rs' --fail-under-lines 75
cargo deny --locked check
cargo deny --locked --manifest-path tools/remote-sim/Cargo.toml check
cargo audit
cargo audit --file tools/remote-sim/Cargo.lock
OPENSPEC_TELEMETRY=0 npx --yes --ignore-scripts @fission-ai/openspec@2.4.1 schema validate spec-driven-with-adr
OPENSPEC_TELEMETRY=0 npx --yes --ignore-scripts @fission-ai/openspec@2.4.1 validate --changes --strict --no-interactive
OPENSPEC_TELEMETRY=0 npx --yes --ignore-scripts @fission-ai/openspec@2.4.1 validate --specs --strict --no-interactive
python3 tools/openspec-version.py
```

These are the checks of CI. The `test` line checks that the Dockerfile and `rust-toolchain.toml`
name the same Rust version. CI also runs the tests on the computer targets of the release, and
`cargo check` with the minimum Rust version (`rust-version` in `Cargo.toml`). `cargo audit` and
`cargo deny` run when a `Cargo.toml`, a `Cargo.lock` or `deny.toml` changes, and daily.
CI sets `RUSTFLAGS="-D warnings"` for all steps, so a compiler warning also fails the test and
coverage steps there. The OpenSpec checks need Node 22.20 or newer; see
[docs/workflow.md](docs/workflow.md).

The `sensitive-logs` feature adds trace logs with the full Apple TV messages, and debug logs with
the fields of MRP messages during Siri. They can hold text input and account names: use it only
for tests, never in a release.

The allocation tests (`alloc_…`) run with the other tests. They count only the allocations of the
calling thread. To add one, measure with `util::alloc_count::measure`. Set the blocks limit to the
measured value and the bytes limit about 5 % above it, because other targets and Rust versions can
allocate a little more. Each run of the measured code must do the work of one real event: when it
changes state that later runs read, change its input in each run.

Add the changes for users to `CHANGELOG.md`. A release uses the section of its version as release
notes.

ratv is a git dependency with a fixed commit. To test local ratv changes, add this to
`~/.cargo/config.toml` and remove it when you are done:

```toml
[patch."https://github.com/henrikwidlund/ratv"]
ratv = { path = "/path/to/ratv/crates/ratv" }
```

#### Waits in tests

A test that waits until something happens uses `test_support::until` (or `until_with`,
`until_async`, `until_async_within`) in `src/test_support.rs`.

- These helpers use `WAIT_LIMIT` as the time limit, because a loaded CI machine with coverage can
  be many times slower than a local run.
- `WAIT_LIMIT` is also used in `timeout(WAIT_LIMIT, ..)`, in `set_read_timeout(Some(WAIT_LIMIT))`,
  and as a `Duration` limit in real time given to the code under test that the test does not
  expect it to reach.
- A test without real IO in its time checks uses paused tokio time (`tokio::time::pause()` or
  `start_paused = true`).
- With paused time, each poll of the helpers moves the clock, so timers of the code under test can
  fire during the wait. Such a wait uses `until_async_within` with a bound below each timer that
  can give the same state. The other helpers fail when paused time moved faster than real time in
  the wait (not when a poll takes more than `POLL` of real time).

A fixed `sleep` in a test is only used in the classes of this table. A comment on the line of the
sleep, or on the 3 lines above it, starts with the label of the class and gives a reason.

| Class                                                                                                        | Label                                               |
|--------------------------------------------------------------------------------------------------------------|-----------------------------------------------------|
| Order steps where nothing depends on an async result. With paused time: let all ready tasks run first.       | `// Only orders the steps:`                         |
| Give time for a check that nothing more happens, after the wait for the positive part.                       | `// Time for ... that must not come` (on one line)  |
| A time that the test checks or gives to the code.                                                            | `// Part of the time check:`                        |
| No state shows the end of a step. The test then checks less when that end comes late.                        | `// No state shows this end:`                       |
| The poll step of a wait-until loop.                                                                          | `// Poll step:`                                     |
| A delay of a fake or of the code under test.                                                                 | `// Fake delay:`                                    |
| A sleep in a loop with its own limit.                                                                        | `// Own limit:`                                     |

Each limit that is not `WAIT_LIMIT` has its own value and a `// Own limit: <reason>` comment on
its line or on the 3 lines above it: a deadline, a limit in paused time, and any other limit in a
`timeout`, a read timeout or an `elapsed() >` check outside an `assert`. Such a limit is one that
the test checks, a time given to the code under test, or a limit of a fake.

Tests that talk to the driver as a Remote use `TestDriver` in `src/test_support.rs` and run in real
time.

- Only `TestDriver::remote` builds a test Remote. It gives the test Remote `WAIT_LIMIT` for each
  wait for a message. `tests/process.rs` starts the built binary, so it cannot use `TestDriver`:
  it builds its own test Remote with the same `WAIT_LIMIT`.
- `expect_silence` of the test Remote waits a fixed time. It needs the label
  `// Time for ... that must not come`, as a sleep of that class.

The test `waits_use_the_wait_limit` checks the forms that it can find, the labels of the sleeps
(not whether the class is right), and where a test Remote is built. See
`src/wait_limit_tests.rs`.

### Device tests

`tools/manual_test.sh` runs the tests that need a person, and the tests that `tools/remote-sim` does
not have yet. It uses a real Apple TV and Remote and runs one step at a time.
It saves the results to `test-results/manual-test-results-<time>.md`.

`tools/remote-sim` tests the driver with a real Apple TV without a Remote. See
[tools/remote-sim/README.md](tools/remote-sim/README.md).

## Links

- [CONTRIBUTING.md](CONTRIBUTING.md): how to help.
- [SECURITY.md](SECURITY.md): how to report a security problem.
- [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md): rules for the community.
- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md): how the driver works.
- [docs/workflow.md](docs/workflow.md): how to plan a change, and where decisions are recorded.
- [tools/remote-sim/README.md](tools/remote-sim/README.md): device tests without a Remote.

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
