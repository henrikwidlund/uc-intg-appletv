# Design

## Context

Current State Analysis, measured at commit `3b33e02` (`main`). See proposal.md - Why for the
motivation.

- `.github/workflows/build.yml:63-79`: the step "Release notes" of the `changelog` job reads the
  section with its own `awk` rule into `release-notes.md` and stops with
  `CHANGELOG.md has no section for <version>` when the file has no text.
- `tools/release.sh:235-240`: the release run has the same `awk` rule, piped into `grep -q`
  under `set -o pipefail`. When `grep -q` exits at the first match, `awk` can end with SIGPIPE,
  and the script then reports an empty section by mistake.
- `.github/workflows/docker.yml:24-52`: the `check` job runs `tools/release.sh --check-tag` and
  the check that the tag commit is on `main`. It does not read `CHANGELOG.md`.
- `tools/release.sh:33-63`: `--check-tag` checks the format and the length of a tag and exits
  before any git command.
- ADR 0020 keeps the push of the image for a tag without a section and leaves it open.

## Goals / Non-Goals

**Goals:**

- No Docker image for a tag without release notes.
- One rule for the release notes, in `tools/release.sh`.

**Non-Goals:**

- A link between the two workflows: a build that fails after the checks still does not stop the
  image.
- The tag format check and the check that the tag commit is on `main` stay as they are.

## Decisions

- **A check mode `--check-notes <tag> [<file>]` in `tools/release.sh`.** It runs the tag checks
  of `--check-tag`, then reads the section of the version. It stops with
  `CHANGELOG.md has no section for <version>` or
  `the section for <version> in CHANGELOG.md is empty`. With `<file>`, it writes the text of the
  section to that file, only when the check passes. It runs before the git checks of a release
  run, so it needs no clean tree, no tag and no network. Alternative: the `awk` rule copied into
  the Docker workflow. Rejected: ADR 0020 rejects a rule that is copied into each workflow.
- **The function `write_notes` is shared.** The check mode and the release run call it. `awk`
  writes to a file and `grep` reads the file, so no pipe can close early.
- **The Docker `check` job runs the check as its last step.** The `build` job needs `check`, so
  no image is built or pushed after a failure.
- **Three MODIFIED requirements, no ADDED one.** The stop of the image is stated in "A Docker
  image is pushed for each version tag" and in the last sentence of "A release is made only by
  pushing a version tag on main", which said the opposite. "A tag without release notes stops
  the build" stays about the build and gets the error text for a section without text.
- ADR 0029 records the decision. It supersedes only the kept gap of ADR 0020.

## Risks / Trade-offs

- [The two workflows run apart: a build that fails in a later step makes no release, but the
  image is pushed] → Kept. The checks that depend on the tag and on `CHANGELOG.md` are the same
  in both workflows.

## Migration Plan

- Bounds: none.
- Verification: `bash -n tools/release.sh`; `tools/release.sh --check-notes` for a version with a
  section (exit 0), for a version without a section (exit 1) and for a section without text
  (exit 1); OpenSpec validate. Only a tag run shows the new step of the Docker workflow.
- Nothing to migrate. A rollback reverts the commit.

## Open Questions

None.
