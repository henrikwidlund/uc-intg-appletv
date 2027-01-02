# Changelog

All notable changes to this project are listed in this file.
The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project uses [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

A release takes the text of its section as release notes. Before a release, rename `[Unreleased]`
to the version without the `v`, for example `[0.0.2] - 2026-12-07`. Then add a new empty
`[Unreleased]` section above it. `tools/release.sh` does this, see
[Release](docs/development.md#release).
A section without text stops the release. Release `v0.0.1` and the pre-releases of `v0.0.2` have
their notes only on GitHub.

## [Unreleased]

### Added

- Browse, search and play Apple Music in the media browser, without a developer account. Your own
  library needs a media user token.

## [0.0.4-pre06] - 2027-01-01

### Added

- Press-and-hold also for the buttons of the media player, for tests. `UC_PRESS_AND_HOLD` turns
  it on for the remote entity and the media player.
- A driver that does not run on the Remote, for example in Docker, can accept only clients that
  send the token that `UC_INTEGRATION_WEBSOCKET_TOKEN` sets.
- When an item has no image, the media player shows the icon of the app that plays it.
- When audio has no artist and no series name, the media player shows the album artist or the
  composer.
- New simple command `CAPTIONS_TOGGLE`: it turns captions on or off, like the captions button of
  the iPhone remote. Add the entities again to see it.
- New simple command `CLEAR_IMAGE_CACHE`: it makes the driver forget the images that it
  remembers for titles, for when a wrong image shows. Add the entities again to see it.
- Support for an Apple TV that requires an AirPlay password. The setup asks for the password,
  and the media info shows for such an Apple TV.
- The setup and the list of devices say when the AirPlay setting _Allow Access_ of the Apple TV
  blocks the driver.

### Changed

- The _Siri protocol_ setting of the advanced setup is gone. Siri uses Companion, and MRP only
  when Companion is not connected.
- When nothing plays, play/pause goes to the app on the screen, so one press is enough right
  after an app was opened. On the Home Screen it then does nothing. An option in the advanced
  setup turns this off for an Apple TV.
- Opening an app that is not installed (play media) sends nothing and logs that the app is not
  installed.
- When play media names an app that the driver does not know, the driver reads the app list
  again. An app that was just installed opens with the next try.
- A `UC_SETUP_TIMEOUT` that is not a whole number of seconds no longer stops the driver. The
  driver logs an error, and the setup has no time limit.
- When the Apple TV cannot be reached, the driver waits at most 5 seconds between tries instead
  of up to 30 seconds. An Apple TV that comes back is found sooner.
- Pressing buttons fast while the Apple TV connects or is busy no longer shows an error on the
  Remote. The extra presses are skipped.
- With HDMI CEC audio, the Apple TV has no volume level. The driver no longer sends a wrong
  volume that does not change. The volume buttons still work.
- A button that the Apple TV has no command for, such as a digit or a color button, no longer
  shows an error on the Remote.
- Error messages on the Remote have one style. A command that the driver does not know says so
  with its name.
- A button sequence or a repeat stops when the Remote goes to standby.
- Fewer warnings in the log: a command for an Apple TV that is off is no warning, and a failed
  connect while the network is not ready gives one warning, not two.
- A failed search in the setup says if it was a timeout or a connection error.
- "Pair a device again" shows a page while it searches for the Apple TV.
- The driver logs a warning for a value of `UC_PRESS_AND_HOLD` that it does not know.
- A version without release notes gets no Docker image.
- A version whose checks did not pass gets no release and no Docker image.
- The voice button wakes a sleeping Apple TV and then starts Siri.
- The media player shows only the volume, mute, shuffle and repeat controls that the Apple TV
  supports at the moment.
- A held button (`UC_PRESS_AND_HOLD`) whose release got lost ends 500 ms after the last request
  of the Remote. It was 300 ms.

### Fixed

- AirPlay speakers and TVs of other makers show up in the audio output list.
- A log at the level trace no longer holds the full messages between the Remote and the driver,
  with the PIN and the backup data in them.
- Shuffle and repeat show no error on the Remote when the app or the item that plays does not
  have them, for example a radio station.
- Siri hears what you say while a sleeping Apple TV wakes up.
- After fast channel changes in a live TV app, a channel no longer shows the image of another
  channel, and a program no longer loses its image.
- In a live TV app, channels whose programs have the same title no longer show the image of one
  of these channels.
- Turning on an Apple TV right after it was turned off works, also with the voice button.
- Mute toggle works when the Apple TV controls the volume of the TV or receiver over HDMI CEC.
- An IPv6 address that you enter in the setup is asked directly. Before, it only worked when
  the search of the network found the Apple TV too.
- An IPv6 address that you enter in the setup is kept as the address of the Apple TV, also when
  the Apple TV has an IPv4 address.
- A button press at the moment the connection to the Apple TV closes is no longer lost: it is
  sent after the reconnect.
- The setup no longer fails after the PIN for an Apple TV with unusual characters in its name
  or with a very long name.
- An Apple TV without a usable identifier is no longer offered in the setup.
- An Apple TV without a name is shown with its model or as `Apple TV` in the setup.
- The log no longer shows the content of a broken device entry in `config.json`.
- The playback position is not sent again when only the state or the length changed.
- A finished setup starts an Apple TV again that the driver had given up, also when nothing was
  changed.
- A restore of a backup starts an Apple TV again that the driver had given up, also when the
  backup does not change it.
- The voice button and held buttons (press-and-hold on) work when the Remote wakes while the
  driver connects, a try to connect fails and the next one works.
- After Home, the Remote no longer keeps a paused item that the Apple TV has dropped (tvOS 27.3).
- AirPlay speakers no longer drop out of the audio output list for some minutes.
- A new AirPlay speaker stays in the audio output list after it stops playing with the Apple TV.
- A repeat, a button sequence or a held button that wakes the Remote is sent in full. Before, it
  could stop after the first press.

## [0.0.4-pre05] - 2026-12-20

### Added

- The release archives and the Docker image contain the licenses of the third-party software in
  the driver.
- Press-and-hold for the buttons of the remote entity, for tests. `UC_PRESS_AND_HOLD` turns it
  on. A held key, fast forward or rewind that was still on when the connection was lost is
  ended at the next connect. In standby, a held Back or Home is ended when the Apple TV wakes.

### Changed

- A short loss of a connection no longer shows the Apple TV as unavailable. The driver connects
  again at once and keeps the state on the Remote. Only if that fails does it show as
  unavailable. Later tries come sooner at first and wait at most 30 seconds.
- When the Remote wakes while the driver connects and that connect fails, the driver tries again
  at once.
- A failure in the driver for one Apple TV ends only the connection to that Apple TV, and the
  driver connects it again, at most 3 times in 10 minutes. Then it stays unavailable until its
  setup is changed or the driver restarts. A failure in a command, a setup page or a Siri
  session gives an error on the Remote, and the driver keeps running.
- Clearer texts on the setup pages.
- A failed setup says what went wrong, for example a wrong PIN or an Apple TV that does not
  answer.
- After a wrong PIN, the setup asks for the new PIN that the Apple TV shows, up to 3 tries.
- When the Apple TV ends a pairing, the setup says so and asks to try again.
- A device in `config.json` with a value that cannot be used still loads. The value takes its
  default or is dropped, with a warning in the log. A bad identifier, key or pairing key of a
  device still moves the file to `config.json.bad-<time>`. Fields that the driver does not know
  are kept.
- A log level choice in _Advanced setup_ replaces the _Debug log_ checkbox. A debug log that
  was on must be chosen again.
- The log lines have a new layout and go to the standard output. `UC_LOG_LEVEL` sets the log
  level.
- `UC_API_MSG_TRACING` shows the messages only with a debug log level.
- A stop request while the driver starts stops it cleanly after the start.
- The driver runs on the integration library of Unfolded Circle.
- The driver for the Remote is one static program. It does not depend on the system libraries
  of the Remote.
- Images that the Apple TV sends without a URL are scaled and kept in the folder `artwork`, up
  to 16 MB. `UC_ARTWORK_CACHE_SIZE_MB` sets another limit. Only JPEG, PNG, WebP and GIF images
  are shown.
- The image URLs have the address that the Remote is connected to. `UC_ARTWORK_BASE_URL` sets
  another start of the URLs.
- The driver announces itself with mDNS with the host name `appletv-rs.local.`.
  `UC_MDNS_LOCAL_HOSTNAME` changes it.
- Command parameters are checked more strictly. A value of the wrong type or out of its range
  gives an error. A `repeat`, `hold` or `delay` of a remote command above its limit is lowered to
  the limit.
- `stop_send` is not supported without `UC_PRESS_AND_HOLD`.
- When many commands still wait for the Apple TV, a new command is refused with an error.
- The setup shows a page while it connects to the Apple TV. It ends with an error if the Apple
  TV does not answer in time.
- When nothing plays, the media player shows the name of the app as its title.
- The device cache files are kept in the data folder of the driver. Existing cache files move
  there at the first start.
- Only the newest few copies of a configuration file that could not be read are kept. Their
  names show the time in UTC.
- An unknown button name in `send_cmd` or `send_cmd_sequence` is answered as not
  supported.
- The power button of the Remote sends the toggle command of the remote entity.
- While the Apple TV is off, the Remote shows no title, artist, album, image, length or position.
- `UC_SETUP_TIMEOUT` sets a time limit for the setup. There is none by default.
- The driver does not start when `UC_INTEGRATION_INTERFACE`, `UC_INTEGRATION_HTTP_PORT`,
  `UC_ARTWORK_CACHE_SIZE_MB`, `UC_ARTWORK_BASE_URL` or `UC_SETUP_TIMEOUT` has a value that cannot
  be used.
  `UC_INTEGRATION_INTERFACE` must be an IP address.
- The setup uses the common pages of the integration library. They are translated; the Apple TV
  pages are in English.
- The options of a new Apple TV are on the page after the PIN.
- The _Siri protocol_ setting is set for each Apple TV, in its options. It starts at _Auto_. A
  choice of an earlier version is not kept.
- The setup searches the network without asking for an IP address. When it finds nothing, a
  page says so, and _Next_ searches again.
- _Advanced setup_ on the first page of the setup offers more: enter the IP address of the
  Apple TV, back up, restore, _Pair a device again_, the log level, and the IP address and
  Siri protocol of each Apple TV.
- Without _Advanced setup_, an IP address that you entered stays while the Apple TV has it, or
  while the search does not find the Apple TV. Otherwise the setup uses the address that it
  found.
- _Remove a device_ always asks which device.
- The list of devices in the setup marks an Apple TV that must be paired again.
- Backup and restore are separate, in a new format. A backup of an earlier version cannot be
  restored: make a new backup after the update. A restored empty list removes all devices.
- The devices are listed in the order in which they were added.
- A configuration file with a device that is not valid is moved aside, and the driver starts
  without devices.

### Fixed

- Skip forward and skip back work while a video is paused. Some apps, such as the Apple TV app,
  ignored them after a pause.
- The Screensaver command answered with an error after a wait, and could drop the connection to
  the Apple TV.
- A Siri press while the connection to the Apple TV closes as Siri starts shows the same error as
  a close before Siri starts.
- A second Siri press right after the first one could fail with "no audio".
- After the Home Screen, the Remote sometimes showed an app that did not play.
- The image of the item before could stay with a new item.
- A channel logo that showed for a moment before a program stays while the image of the
  program waits to be fetched, as it does when the fetch finds no image. The program keeps its
  own image for the next time it plays.
- Right after a setup, the Remote gets all entities of the new Apple TV.
- A log level of warning or error also applies to the mDNS lines.

## [0.0.4-pre04] - 2026-12-11

### Changed

- The driver sends fewer media player updates to the Remote.

## [0.0.4-pre03] - 2026-12-11

### Fixed

- The progress bar on the Remote moves more smoothly and shows the right position after the
  Remote wakes up.
- The subtitle list showed an Auto choice that did not work.

## [0.0.4-pre02] - 2026-12-10

### Fixed

- A video in the Apple TV app showed as paused.

## [0.0.4-pre01] - 2026-12-09

### Fixed

- The progress bar shows the right position after an item starts again or a new item starts.

## [0.0.3] - 2026-12-09

The notes of the pre-releases `0.0.3-pre01` to `0.0.3-pre02` are in the [GitHub releases](https://github.com/henrikwidlund/uc-intg-appletv/releases).

### Changed

- The first setup page says when the setup replaces the configured devices.
- Long text from the Remote is cut in the log and in error answers.
- A restore checks the backup more strictly.
- A new command ends a button sequence, a repeat or a hold that still runs, so the new command
  does not wait.

### Fixed

- The artist, the album and the image do not blink when the Remote wakes.
- A setup that starts right after a canceled setup is not stopped.
- The media player does not show an empty state for a moment when the Remote wakes.

## [0.0.2] - 2026-12-07

### Added

- _Debug log_ setting in the setup.
- _Siri protocol_ setting in the setup.
- `UNMUTE` simple command for the remote entity.
- Simple command `PLAY_PAUSE_HOLD`: holds the Play/Pause key for 1 second. Some apps, for
  example Infuse, open a menu for the selected item.
- A warning in the log when the port value (`UC_INTEGRATION_HTTP_PORT`) is not valid.

### Changed

- Siri uses Companion, the protocol of the iPhone remote. It uses MRP only when Companion is not
  connected.
- A voice session tells the user to turn on Siri when Siri is off on the Apple TV.
- Artwork comes from Companion.
- Commands that the current app cannot run are not sent.
- The playing item is read again when the Remote or the Apple TV wakes.
- The old paused item is cleared when the Apple TV wakes from sleep.
- Steadier connection: better reconnect after a lost connection, and a disconnect waits for a
  running command.
- More detail in the debug log. The message trace hides PINs and backups.
- Log lines in the log of the Remote have the time without the date and no level name in the
  text. The level is shown once, as in other integrations.
- A log message with line breaks is one entry in the log of the Remote.
- Warnings in the log show which connection they belong to.
- The setup page says which network the search covers.
- Lists of devices, apps and AirPlay outputs are sorted without regard to upper and lower case.
- Control characters are removed from the client name (`UC_CLIENT_NAME`).
- On a stop signal, the driver closes the connections to the Remote cleanly and stops fast.
- The connection id in the log has a number after the address.
- A button sequence with more than 200 presses is refused.
- The audio output list has only whole group sizes, and the current group is always in it.
- An IPv4 address typed in the setup is stored as typed when the Apple TV has it.
- A device in `config.json` with a wrong key is skipped at start, with an error in the log.
- Error texts for command parameters say if a parameter is missing or invalid. Setup error texts
  do not repeat the input.
- The field on the first setup page is named "Backup".
- The log says why the driver could not start its server.
- The log shows the version of the Remote when it connects.

### Fixed

- Now playing of apps like Netflix and YouTube on tvOS 27.2.
- Subtitles show as off when the Apple TV shows none.
- A paused video was sometimes cleared right after a connect.
- Artist, album and other details of the old item are cleared when nothing plays on the Home
  Screen.
- The same artwork was sometimes sent again.
- An Apple TV with a new network address was sometimes not found again.
- After a driver update, selects, sensors and the Siri entity could stay unavailable on the
  Remote.
- The connection to the Remote did not always close cleanly.
- Play/pause in the screensaver did not always resume a paused video.
- Play/pause pressed more than once in the screensaver sometimes went back a screen.
- Subtitle tracks named "Off" or "Auto" could not be selected.
- Apps, AirPlay outputs or accounts with the same name could not all be selected. The later ones
  get a number after the name.
- Voice sessions of two Remotes at the same time could get mixed up.
- A voice session did not always end when its Apple TV was removed or changed.
- A new connection of the Remote could lose its session when it used the address and port of an
  old one.
- A stored IPv6 link-local address was not replaced by a better address.
- A wrong page offset in browse.
- A failed artwork fetch could leave the image of an older item.
- A Siri session could start after a disconnect that came while it waited.
- The setup could report a failed save when the configuration was saved.
- Volume and mute did not follow a speaker group that changed after the connect.

### Security

- Dependency updates that fix known vulnerabilities.
- The Docker build leaves out local configuration and pairing credentials.

[Unreleased]: https://github.com/henrikwidlund/uc-intg-appletv/compare/v0.0.4-pre06...HEAD
[0.0.4-pre06]: https://github.com/henrikwidlund/uc-intg-appletv/releases/tag/v0.0.4-pre06
[0.0.4-pre05]: https://github.com/henrikwidlund/uc-intg-appletv/releases/tag/v0.0.4-pre05
[0.0.4-pre04]: https://github.com/henrikwidlund/uc-intg-appletv/releases/tag/v0.0.4-pre04
[0.0.4-pre03]: https://github.com/henrikwidlund/uc-intg-appletv/releases/tag/v0.0.4-pre03
[0.0.4-pre02]: https://github.com/henrikwidlund/uc-intg-appletv/releases/tag/v0.0.4-pre02
[0.0.4-pre01]: https://github.com/henrikwidlund/uc-intg-appletv/releases/tag/v0.0.4-pre01
[0.0.3]: https://github.com/henrikwidlund/uc-intg-appletv/releases/tag/v0.0.3
[0.0.2]: https://github.com/henrikwidlund/uc-intg-appletv/releases/tag/v0.0.2
