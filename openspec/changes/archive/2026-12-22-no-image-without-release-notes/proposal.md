# Proposal

## Why

A pushed version tag without a section in `CHANGELOG.md` stops the build and the GitHub release,
but the Docker workflow still pushes the image. A Docker image then exists for a version that has
no release and no release notes. The check of the section is also an `awk` rule with two copies,
one in `tools/release.sh` and one in the build workflow, which can differ.

## What Changes

- A version tag without a section with text in `CHANGELOG.md` gets no Docker image.
- `tools/release.sh --check-notes <tag> [<file>]` is the only check of the release notes. The
  build workflow, the Docker workflow and the release run of the script use it.
- The check reads the section into a file before it looks for text, so a pipe that closes early
  cannot report an empty section by mistake.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `packaging-and-release`: a version tag gets a Docker image only when its version has a
  section with text in `CHANGELOG.md`; the build has its own error text for a section without
  text.

## Impact

- Integration API messages: none.
- Apple TV protocols: none. No tvOS version dependency.
- Code: `tools/release.sh`, `.github/workflows/build.yml`, `.github/workflows/docker.yml`,
  `README.md`, `CHANGELOG.md`, new ADR 0029.
- No work needed in ratv or in the UC Rust integration library (`ucr-integration`).
- No new dependencies.
