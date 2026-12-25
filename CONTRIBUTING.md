**Copyright notice**
This template is based on https://github.com/dotnet/runtime/blob/main/CONTRIBUTING.md

# Contributing to `uc-intg-appletv`

You can contribute with issues and PRs. File an issue for a problem you find. Code contributions are welcome.

Please follow the [Code of Conduct](CODE_OF_CONDUCT.md).

Rules for changes and tests, for people and AI agents, are in [AGENTS.md](AGENTS.md).

## What is merged

Maintainers merge changes that improve the project.

Maintainers do not merge changes that only change style or make the code harder to read. A change can be reverted if it breaks something.

Contributions must also follow the other rules in this document.

## DOs and DON'Ts

Please do:

- **DO** follow the style of the file you change, even if it differs from the general guidelines.
- **DO** run `tools/fmt-comments.sh` (needs nightly rustfmt, see the README) and `cargo clippy`
  before you push.
- **DO** keep discussions focused. For a new topic, open a new issue.

Please do not:

- **DON'T** make PRs for style changes only.
- **DON'T** send big PRs without warning. Open an issue first, so we can agree on a direction before you spend a lot of time.
- **DON'T** commit code that you did not write. If you find code that fits this project, open an issue and discuss it first.
- **DON'T** change license files or headers. If you see a problem with them, open an issue.
- **DON'T** add new features without an issue and a discussion first.

## Breaking Changes

Describe breaking changes in the PR and explain why they are needed.

## Suggested Workflow

1. Create an issue for your work.
    - You can skip this for small changes.
    - Use an existing issue on the topic if there is one.
    - Get agreement that the change is a good one.
    - Say if you plan to implement it. You can ask to be assigned to the issue.
2. Create a fork of the repository on GitHub, if you do not have one.
3. In your fork, create a branch from `main` (`git checkout -b mybranch`).
    - Use a name that shows the purpose, for example `githubhandle/bug-description` or `githubhandle/feat-issue_id`.
4. Make your changes on the branch.
    - Non-trivial work: plan a change first, see [docs/workflow.md](docs/workflow.md).
    - See [Build](README.md#build) for how to build.
    - Add the changes for users to `CHANGELOG.md` under `[Unreleased]`: one short line each, in
      words that users of the Remote understand.
5. Add tests for your change, if applicable.
    - In a test that waits for something that must come, use the `until` helpers and `WAIT_LIMIT`
      from `src/test_support.rs`. A test that talks to the driver as a Remote uses `TestDriver`,
      except `tests/process.rs`, which starts the built binary.
      See [Waits in tests](README.md#waits-in-tests).
    - Commit new files in `proptest-regressions/`. A property test that fails makes this folder
      and writes the case there, and the test runs it first after that.
6. Run the checks in [Development](README.md#development).
    - All checks must pass. CI sets `RUSTFLAGS="-D warnings"`, so a compiler warning also fails
      the test and coverage steps there.
7. Commit your changes.
    - Follow [Commit Messages](#commit-messages).
8. Create a PR against the **main** branch.
    - Describe the issue or improvement, the type of change and linked issues.
    - Check that all CI checks pass.
9. Wait for feedback from the maintainers.
10. When the maintainers approve and all checks pass, the PR is merged.
    - You can delete your branch after the merge.

## Lock files

The repository has two lock files: `Cargo.lock` and `tools/remote-sim/Cargo.lock`.
`tools/remote-sim` is its own workspace, so `cargo update` in the root does not update its lock
file.

Run `tools/update-locks.sh` to update both. Each lock file gets only the crates it has, for
example `tools/update-locks.sh -p serde_json` or `tools/update-locks.sh serde_json`. A lock file
that has none of them is not updated. Without crates, the script updates all crates in both
files. Each crate must be in at least one lock file, else the script fails. The script accepts only
a few `cargo update` options; the comment at the top of the script lists them.

`THIRD-PARTY-LICENSES.md` lists the licenses of the crates in the driver. The release archives
and the Docker image contain it, and CI fails when it is not up to date.
`tools/third-party-licenses.sh` writes it. The comment at the top of the script says when to run
it and how to install [cargo-about](https://github.com/EmbarkStudios/cargo-about).

## Testing with real devices

Some changes need a real Apple TV and Remote. `tools/manual_test.sh` runs the manual tests step by step. Run `tools/remote-sim` for the automatic checks; it asks on the terminal when it needs you. In your PR, say which devices and software versions you tested with.

## Commit Messages

Format commit messages like this (based on [A Note About Git Commit Messages](https://tbaggery.com/2008/04/19/a-note-about-git-commit-messages.html)):

```
Summarize change in 50 characters or less

Add more detail after the first line. Leave one blank line below the
summary and wrap all lines at 72 characters or less.

If the change fixes an issue, leave another blank line after the last
paragraph and write the issue in the format below.

Fix #42
```

Keep commits focused. Do not mix unrelated changes in one commit. Do not split one change into many small commits.

## PR - CI Process

CI runs the build, tests and checks for each PR. They must pass.

If CI fails, fix your changes or ask for help.

## PR Feedback

Maintainers and community members review PRs. Community feedback is valued. At least one maintainer reviews every PR before merge.

Be clear and explicit in your feedback. Be patient with people who do not understand your approach at first.
