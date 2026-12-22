# ADR 0029 — A tag without release notes gets no Docker image

|                |                                                                          |
| -------------- | ------------------------------------------------------------------------ |
| **Status**     | Accepted, supersedes part of ADR-0020                                    |
| **Supersedes** | [ADR 0020](0020-releases-come-from-pushed-tags.md), only the cost "A tag without a CHANGELOG section still builds and pushes the Docker image" with its open question |
| **Date**       | 2026-12-22                                                               |
| **Deciders**   | uc-intg-appletv maintainers                                              |
| **Related**    | change `no-image-without-release-notes`, capability `packaging-and-release`, `tools/release.sh`, `.github/workflows/build.yml`, `.github/workflows/docker.yml` |

## Context

A pushed version tag starts two workflows. The build workflow stops when `CHANGELOG.md` has no
section with text for the version, so no GitHub release is made. The Docker workflow did not
check this and pushed the image. A Docker image then existed for a version that has no release
and no release notes. ADR 0020 kept this and left open whether to stop the image too.

The check of the section was an `awk` rule with one copy in `tools/release.sh` and one in the
build workflow. ADR 0020 rejects a tag rule that is copied into each workflow.

## Decision

**A tag without a section with text in `CHANGELOG.md` gets no Docker image.** The `check` job of
`.github/workflows/docker.yml` checks the release notes before an image is built.

**`tools/release.sh` holds the rule for the release notes.**
`tools/release.sh --check-notes <tag> [<file>]` checks the tag like `--check-tag`, and that
`CHANGELOG.md` has a section with text for the version. With `<file>`, it writes the text of the
section to that file. It changes nothing else and needs no git state and no network. The build
workflow, the Docker workflow and the release run of the script use this one check.

The rest of ADR 0020 stays in force.

Reason: a choice of the maintainer on 2026-12-22: stop the image too, with one rule in the
release script.

Alternatives considered:

- **Keep the push of the image.** Rejected by the maintainer on 2026-12-22: an image then exists
  for a version that has no release.
- **The `awk` rule copied into the Docker workflow.** Rejected: ADR 0020 already rejects a tag
  rule that is copied into each workflow, and copies can differ.
- **The Docker workflow waits for the build workflow.** Not needed: the same check in both
  workflows gives the same result without a link between them.

## Consequences

**Positive**

- A tag without release notes gets no Docker image and no GitHub release.
- The rule for the release notes is in one place.

**Negative / costs**

- The two workflows still run apart. A build that fails after the checks, for example in a
  compile step, makes no GitHub release, but the Docker image can still be pushed.
