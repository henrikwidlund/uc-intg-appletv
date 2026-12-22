# ADR Review Manifest

## ADR Review Completed

- Date: 2026-12-22
- Reviewer: uc-intg-appletv maintainers
- Change: no-image-without-release-notes

## In-Force ADR Context Reviewed

- docs/adr/0001-adopt-openspec.md - the workflow of this change.
- docs/adr/0020-releases-come-from-pushed-tags.md - superseded by ADR 0029 only for the cost
  "A tag without a CHANGELOG section still builds and pushes the Docker image" and its open
  question. The rest stays in force, also the rejection of a tag rule that is copied into each
  workflow.
- docs/adr/0021-every-ci-job-has-a-time-limit.md - no new job; the `check` job keeps its limit.
- docs/adr/0025-the-docker-image-is-attested-in-its-own-job.md - not changed: the new step is in
  the `check` job, which has no OIDC token.

## Repository-Level ADRs Created

- docs/adr/0029-a-tag-without-release-notes-gets-no-docker-image.md - a tag without release
  notes gets no Docker image; `tools/release.sh --check-notes` is the one check.

## Notes

None.
