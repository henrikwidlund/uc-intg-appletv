# Proposal

## Why

`tools/release.sh` pushes the release commit and the tag together. The build workflow and the
Docker workflow run no tests. So a release and its Docker image can go public while the CI run
for that commit failed or still runs. Users then get a version that did not pass the checks.

## What Changes

- The GitHub release is published only after the CI run on `main` for the tag commit has
  passed. The release job waits for the run, at most 20 minutes.
- The Docker image gets its tags only after the same check.
- Without a passed CI run, no release is published and the image gets no tag.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `packaging-and-release`: one new requirement: a release and its Docker image need a passed CI
  run for the tag commit.

## Impact

- Integration API messages: none.
- Apple TV protocols: none.
- No tvOS version dependency.
- Code: `.github/workflows/build.yml` (job `release`), `.github/workflows/docker.yml` (job
  `merge`), `README.md` (Build).
- Both jobs get the permission `actions: read`.
- No work needed in ratv or in the UC Rust integration library (`ucr-integration`).
- No new dependencies.
