# Spec Delta

## MODIFIED Requirements

### Requirement: A release is made only by pushing a version tag on main
A tag `v<major>.<minor>.<patch>` with an optional suffix SHALL make a GitHub release with the
Remote archive and the binaries for computers. The tag commit SHALL be on `main`, and
`CHANGELOG.md` SHALL have a section with text for the version; else no GitHub release SHALL be
made. A tag with `-` SHALL make a pre-release. Each released file SHALL have a build provenance
attestation. A tag without that section SHALL get no Docker image either.

#### Scenario: A pre-release
- **WHEN** the tag `v1.2.3-beta.1` is pushed from `main` with its changelog section
- **THEN** a pre-release is published with the text of that section

### Requirement: A tag without release notes stops the build
When `CHANGELOG.md` has no section for the version of a tag, the build SHALL stop with
`CHANGELOG.md has no section for <version>`. When the section has no text, the build SHALL stop
with `the section for <version> in CHANGELOG.md is empty`.

#### Scenario: A tag without release notes
- **WHEN** the tag `v1.2.3` is pushed and `CHANGELOG.md` has no section `## [1.2.3]`
- **THEN** the build stops with `CHANGELOG.md has no section for 1.2.3` and no GitHub release is made

#### Scenario: A section without text
- **WHEN** the tag `v1.2.3` is pushed and the section `## [1.2.3]` of `CHANGELOG.md` has no text
- **THEN** the build stops with `the section for 1.2.3 in CHANGELOG.md is empty` and no GitHub release is made

### Requirement: A Docker image is pushed for each version tag
For each version tag whose commit is on `main` and whose version has a section with text in
`CHANGELOG.md`, the image `henrikwidlund/uc-intg-appletv` SHALL be pushed to Docker Hub for amd64
and arm64, with a build provenance attestation. The image SHALL get the tag of the version. Only
a stable version SHALL also get the tags `<major>.<minor>` and `latest`. A pull request SHALL
build the image without a push.

#### Scenario: A stable tag
- **WHEN** the tag `v0.0.3` is pushed from `main` with its changelog section
- **THEN** the image is pushed with the tags `0.0.3`, `0.0` and `latest`

#### Scenario: A pre-release tag
- **WHEN** the tag `v0.0.4-pre01` is pushed from `main` with its changelog section
- **THEN** the image is pushed with the tag `0.0.4-pre01` only

#### Scenario: A version without release notes
- **WHEN** the tag `v1.2.3` is pushed from `main` and `CHANGELOG.md` has no section with text for `1.2.3`
- **THEN** no image is built or pushed
