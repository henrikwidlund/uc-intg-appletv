# Proposal

## Why

A user installs the driver from a release archive and sends a log when something goes wrong.
Both must work every time: an archive that the Remote refuses, a version it does not accept, or
a log without the needed lines costs the user a working driver or the developer the error
report. The rules were in the workflows, the scripts, the README and the code. This backfill
records them as capabilities, measured at `3ba1d3e`.

## What Changes

- Records the existing behavior; no code changes.
- `packaging-and-release`: the Remote archive, the static musl build, the builds for computers,
  the version string, the release by tag push, the release script, the Docker image, the
  third-party license list, the toolchain pin and the SPDX check.
- `logging-and-diagnostics`: the log output and the journal prefix, the order of the log level
  sources, the log level page and the driver's own targets, the spans, the short one-line texts
  from the Remote, message tracing with hidden secrets, and the `sensitive-logs` feature.

## Capabilities

### New Capabilities

- `packaging-and-release`: how the driver is built, packaged and released.
- `logging-and-diagnostics`: what the driver logs, where, at which level, and what it never logs.

### Modified Capabilities

None.

## Impact

- Integration API: `driver.json` (driver id `appletv_rs`, `min_core_api` `0.20.0`, version of
  at most 20 characters for an install archive); the log level page uses `setup_driver` and
  `set_driver_user_data`; message tracing logs all Integration API messages.
- Apple TV protocols: none, except that the `sensitive-logs` feature of ratv logs the full
  Companion and MRP messages.
- No behavior here depends on a tvOS version.
- Library: the UC Rust integration library (`ucr-integration`, pinned at `a27ce7a`, features
  `artwork` and `logging`) writes the log, keeps `log_level.json`, offers the log level page and
  traces the messages. No work needed in ratv or the library.
- Tools: `cargo-about` 0.9.2 (pinned in the license script) for the license list; no new crate.
- Feature flags: `mdns` (default) and `sensitive-logs` (tests only).
