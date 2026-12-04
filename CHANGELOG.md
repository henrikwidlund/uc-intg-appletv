# Changelog

All notable changes to this project are listed in this file.
The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project uses [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

A release takes the text of its section as release notes. This text replaces text that was typed
on the GitHub release page. Before a release, rename `[Unreleased]` to the version without the
`v`, for example `[0.0.2-pre13] - 2026-12-02`. Then add a new empty `[Unreleased]` section above
it. Releases up to `v0.0.2-pre12` have their notes only on GitHub.

## [Unreleased]

### Added

- `UNMUTE` simple command for the remote entity.

### Changed

- Commands that the current app cannot run are not sent.
- A wake onto the Home Screen clears the old paused item.
- Steadier connection: better reconnect after a lost connection, and a disconnect waits for a
  running command.
- More detail in the debug log. The message trace hides PINs and backups.
- Warnings in the log show which connection they belong to.
- The setup page says which network the search covers.
- Lists of devices, apps and AirPlay outputs are sorted without regard to upper and lower case.
- Control characters are removed from the client name (`UC_CLIENT_NAME`).

### Fixed

- Now playing of apps like Netflix and YouTube on tvOS 27.2.
- A paused video was sometimes cleared right after a connect.
- The same artwork was sometimes sent again.
- An Apple TV with a new network address was sometimes not found again.
- The connection to the Remote did not always close cleanly.
- Play/pause in the screensaver did not always resume a paused video.
- Play/pause pressed more than once in the screensaver sometimes went back a screen.
- Subtitle tracks named "Off" or "Auto" could not be selected.
- Apps, AirPlay outputs or accounts with the same name could not all be selected. The later ones
  get a number after the name.
- Voice sessions of two Remotes at the same time could get mixed up.
- A voice session did not always end when its Apple TV was removed or changed.

### Security

- Dependency updates that fix known vulnerabilities.
- The Docker build leaves out local configuration and pairing credentials.
