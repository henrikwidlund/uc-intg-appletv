# ADR 0020 — Releases come from pushed tags; CHANGELOG.md is the only source of the release notes

|                |                                                        |
| -------------- | ------------------------------------------------------ |
| **Status**     | Accepted                                               |
| **Supersedes** | — (none)                                               |
| **Date**       | 2026-12-21                                             |
| **Deciders**   | uc-intg-appletv maintainers                            |
| **Related**    | capability `packaging-and-release`, `.github/workflows/build.yml`, `.github/workflows/docker.yml`, `tools/release.sh`, `07ce719`, README.md "Build" |

## Context

A release of the driver is an install archive for the Remote, binaries for computers, a Docker
image, and release notes. Each is built by GitHub Actions. GitHub releases of this repository are
immutable: a published release takes no new files. A release that is published in the GitHub page
before the workflow has uploaded its files stays without them, and its version cannot be used
again.

## Decision

**A pushed tag `v<version>` makes the release.** The build workflow checks the tag, builds and
attests the files, makes a draft release, uploads the files, and then publishes it. Nobody
publishes a release in the GitHub page. A tag with `-` makes a pre-release.

**CHANGELOG.md is the only source of the release notes.** The section of the version is the text
of the release. A tag without such a section, or with an empty one, stops the build and the
GitHub release. Entries are short, in words that users of the Remote understand, and only for
what users notice.

**`tools/release.sh` does the local steps and holds the tag rule.** It moves `[Unreleased]` to the
version, commits, tags and pushes. `tools/release.sh --check-tag` checks the format and the length
of a tag; the build and the Docker workflows run it, so a tag pushed by hand gets the same checks
(`07ce719`). The commit of the tag must be on `main`.

**The release files of the build workflow are attested in their own job.** The Docker image is
attested in the merge job of `.github/workflows/docker.yml`.

README.md, section "Build", has the steps.

Reason: choices of the maintainer. On 2026-12-02 the CHANGELOG section replaced other release text
("CHANGELOG wins"). On 2026-12-03 the attestation of the release files moved to its own job, so that
a third-party action gets no OIDC token. On 2026-12-05 the draft-then-publish order was chosen,
because a release that is published in the GitHub page before the workflow uploads its files stays
without them. A choice of 2026-12-10 kept the rule that CHANGELOG entries are only for what
users notice ("Same rule as past sections: only things users notice."). The maintainer (2026-12-20):
"perhaps modify the release script to have an option to validate the tag instead, so we don't repeat
the rule all over?"

Alternatives considered:

- **Release notes from another source than CHANGELOG.md.** Rejected on 2026-12-02 ("CHANGELOG
  wins"). Reason (reconstructed): two sources of the text can differ.
- **The tag rule copied into each workflow.** Rejected on 2026-12-20: one rule in
  `tools/release.sh`, so it is not repeated.

## Consequences

**Positive**

- Each release has all its files and an attestation, and the text that CHANGELOG.md has.
- A bad tag fails early, in the same way for a tag from the script and a tag pushed by hand.

**Negative / costs**

- The files of a published release cannot be changed; a new tag is needed.
- A tag without a CHANGELOG section still builds and pushes the Docker image (README.md,
  "Build"). A choice of 2026-12-02 kept this, over stopping the image too; whether to stop it is
  still open.
