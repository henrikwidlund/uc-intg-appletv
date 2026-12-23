# Spec Delta

## ADDED Requirements

### Requirement: A release and its Docker image need a passed CI run
A GitHub release SHALL be published, and a Docker image SHALL get its tags, only after the CI run
on `main` for the tag commit has passed. The build workflow and the Docker workflow SHALL wait for
that run for at most 20 minutes. Without a passed run in that time, no release SHALL be published
and the image SHALL get no tag.

#### Scenario: CI failed for the tag commit
- **WHEN** a version tag is pushed with a commit whose CI run on `main` fails
- **THEN** no GitHub release is published and no Docker image gets a tag of the version

#### Scenario: CI still runs
- **WHEN** the files of a tag build are ready and the CI run for the tag commit is in progress
- **THEN** the release is published only after the CI run has passed
