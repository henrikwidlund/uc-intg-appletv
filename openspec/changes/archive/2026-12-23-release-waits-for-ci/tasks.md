# Tasks

## 1. CI check in both workflows

- [x] 1.1 `.github/workflows/build.yml`: first step "Check that CI passed for the tag commit" of the job `release`, with the permission `actions: read`
- [x] 1.2 `.github/workflows/docker.yml`: the same step as first step of the job `merge`, with the permission `actions: read`
- [x] 1.3 Tests: no unit test and no remote-sim test, the change is in the workflows; the first tag after the change shows the step on GitHub

## 2. Records

Phase 2 depends on phase 1: it describes its behavior. No shared files.

- [x] 2.1 Update `README.md` (Build)
- [x] 2.2 Add the `CHANGELOG.md` entry
- [x] 2.3 Write the `packaging-and-release` delta (one ADDED requirement) and run `openspec validate --changes --strict`; the archive merges it into `openspec/specs/`
