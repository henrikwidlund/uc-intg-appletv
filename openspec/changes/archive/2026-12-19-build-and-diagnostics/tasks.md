# Tasks

Backfill: the code exists at `3ba1d3e`. The tasks record what was checked.

## 1. Packaging and release

- [x] 1.1 Check the archive, musl, native build, version and dirty-mark requirements against `.github/workflows/build.yml`, `build.rs` and `build_version.rs`; verify with the tests in `build_version.rs`
- [x] 1.2 Check the release requirements against the `changelog`, `attest` and `release` jobs and `tools/release.sh`
- [x] 1.3 Check the Docker requirements against `Dockerfile` and `.github/workflows/docker.yml`
- [x] 1.4 Check the license list, toolchain pin and SPDX requirements against `tools/third-party-licenses.sh`, `tools/spdx-check.sh` and `.github/workflows/ci.yml`; verify with `tools/third-party-licenses.sh --check` and `tools/spdx-check.sh` in CI

## 2. Logging and diagnostics

- [x] 2.1 Check the output, level order, level page and target requirements against `src/main.rs` and the logger of the UC Rust integration library (`ucr-integration`)
- [x] 2.2 Covered by the remote-sim step `debug_log` (it needs a real Apple TV)
- [x] 2.3 Check the text limits against `src/logging.rs`; verify with the tests in `src/logging.rs`
- [x] 2.4 Check the secret and `sensitive-logs` requirements against `Cargo.toml` and the message tracing of the library; verify with the CI clippy run with `--features sensitive-logs`
- [x] 2.5 Covered by the remote-sim step `log` (it needs a real Apple TV)

## 3. Records

- [x] 3.1 Copy the specs to `openspec/specs/<capability>/spec.md` and run `openspec validate --specs --strict`; it passes
- [x] 3.2 No new `CHANGELOG.md` entry: the behavior shipped before; the existing entries describe it.

## Workflow follow-up

- Archived on adoption day as part of the backfill (ADR 0001 point 6); no pull request implements it.
