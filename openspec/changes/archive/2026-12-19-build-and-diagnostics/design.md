# Design

## Context

Current State Analysis, measured at commit `3ba1d3e` (`main`):

Packaging and release:

- `Cargo.toml`: version `0.1.0`, `rust-version = "1.100"`, features `default = ["mdns"]`,
  `mdns`, `sensitive-logs`; release profile `lto = true`, `codegen-units = 1`, `opt-level = "s"`,
  `strip = true`.
- `rust-toolchain.toml`: channel `1.100.1`. `Dockerfile:2`: `rust:1.100.1-alpine3.24`.
- `build.rs` (156 lines): `BUILD_INPUTS` (`:18-28`), `version` (`:46-54`), `get_git_version`
  (`:58-70`), `is_git_dirty` (`:125-142`), `write_git_info` (`:144-156`).
- `build_version.rs`: `MAX_VERSION_LEN` = 20 (`:12`), `DIRTY_MARK` = `+d` (`:15`),
  `MIN_HASH_LEN` = 4 (`:18`), `fit_version` (`:30-58`), `check_length` (`:61-71`);
  10 tests (0 property tests).
- `.github/workflows/build.yml` (370 lines): jobs `changelog` (`:35`, tag runs only: tag commit on
  `main`, release notes from `CHANGELOG.md`), `build` (`:83`, the Remote archive, native
  `ubuntu-26.04-arm`, `RUSTFLAGS: -C target-cpu=cortex-a55` at `:95`, version at `:107-139`,
  package at `:156-167`, read back at `:169-180`), `native` (`:189`, Linux musl and Windows,
  main and tags), `attest` (`:305`), `release` (`:333`, draft at `:355`, publish at `:367`).
- `.github/workflows/docker.yml` (194 lines): `check` (`:24`, tag commit on `main`), `build`
  (`:48`, amd64 and arm64, push by digest except for pull requests), `merge` (`:132`, image
  tags `{{version}}` and `{{major}}.{{minor}}`, attestation).
- `.github/workflows/ci.yml` (237 lines): Rust version check (`:35-42`), SPDX check (`:45-46`),
  fmt, comment wrap, clippy (default, `--no-default-features`, `--features sensitive-logs`),
  docs, license list check (`:92-93`), tests on four targets, remote-sim checks, coverage
  (75 % of lines), `msrv` (`:212`).
- `tools/release.sh` (233 lines): version check and length limit (`:37`), checks of the branch,
  the tree and the tag, the changelog move (`:75-199`), commit, tag, push after a yes.
- `tools/archive-check.sh`, `tools/spdx-check.sh`, `tools/third-party-licenses.sh` (cargo-about
  `0.9.2` at `:24`, the check for generic copyright lines at `:65`), `about.toml`.
- `resources/driver.json`: `driver_id` `appletv_rs`, `min_core_api` `0.20.0`, empty `version`.
- `src/configuration.rs`: `driver_metadata` puts the build version and the release date of a
  release build into the metadata.

Logging:

- `src/main.rs:56-60`:
  `ucr_integration::logging::init().with_driver_targets([crate name, "ratv", "ucr_integration"])`;
  `:99`: `with_log_level(log)` adds the log level page.
- `src/logging.rs` (245 lines, 6 tests (3 property tests)): `REMOTE_TEXT_CHARS` = 100 (`:12`),
  `ERROR_TEXT_CHARS` = 300 (`:15`), `RemoteText` (`:20-35`), `RemoteError` (`:42-55`),
  `breaks_line` (`:59-61`), `error_text` (`:65-71`), `is_one_line` (`:75-84`). Used by
  `src/errors.rs:48-75`, `src/driver/handlers.rs:161-168`, `src/device/commands.rs:162-173`,
  `src/device/browse.rs:93`.
- Spans: `setup` (`src/setup/mod.rs:487-489`) and `device` (`src/device/actor/mod.rs:213`), both
  `debug_span!`.
- `Cargo.toml` feature `sensitive-logs = ["ratv/sensitive-logs"]`.

The UC Rust integration library (`ucr-integration`, at `a27ce7a`) writes the log lines, adds the
journal prefix, reads `RUST_LOG` and `UC_LOG_LEVEL`, keeps `log_level.json`, and traces and redacts
the messages.

## Goals / Non-Goals

**Goals:**

- An archive that the Remote accepts on every build path: version length, file list, static
  binary.
- One release path (a tag on `main`) that cannot publish a release without all its files.
- A debug log that a user can turn on from the setup, without a shell.

**Non-Goals:**

- macOS binaries: the macOS runners often waited a long time for a job (`7749f42`); the jobs are
  commented out.
- The log lines of each part of the driver: each capability names its own lines.

## Decisions

### Static musl build for the Remote

See ADR 0010.

### The 20-character version on every build path

The `driver.json` of an install archive allows at most 20 characters (`7112f19`). The workflow,
`build.rs` and the release script use the same rule, so a dev build after any allowed tag fits.
The release script keeps the version short enough for that (14 stable, 15 pre-release).

### Draft first, then publish

An immutable release takes no new files after it is published, so a pre-release tag failed at
the upload (`8b38e76`). The release job makes a draft, uploads, and then publishes.

### Same Rust version for archives and image

`a40ba30`: the archives and the Docker image must use the same compiler. Dependabot updates only
the Dockerfile, so CI fails until `rust-toolchain.toml` follows.

### The library logger with the driver's targets

The driver uses the logger of the library (`d4bc42d`, "Use the logger of the library"): the
library gives debug lines a journal priority that the log export of the Remote keeps, and it
can set debug for the driver only (unfoldedcircle/integration-rust-sdk#155 and #162). See ADR
0002.

### Texts from the Remote are cut and escaped

A Remote can send any text. A log line or an error answer with such text is cut and escaped, so
that a log line stays one short line (`93478f1`, `a3b9b0e`).

## Risks / Trade-offs

- [A tag without changelog text] → the `changelog` job fails before the long builds; nothing is
  released. Docker images are still pushed for it.
- [A tag commit that is not on `main`] → neither a release nor an image.
- [A broken archive] → read back after packing; the build fails before the upload.
- [A license file changes in a crate update] → the license script fails on a generic copyright
  line; the generic Zlib text has none and is not caught.
- [A debug level slows the driver] → the level page says so; the level stays until
  `Default (<level>)`.
- [A test build with `sensitive-logs` reaches a user] → release builds never set the feature; CI
  runs clippy with it only to keep it compiling.

Bounds: version 20 bytes; at least 4 hash characters; release script versions 14 or 15 characters;
3 bad config files (see `device-store`); Remote texts 100 characters, error texts 300; job time
30 minutes for each workflow job, 45 minutes for the coverage job.

## Migration Plan

Nothing to migrate: this change records the behavior at `3ba1d3e`. Verification target: the
tests of `build_version.rs` and `src/logging.rs`, default features; the CI jobs of each pull
request; the remote-sim steps `debug_log` and `log` against a real Apple TV; on the Remote, the
install of the archive and the log export.

## Open Questions

None.
