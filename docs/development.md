# Developer guide

How to build, release, check and test the driver. This page is for developers. How to install and
use the driver is in [README.md](../README.md). Run the commands from the root of the repository.

Contents:

- [Build](#build)
- [Release](#release)
- [Version string](#version-string)
- [Development](#development)
- [Device tests](#device-tests)

## Build

Needs Rust 1.101 or later. `rust-toolchain.toml` pins the version for builds and checks. Install
it with `rustup toolchain install`.

```shell
cargo build --release
```

The default feature `mdns` announces the driver with mDNS. A build with `--no-default-features`
does not announce it.

## Release

The release build for the Remote is a static binary for `aarch64-unknown-linux-musl`, built on
an arm64 Linux host with `RUSTFLAGS="-C target-cpu=cortex-a55"`, the CPU of the Remote. It needs
no Rust toolchain download, but `ring` has C code, so it needs the musl C compiler (`musl-tools`,
with `CC_aarch64_unknown_linux_musl=musl-gcc`). It is built with `--no-default-features`, which leaves out the mDNS
announcement of the driver: the Remote turns the announcement off for a driver that it runs. The
search for Apple TVs with mDNS is not part of that feature and stays. See
`.github/workflows/build.yml`.

A tag like `v1.2.3` creates a GitHub release with the archive
for the Remote and binaries for Linux and Windows, for amd64 and arm64.
A tag with `-`, like `v1.2.3-beta.1`, creates a pre-release.
Push the tag with git and let the workflow create the release. Do not publish the release in
the GitHub release page: a published release takes no new files, so the workflow cannot add them.

A release needs all of these:

- **Tag format**: a tag that is not a version like `v1.2.0` or `v1.2.0-pre01`, or that is too
  long (see below), stops the build, the GitHub release and the Docker images. Both workflows
  check it with `tools/release.sh --check-tag <tag>`. Delete such a tag: while it exists, builds
  of later commits on `main` can fail.
- **Release notes**: the tag needs a section for its version, without the `v`, in
  `CHANGELOG.md`, and the section needs text. Without it, the build, the GitHub release and the
  Docker images stop. Both workflows check it with `tools/release.sh --check-notes <tag>`.
- **Tag on `main`**: the commit of the tag must be on `main`. If it is not, nothing is released
  and no Docker image is pushed.
- **CI passes**: the CI run on `main` for the commit of the tag must pass. Both workflows wait
  for it, at most 20 minutes. Without a passed run, no release is published and the Docker image
  gets no tag.

When a job of a release fails:

- If the CI run for the commit of the tag failed, run the failed CI run again first. A code fix
  needs a new tag.
- Then run the failed jobs of the workflow again. They use the files that the first run built.
  GitHub keeps these files for three days (Build & Release) or one day (Docker). After that, run
  the whole workflow again.
- The GitHub release is a draft until all files are uploaded, so a failed run publishes no
  release.

`tools/release.sh [--dry-run] <version>` does these steps: it moves `[Unreleased]` in
`CHANGELOG.md` to a section for the version, opens the editor, commits, adds the tag, and after a
yes pushes `main` and the tag. `--dry-run` shows the change to `CHANGELOG.md` and changes no file.
It stops when the version is longer than 15 characters (pre-release) or 14 characters (stable), so
that dev builds after the tag fit in 20 characters.

## Version string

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

## Development

How the driver works: [docs/ARCHITECTURE.md](ARCHITECTURE.md).

Non-trivial work is planned as an OpenSpec change before it is built, and durable decisions are
ADRs: [docs/workflow.md](workflow.md), [docs/adr/](adr/README.md).

Comments wrap at 100 columns. Stable rustfmt cannot do this, so `tools/fmt-comments.sh` formats
the code and wraps the comments with nightly rustfmt of a fixed date. CI checks it. The pre-commit
hook in `.githooks` checks it before each commit, once it is turned on with
`git config core.hooksPath .githooks`.

Install once:

```shell
rustup toolchain install
rustup component add rustfmt clippy llvm-tools-preview
rustup toolchain install "$(tools/fmt-comments.sh --toolchain)" --profile minimal --component rustfmt
cargo install cargo-llvm-cov cargo-audit cargo-deny
cargo install --locked --features cli "cargo-about@$(tools/third-party-licenses.sh --version)"
git config core.hooksPath .githooks
```

Checks:

```shell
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
[docs/workflow.md](workflow.md).

The `sensitive-logs` feature adds trace logs with the full Apple TV messages, and debug logs with
the fields of MRP messages during Siri. They can hold text input and account names: use it only
for tests, never in a release.

Add the changes for users to `CHANGELOG.md`. A release uses the section of its version as release
notes.

ratv is a git dependency with a fixed commit. To test local ratv changes, add this to
`~/.cargo/config.toml` and remove it when you are done:

```toml
[patch."https://github.com/henrikwidlund/ratv"]
ratv = { path = "/path/to/ratv/crates/ratv" }
```

How to write an allocation test, and the rules for waits in tests:
[CONTRIBUTING.md](../CONTRIBUTING.md#writing-tests).

### Apple Music

Apple Music browse and search need a MusicKit developer token, and the repository has none. The
code is not tested with a real token. How it works:
[docs/ARCHITECTURE.md, Apple Music](ARCHITECTURE.md#apple-music) and
[README.md, Apple Music](../README.md#apple-music).

To try it with your own developer token:

1. Make a MusicKit developer token with the MusicKit key of your Apple Developer account. Make it
   without a limit to web origins, so that it works on the sign-in page (not checked, see
   [README.md, Apple Music](../README.md#apple-music)).
2. Start the driver and add it to a Remote, see [Run on a computer](../README.md#run-on-a-computer).
3. In the setup, enter the token in _Apple Music developer token_ (_Advanced setup_). Or write
   `{"developer_token": "<token>"}` to `apple_music.json` in the config folder before the start:
   the driver reads the file only at the start.
4. Browse the media player: the top level has `Apple Music`. Its charts need no sign-in.
5. For the library, choose _Sign in to Apple Music_ and open the address that the setup shows, on a
   computer or a phone in the same network. A firewall must let it reach port 9091, or the port of
   `UC_APPLE_MUSIC_SIGN_IN_PORT`.

The driver never logs the tokens, but a trace of `tungstenite` has them, see
[README.md, Debug log](../README.md#debug-log). Do not share such a log.

The tests make no request to Apple. `src/apple_music/fake.rs` is a fake Apple Music API for them:
a local `hyper` server on `127.0.0.1` that answers each request with the reply that the test gives
for its path and query (`Reply`), and keeps the path and the two token headers of each request
(`FakeApple::take`). A test gives the address of the fake to `Api::new`, for example with
`FakeApple::api`. The replies cover a JSON answer, a status, a redirect, a slow answer, an answer
that waits for the test (`Gate`), no answer, a large body and a body that breaks off. Tests with
paused Tokio time use `FakeApple::paused_api`. The sign-in tests open the sign-in page on a free
port of `127.0.0.1`.

## Device tests

`tools/manual_test.sh` runs the tests that need a person, and the tests that `tools/remote-sim` does
not have yet. It uses a real Apple TV and Remote and runs one step at a time.
It saves the results to `test-results/manual-test-results-<time>.md`. The comment at the top of
the script has the usage.

`tools/remote-sim` tests the driver with a real Apple TV without a Remote. See
[tools/remote-sim/README.md](../tools/remote-sim/README.md).
