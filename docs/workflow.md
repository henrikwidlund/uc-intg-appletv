# Development workflow — plan first, then implement

This project runs a **spec-driven** workflow on [OpenSpec](https://openspec.dev): no non-trivial
change is implemented before it is written down as a _change_ that agents (and humans) work from,
and the durable decisions made along the way are recorded as
[Architecture Decision Records (ADRs)](adr/README.md). This page shows the flow; the details are in
[openspec/README.md](../openspec/README.md) and the copy of the workflow schema at
`openspec/schemas/spec-driven-with-adr/`. The decision to adopt it is
[ADR 0001](adr/0001-adopt-openspec.md).

## The flow

```mermaid
flowchart TD
    T(["Trigger: GitHub issue, feature request, review finding"]) --> SMALL{"Trivial?"}
    SMALL -->|"Yes: typo, simple fix"| PR["Fix, CHANGELOG entry if users notice it, PR"]
    SMALL -->|"No"| PROP["Propose a change (/openspec-propose)"]
    PROP --> ART["Fill artifacts<br/>proposal → specs → design → adr → tasks"]
    ART --> IMPL["Apply in phases<br/>all CI checks pass"]
    ARCH["Archive after the merge (/openspec-archive-change)<br/>deltas merge into openspec/specs/"]
    IMPL --> ARCH
    ART -. "durable decisions" .-> ADR["Record as ADRs<br/>docs/adr/NNNN"]
    IMPL -. "durable decisions" .-> ADR
```

## What is a change

A **change** under [`openspec/changes/`](../openspec/changes) is the plan for one piece of work:

- `proposal.md` — why, what changes, which capabilities are new or modified, impact, the
  Integration API and Apple TV protocol messages it depends on, new dependencies with their
  licenses.
- `specs/<capability>/spec.md` — the behavior delta (`ADDED` / `MODIFIED` / `REMOVED`
  requirements with WHEN/THEN scenarios) against the living specs in `openspec/specs/`.
- `design.md` — how: Current State Analysis against a named commit, decisions with alternatives,
  the bounds it introduces, a Failure Mode Analysis where the change touches a risky area (the
  connection to the Apple TV and its reconnect, pairing and the stored keys, standby and wake, the
  actor and task lifecycle and shutdown, voice audio streaming, files written to the config or data
  folder), and the verification target.
- `adr.md` — the ADR review manifest: which in-force ADRs were read, which new ADRs were written.
- `tasks.md` — the phased checklist that `/openspec-apply-change` works through, including the
  unit tests, the remote-sim tests and the `CHANGELOG.md` entry.

`openspec/config.yaml` injects the project conventions into every artifact, so an author does not
have to remember them.

A **trivial** fix (a typo, a one-line guard, a doc correction) does not need a change: fix it,
add the `CHANGELOG.md` entry if users notice it, open the PR. If you are not sure, ask: "would a
reviewer want to see the intended behavior written down before reading the diff?" If yes, write a
change.

## The living specs

[`openspec/specs/`](../openspec/specs) describes what the driver _does_, one capability per
folder. You do not hand-edit it, except its `## Purpose` (see the schema); it grows and changes
when a change is archived. A change that alters released behavior carries a `MODIFIED` delta for
the affected capability, which makes the behavior change reviewable next to the code.

## Applying a change

- Complete the artifacts, then **apply** — work the `tasks.md` checklist. Every pull request
  passes the checks of the CI workflow: the Rust version check, the SPDX header check, the release
  notes check, `cargo fmt --all --check`, the comment wrap check, clippy over the feature sets,
  the documentation build, the third-party license list check, the tests on the release targets,
  the remote-sim checks, coverage, `cargo check` with the minimum supported Rust version and
  OpenSpec validate. When a `Cargo.toml`, `Cargo.lock` or `deny.toml` changes, CI also runs
  `cargo audit` and `cargo deny check`. CI and the OpenSpec version workflow check that every
  command names the pinned OpenSpec version (`python3 tools/openspec-version.py`). The commands
  are in [README.md, Development](../README.md#development).
- When the code has to differ from the plan, update **the change's artifacts** in the same PR. Do
  not change the code without a note in the artifacts.
- A change is **archived after its pull request has merged**, not in that pull request: archiving
  merges its spec deltas into `openspec/specs/` and moves the folder to `openspec/changes/archive/`,
  which would claim behavior that has not been merged.
- `CHANGELOG.md` stays the user-facing record of every release; the archived change is the
  engineering record.

## Handing a change to an agent

Point the agent at the change and let it read all of it first:

```text
Implement the OpenSpec change `<slug>`: read proposal.md, design.md, every spec delta, adr.md and
tasks.md under openspec/changes/<slug>/ and the ADRs in docs/adr/ first, then work through tasks.md
in order. Stop and ask if an Open Question or a missing approval blocks a task.
```

## Recording decisions (ADRs)

Durable decisions are recorded as **Architecture Decision Records** in
[docs/adr/](adr/README.md) — one short file per decision (Context / Decision / Consequences).
Write an ADR when someone will need to find a choice later on its own: a technology or pattern the
driver commits to, a boundary between the driver and its libraries, a "we are deliberately _not_
doing X".

| What it is                                              | Where it goes                         |
| ------------------------------------------------------- | ------------------------------------- |
| Behavior a Remote user can observe                      | a spec delta, then `openspec/specs/`  |
| How one change is built, with the alternatives weighed  | the change's `design.md`              |
| A decision that binds future changes                    | a new ADR in `docs/adr/`              |
| A convention every artifact has to follow               | `openspec/config.yaml`                |
| What a user of the driver notices in a release          | `CHANGELOG.md`                        |

In short: a **change** describes _work to build_; an **ADR** records _a decision and its
reasons_. ADRs are **immutable** once accepted — a changed decision is a _new_ ADR whose
`Supersedes:` field names the old one; the schema's `adr` step follows those links to know which
ADRs are in force. When the field names only some parts of the old ADR, the rest of it stays in
force ([docs/adr/README.md](adr/README.md)).

## Tooling

**Reading needs nothing** — it is all Markdown. **Authoring** needs Node 22.20+ and the OpenSpec
CLI (`npx @fission-ai/openspec@2.4.1`). Set `OPENSPEC_TELEMETRY=0` to send no usage statistics.
OpenSpec works with many AI coding tools — Claude Code, Cursor, GitHub Copilot, Codex, Gemini CLI
and others — and without any: `openspec init --tools <tool> --scope project` (run with
`npx @fission-ai/openspec@2.4.1`, as above) installs the skills for the tool you use
(`openspec init --help` lists them): `/openspec-propose`, `/openspec-apply-change`,
`/openspec-archive-change` and the `/openspec` router, which picks the skill for a request in plain
words. The files in `.claude` and `.agents` are ignored; for a tool that writes to another
folder, add that folder to `.git/info/exclude`. See
[openspec/README.md](../openspec/README.md), which also describes the
[validation](../openspec/README.md#validation) a change has to pass and how the
[workflow schema is updated to a new OpenSpec
release](../openspec/README.md#updating-the-workflow-schema-to-a-new-openspec-release): the schema
is a copy, and updating the CLI does not update it.
