# packaging-and-release Specification

## Purpose

Builds the driver into an archive that a Remote installs, into binaries for computers and into
a Docker image, each with its version and the licenses it contains, and releases them from a
tag on `main` only.

## Requirements

### Requirement: The Remote archive has a fixed set of files
Each build SHALL make the Remote archive `uc-intg-appletv-rs-<version>-aarch64.tar.gz` with exactly
the files `bin/driver`, `driver.json`, `LICENSE`, `THIRD-PARTY-LICENSES.md` and `version.txt`. The
packaged `driver.json` SHALL have the driver id `appletv_rs`, the version without the leading `v`,
and the build date as release date. The build SHALL read the archive back and fail when a file is
missing or extra (`missing: <file>`, or `extra:` and the file), or the version differs.

#### Scenario: A tag build
- **WHEN** the tag `v1.2.3` is built
- **THEN** the archive `uc-intg-appletv-rs-v1.2.3-aarch64.tar.gz` has the five files and its `driver.json` has the version `1.2.3`

#### Scenario: A missing file
- **WHEN** the packed archive lacks `version.txt`
- **THEN** the build fails with `missing: version.txt` and nothing is uploaded

### Requirement: The Remote binary is a static musl binary for the Remote CPU
The binary in the Remote archive SHALL be a static `aarch64-unknown-linux-musl` binary, built
natively on an arm64 Linux host with the CPU flags of the Remote (`-C target-cpu=cortex-a55`).
It SHALL NOT depend on the C library of the Remote firmware. The CPU flags SHALL be used only
for this binary.

#### Scenario: Install on a Remote
- **WHEN** a user installs the Remote archive with _Install custom_
- **THEN** the driver starts without system libraries of the firmware

### Requirement: Builds for computers are made on main and for tags
On `main` and for each version tag, the build SHALL make static musl binaries for Linux amd64
and arm64 as `.tar.gz`, and binaries for Windows amd64 and arm64 with a static C runtime as
`.zip`, each with `LICENSE` and `THIRD-PARTY-LICENSES.md`, without the Remote CPU flags.

#### Scenario: Linux arm64 on an older CPU
- **WHEN** the Linux arm64 binary runs on an arm64 CPU that is older than the Remote CPU
- **THEN** it runs, because it was built without the Remote CPU flags

### Requirement: The version fits in 20 characters
The version in the binary and in the Remote `driver.json` SHALL be at most 20 bytes. It SHALL be
`UC_VERSION` without the leading `v` when it is set and not empty, else the version from git: a
tagged commit gets the tag; a commit after a pre-release tag gets `<tag>g<hash>`, after a stable
tag `<tag>-g<hash>`, with the hash cut to fit; without a version tag, the cut commit hash. A
build without git SHALL get `<package version>-non-git`.

#### Scenario: A commit after a pre-release tag
- **WHEN** `git describe` gives `v0.0.4-pre04-31-g7e804a1c`
- **THEN** the version is `0.0.4-pre04g7e804a1c`

### Requirement: A tag that leaves too little room fails the build
A version of a commit after a tag that leaves fewer than 4 hash characters in 20 bytes SHALL fail
the build with a message that names the tag.

#### Scenario: A tag that leaves too little room
- **WHEN** a commit follows a tag that leaves fewer than 4 hash characters in 20
- **THEN** the build fails with a message that names the tag

### Requirement: A dirty build is marked
A version from git SHALL get `+d` at the end when its build inputs have changes that are not
committed, or new files that git does not ignore. Only the build inputs count, not the whole
repository. A version from `UC_VERSION` SHALL be used as it is, without the mark. Without a
version tag the mark SHALL always be added. After a tag it SHALL be added when it fits with at
least 4 hash characters, and on a tagged commit when it fits in 20 bytes; else the mark SHALL be
left out.

#### Scenario: A local build with an edited source file
- **WHEN** a developer builds after editing a source file on a commit after a stable tag
- **THEN** the version ends with `+d`

### Requirement: A release is made only by pushing a version tag on main
A tag `v<major>.<minor>.<patch>` with an optional suffix SHALL make a GitHub release with the
Remote archive and the binaries for computers. The tag commit SHALL be on `main`, and
`CHANGELOG.md` SHALL have a section with text for the version; else no GitHub release SHALL be
made. A tag with `-` SHALL make a pre-release. Each released file SHALL have a build provenance
attestation. A tag without that section SHALL get no Docker image either.

#### Scenario: A pre-release
- **WHEN** the tag `v1.2.3-beta.1` is pushed from `main` with its changelog section
- **THEN** a pre-release is published with the text of that section

### Requirement: A tag without release notes stops the build
When `CHANGELOG.md` has no section for the version of a tag, the build SHALL stop with
`CHANGELOG.md has no section for <version>`. When the section has no text, the build SHALL stop
with `the section for <version> in CHANGELOG.md is empty`.

#### Scenario: A tag without release notes
- **WHEN** the tag `v1.2.3` is pushed and `CHANGELOG.md` has no section `## [1.2.3]`
- **THEN** the build stops with `CHANGELOG.md has no section for 1.2.3` and no GitHub release is made

