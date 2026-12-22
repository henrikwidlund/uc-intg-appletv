# Tasks

## 1. One check of the release notes

- [x] 1.1 Add `--check-notes <tag> [<file>]` and the function `write_notes` to `tools/release.sh`; the release run calls `write_notes` in place of its `awk | grep -q` pipe
- [x] 1.2 `.github/workflows/build.yml`: the step "Release notes" runs `tools/release.sh --check-notes "$TAG" release-notes.md`
- [x] 1.3 `.github/workflows/docker.yml`: add the step "Check the release notes" to the `check` job
- [x] 1.4 Tests: no unit test and no remote-sim test, the change is in the release script and the workflows; run `bash -n tools/release.sh` and `--check-notes` for a version with a section, without a section and with a section without text

## 2. Records

Phase 2 depends on phase 1: it describes its behavior. No shared files.

- [x] 2.1 Update `README.md` (Build) and write ADR `docs/adr/0029-a-tag-without-release-notes-gets-no-docker-image.md` (supersedes the kept gap of ADR 0020)
- [x] 2.2 Add the `CHANGELOG.md` entry
- [x] 2.3 Write the `packaging-and-release` delta (three MODIFIED requirements: the release rule, the build stop, the Docker image) and run `openspec validate --changes --strict`; the archive merges it into `openspec/specs/`
