# OpenSpec

This project plans non-trivial work with [OpenSpec](https://openspec.dev), a small workflow for
spec-driven development with coding agents: agree on _what_ and _why_ before you write code.
Project and docs: <https://openspec.dev> · <https://github.com/Fission-AI/OpenSpec>.

## What lives here

- **`changes/`** — open change proposals, each a folder of artifacts
  (`proposal → specs → design → adr → tasks`). A completed change is archived into
  `changes/archive/`.
- **`specs/`** — the living capability specs of the driver. They are the reference for what the
  driver does. Archiving a change merges its spec deltas into them. In the specs, changes and
  ADRs, "the library" is the UC Rust integration library
  ([`ucr-integration`](https://github.com/unfoldedcircle/integration-rust-sdk)), which the driver
  is built on.
- **`schemas/spec-driven-with-adr/`** — the project's copy of the workflow schema (from
  [intent-driven-dev/openspec-schemas](https://github.com/intent-driven-dev/openspec-schemas)).
  Durable Architecture Decision Records live at [`docs/adr/`](../docs/adr/README.md) (immutable;
  supersede, never edit).
- **`config.yaml`** — project context and per-artifact rules (bounds, failure modes, device tests,
  verification), injected into every artifact so authors (human or agent) share the same
  conventions.

## Working on it

**Reading needs nothing** — it is all Markdown. **Authoring** needs Node 22.20+ and the CLI:

```shell
npx @fission-ai/openspec@2.4.1 new change <slug>      # start a change (or /openspec-propose)
npx @fission-ai/openspec@2.4.1 status --change <slug> # which artifacts are done
OPENSPEC_TELEMETRY=0 npx --yes --ignore-scripts @fission-ai/openspec@2.4.1 validate --changes --strict --no-interactive   # open changes, every check
OPENSPEC_TELEMETRY=0 npx --yes --ignore-scripts @fission-ai/openspec@2.4.1 validate --specs --strict --no-interactive     # living specs
npx @fission-ai/openspec@2.4.1 archive <change>       # on completion (or /openspec-archive-change)
npx @fission-ai/openspec@2.4.1 init --tools <tool> --scope project   # skills (untracked)
```

Set `OPENSPEC_TELEMETRY=0` to send no usage statistics.

New here? Start with [docs/workflow.md](../docs/workflow.md).

## Validation

`--strict` turns warnings into failures. Two of them matter when writing a requirement: its
description (the text between `### Requirement:` and its first scenario) is at most 500 characters,
and every scenario has a WHEN or GIVEN step and a THEN step. CI validates the open changes and the
living specs with `--strict`.

## Updating the workflow schema to a new OpenSpec release

`schemas/spec-driven-with-adr/` is a copy. It comes from the community schema in
[intent-driven-dev/openspec-schemas](https://github.com/intent-driven-dev/openspec-schemas), which
is OpenSpec's built-in `spec-driven` schema plus an `adr` step. The CLI reads the copy, so what
OpenSpec changes in the instructions and templates of its built-in schema never reaches this
project by itself: updating the CLI or regenerating the skills does not change them, because the
skills fetch their instructions from the copy. Only the validation follows the CLI.

The CLI is pinned: every command in this repository names the same version, so a new OpenSpec
release changes nothing until it is adopted on purpose. On every push to `main` or pull request
that touches a Markdown file, `.gitignore`, a file in `tools/` or a workflow, the "OpenSpec
version" workflow checks that all commands name the same version. It also fails once a week while
OpenSpec has a newer release, with the steps to adopt it in its job summary
(`python3 tools/openspec-version.py --latest` runs the same check locally). To adopt a release,
read its release notes, compare the copy with its built-in `spec-driven` schema, and then change
the version:

1. `npx @fission-ai/openspec@<new version> schema which spec-driven` prints where the built-in
   schema of that release is. Compare its `schema.yaml` and `templates/` with the copy. The copy has
   an extra `adr` artifact; its other artifacts follow the built-in ones.
2. Port what this project needs into the matching artifact of the copy. A rule the project wants
   whatever the schema says goes into `config.yaml` (`rules`) instead, where a re-sync cannot
   overwrite it.
3. Check the community schema for changes to the `adr` step as well.
4. Keep the local edit: ADRs live in `docs/adr/`, where the community schema writes `<repo>/adr/`.
   Keep the `LICENSE` file of the copy as well: it holds the license notices of both sources.
5. Change the version in every command: `python3 tools/openspec-version.py --set <new version>`.
   Regenerate your local skills with the new version as well.
6. Check the result with the new version (each command with
   `npx @fission-ai/openspec@<new version>`, as step 1 shows):
   `schema validate spec-driven-with-adr` passes; `instructions <artifact> --change <change>`
   (with no open change, start a scratch change with `new change <slug>` and delete it after)
   shows the expected text and no "could not parse" warning for `config.yaml` (a `config.yaml` the
   CLI cannot parse is ignored with nothing but that warning); `validate --changes --strict` and
   `validate --specs --strict` pass.
7. Update the version in the last paragraph of this section.

The copy currently matches the built-in `spec-driven` schema of OpenSpec 2.4.1 (unchanged since
2.3.0), plus the `adr` step and the ADR paragraphs of the proposal, design and tasks steps.