#### Scenario: A section without text
- **WHEN** the tag `v1.2.3` is pushed and the section `## [1.2.3]` of `CHANGELOG.md` has no text
- **THEN** the build stops with `the section for 1.2.3 in CHANGELOG.md is empty` and no GitHub release is made

### Requirement: The release is published after its files
The release SHALL be made as a draft, get all its files, and be published only then, because a
published release takes no new files. A user SHALL NOT publish it by hand on the release page.

#### Scenario: All files are attached
- **WHEN** a tag build has finished
- **THEN** the published release has the Remote archive and the four archives for computers

### Requirement: The release script moves the changelog section and pushes after a yes
The release script SHALL take a version like `1.2.0` or `1.2.0-pre01`, move `[Unreleased]` of
`CHANGELOG.md` to a section for it (a stable version also takes the sections of its
pre-releases), open the editor, commit `Release v<version>`, tag, and push `main` and the tag
only after a yes. It SHALL refuse a version longer than 14 (stable) or 15 (pre-release)
characters. `--dry-run` SHALL change nothing.

#### Scenario: A version that is too long
- **WHEN** a developer runs the release script with `1.2.0-beta.10.11`, which has 16 characters
- **THEN** it stops with an error that dev builds after it do not fit the 20 characters

### Requirement: A Docker image is pushed for each version tag
For each version tag whose commit is on `main` and whose version has a section with text in
`CHANGELOG.md`, the image `henrikwidlund/uc-intg-appletv` SHALL be pushed to Docker Hub for amd64
and arm64, with a build provenance attestation. The image SHALL get the tag of the version. Only
a stable version SHALL also get the tags `<major>.<minor>` and `latest`. A pull request SHALL
build the image without a push.

#### Scenario: A stable tag
- **WHEN** the tag `v0.0.3` is pushed from `main` with its changelog section
- **THEN** the image is pushed with the tags `0.0.3`, `0.0` and `latest`

#### Scenario: A pre-release tag
- **WHEN** the tag `v0.0.4-pre01` is pushed from `main` with its changelog section
- **THEN** the image is pushed with the tag `0.0.4-pre01` only

#### Scenario: A version without release notes
- **WHEN** the tag `v1.2.3` is pushed from `main` and `CHANGELOG.md` has no section with text for `1.2.3`
- **THEN** no image is built or pushed

### Requirement: The Docker image runs without a shell as a non-root user
The image SHALL contain only the static driver binary, the license files in `/licenses/` and the
empty folder `/data`. It SHALL run as user `65532`, keep its configuration in the volume `/data`
(`UC_CONFIG_HOME=/data`), and expose the WebSocket port 9090, which also serves the images.

#### Scenario: A named volume
- **WHEN** a user runs the image with a named volume on `/data`
- **THEN** the driver keeps `config.json` in that volume across restarts

### Requirement: The archives and the image list the third-party licenses
The archives and the Docker image SHALL contain `THIRD-PARTY-LICENSES.md`, the licenses of the
crates in the release builds without test and build script crates, made by a pinned
`cargo-about` version. CI SHALL fail when the committed list is not up to date, with
`THIRD-PARTY-LICENSES.md is not up to date`, or when it has a generic copyright line in place of a
real notice.

#### Scenario: A dependency update without the list
- **WHEN** a pull request changes a crate of the release builds in `Cargo.lock` and not the
  license list
- **THEN** CI fails with `THIRD-PARTY-LICENSES.md is not up to date`

### Requirement: Archives and the Docker image use the same Rust version
The Rust version pinned for builds and checks SHALL be the version of the Docker build image. CI
SHALL fail when the two differ, with
`Dockerfile has Rust '<image>', rust-toolchain.toml has '<pinned>'`. The minimum Rust version of the
package SHALL be checked in CI with `cargo check` of all targets.

#### Scenario: A new Docker image from Dependabot
- **WHEN** a pull request changes the Rust version of the Docker build image only
- **THEN** CI fails with `Dockerfile has Rust '<image>', rust-toolchain.toml has '<pinned>'`

### Requirement: Each Rust file names its license
Each Rust source file that git knows or does not ignore SHALL have an
`SPDX-License-Identifier` line in its first 5 lines. CI SHALL fail and name each file without
it as `<file>: no SPDX-License-Identifier line in the first 5 lines`.

#### Scenario: A new file without the header
- **WHEN** a pull request adds a Rust file without the SPDX line
- **THEN** CI fails with `<file>: no SPDX-License-Identifier line in the first 5 lines`

### Requirement: A release and its Docker image need a passed CI run
A GitHub release SHALL be published, and a Docker image SHALL get its tags, only after the CI run
on `main` for the tag commit has passed. The build workflow and the Docker workflow SHALL wait for
that run for at most 20 minutes. Without a passed run in that time, no release SHALL be published
and the image SHALL get no tag.

#### Scenario: CI failed for the tag commit
- **WHEN** a version tag is pushed with a commit whose CI run on `main` fails
- **THEN** no GitHub release is published and no Docker image gets a tag of the version

#### Scenario: CI still runs
- **WHEN** the files of a tag build are ready and the CI run for the tag commit is in progress
- **THEN** the release is published only after the CI run has passed
