# ADR 0025 — The Docker image is attested in its own job

|                |                                                                          |
| -------------- | ------------------------------------------------------------------------ |
| **Status**     | Accepted, supersedes part of ADR-0020                                    |
| **Supersedes** | [ADR 0020](0020-releases-come-from-pushed-tags.md), only the sentence "The Docker image is attested in the merge job of `.github/workflows/docker.yml`." |
| **Date**       | 2026-12-21                                                               |
| **Deciders**   | uc-intg-appletv maintainers                                              |
| **Related**    | capability `packaging-and-release`, `.github/workflows/docker.yml`, `bf318dc` |

## Context

The attestation needs an OIDC token (`id-token: write`). Each step in the job that has this token
can use it. The merge job of `.github/workflows/docker.yml` runs three third-party actions
(`docker/setup-buildx-action`, `docker/login-action`, `docker/metadata-action`). A broken or
compromised one of them could use the token to sign a false provenance for an image in the name of
this repository. The release files of the build workflow are already attested in their own job for
this reason (`bf318dc`, ADR 0020).

## Decision

**The Docker image is attested in its own job, `attest`, after the merge job.** The merge job has
no `id-token: write` and passes the digest of the image as a job output. The `attest` job runs
only first-party steps: a plain `docker login` in a `run` step, then `actions/attest` with
`push-to-registry: true`. `actions/attest` reads the login from the Docker config file.

The rest of ADR 0020 stays in force.

Reason: a choice of the maintainer on 2026-12-21: the same split as for the release files. All
actions are pinned by commit, and the attestation runs only for tags, so this is hardening.

Alternatives considered:

- **`docker/login-action` in the `attest` job.** Rejected: it puts a third-party action next to
  the token again.
- **No push of the attestation to Docker Hub (`push-to-registry: false`).** Then no login is
  needed, but users who check the image in the registry find no attestation. Not needed: a plain
  `docker login` works with `actions/attest`.

## Consequences

**Positive**

- No third-party action runs in a job that can get the OIDC token.

**Negative / costs**

- One more job, with its own runner start, in each tag run.
- Only a tag run shows that the login and the push of the attestation work.
