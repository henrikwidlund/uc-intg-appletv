# Design

## Context

Current State Analysis, measured at commit `ee9ab7c` (`main`). See proposal.md - Why for the
motivation.

- `tools/release.sh:302`: `git push --atomic origin main "refs/tags/$tag"` pushes the release
  commit and the tag in one push.
- `.github/workflows/ci.yml:3-6`: CI runs on each push to `main`, without a path filter. A run
  for a push to `main` is not canceled by a later push.
- `.github/workflows/build.yml`: job `release` publishes the GitHub release. Its first step
  "Check that CI passed for the tag commit" waits for the CI run (commit `f3e7ed3`).
- `.github/workflows/docker.yml`: job `build` pushes the images by digest, without a tag. Job
  `merge` gives the image its tags. 0 steps of the workflow look at the CI run.

## Goals / Non-Goals

**Goals:**

- No published release and no tagged Docker image without a passed CI run for the tag commit.

**Non-Goals:**

- Tests in the build or the Docker workflow.
- A stop of the builds before CI has passed. The builds run in parallel with CI.
- A retry of a failed request to GitHub. A person runs the job again.

## Decisions

- **The check is a step in the last job that makes the result public**: first step of `release`
  in the build workflow, first step of `merge` in the Docker workflow. Alternative: a check job
  before the builds. Rejected: the builds would wait for CI, and a release would take longer.
- **The step asks GitHub for the CI run** of the workflow `ci.yml` with the tag commit as head
  commit, branch `main`, event `push`. It passes only for a completed run with the conclusion
  `success`. It checks every 30 s, at most 40 times (20 minutes).
- **The step is written in both workflows, not in `tools/release.sh`.** Both jobs have no
  checkout, and the other repositories of the maintainer use the same step. ADR 0020 rejected a
  copy of the tag rule in each workflow; this step is not the tag rule, see adr.md.
- **The images of the `build` job stay in the registry without a tag when the check fails.**
  No user gets them by a tag.
- No new ADR: the rule is narrow and lives in the spec, see adr.md.

## Risks / Trade-offs

- [The tag is not on the last commit of a push to `main`: no CI run has it as head commit] →
  The step fails with `No CI run on main for the tag commit`. `tools/release.sh` always pushes
  the tag with its commit as the last one.
- [CI fails for a reason outside the code, for example a runner problem] → Run the failed CI
  run again, then run the failed job again. The digest artifacts of the Docker workflow are
  kept for 1 day; after that, all jobs of the Docker workflow run again.
- [CI fails because of the code] → The tag gets no release. A fix needs a new tag.
- [CI takes longer than 20 minutes] → The step fails with a text that says to run the job
  again after CI.
- [A request to GitHub fails] → The step fails; nothing is published. Run the job again.

## Migration Plan

- Bounds: at most 40 requests and 20 minutes for each job. Both jobs have a time limit of 30
  minutes (ADR 0021).
- Verification: no unit test and no remote-sim test, the change is in the workflows. The step
  has not run on GitHub yet: the first tag after this change shows it. A review read the shell
  and the YAML of both steps.
- Nothing to migrate. A rollback reverts the commits.

## Open Questions

None.
