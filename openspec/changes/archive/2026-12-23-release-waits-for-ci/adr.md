# ADR Review Manifest

## ADR Review Completed

- Date: 2026-12-23
- Reviewer: uc-intg-appletv maintainers
- Change: release-waits-for-ci

## In-Force ADR Context Reviewed

- docs/adr/0001-adopt-openspec.md - the workflow of this change.
- docs/adr/0020-releases-come-from-pushed-tags.md - not changed: a pushed tag still makes the
  release. Its rejected alternative is a copy of the tag rule in each workflow. The CI check is
  not the tag rule, and the jobs that run it have no checkout of `tools/release.sh`; the
  maintainer chose the step in both workflows on 2026-12-23.
- docs/adr/0021-every-ci-job-has-a-time-limit.md - no new job; the wait of 20 minutes fits the
  limit of 30 minutes of both jobs.
- docs/adr/0025-the-docker-image-is-attested-in-its-own-job.md - not changed: the new step is
  in the `merge` job, which has no OIDC token.
- docs/adr/0029-a-tag-without-release-notes-gets-no-docker-image.md - not changed: the release
  notes check stays in the `check` job.

## Repository-Level ADRs Created

None.

## Notes

None.
