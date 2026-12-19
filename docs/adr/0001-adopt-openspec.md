# ADR 0001 — Adopt OpenSpec (`spec-driven-with-adr`) as the spec-driven workflow

|                |                                                        |
| -------------- | ------------------------------------------------------ |
| **Status**     | Accepted                                               |
| **Supersedes** | — (none)                                               |
| **Date**       | 2026-12-19                                             |
| **Deciders**   | uc-intg-appletv maintainers                            |
| **Related**    | [docs/workflow.md](../workflow.md), [openspec/README.md](../../openspec/README.md) |

## Context

This driver is written largely with coding agents. Two things have to stay available after the
work on them ends: what the driver is specified to do, and why it is built the way it is. Without
a fixed place for either, behavior is only described by the code, and the reason for a decision is
lost once its change has merged. Many past reasons were only in pull requests and commit messages.

The UC Rust integration library (`ucr-integration`), which this driver is built on, and remote-ui
already plan their work with OpenSpec and the `spec-driven-with-adr` schema.

## Decision

Adopt **OpenSpec** with the community **`spec-driven-with-adr`** schema, as the library does.

1. **Behavior lives in `openspec/`.** A unit of work is a _change_,
   `openspec/changes/<kebab-slug>/`, with `proposal.md`, `specs/<capability>/spec.md`, `design.md`,
   `adr.md` and `tasks.md`. Once its pull request has merged, the change is archived, which merges
   its requirements into the living specs under `openspec/specs/`.
2. **The schema is a copy in the repository**, `openspec/schemas/spec-driven-with-adr/`, so the
   workflow is pinned and reviewable. One local edit: ADRs are written to `docs/adr/`, where the
   community schema writes `<repo>/adr/`.
3. **The CLI version is pinned**, to 2.4.1 at adoption, the version on the main branch of the
   library (`189acc7`). Every command names it, a workflow checks that, and a new release is
   adopted on purpose as [openspec/README.md](../../openspec/README.md) describes.
4. **Project conventions are in `openspec/config.yaml`**, which the CLI injects into every
   artifact: bounds and failure modes, the verification lines CI runs, device tests with
   remote-sim, ask-first dependencies.
5. **Durable decisions are ADRs** at `docs/adr/NNNN-kebab-title.md`, immutable once accepted. A
   decision is revisited by a new ADR whose `Supersedes` field names the old one.
6. **The history is backfilled.** The behavior that existed at adoption is recorded as archived
   changes dated the adoption day, one per group of capabilities, and the decisions made before
   adoption are recorded as ADRs 0002 and up. Where the reason for a past decision was not written
   down, the ADR says that its reasoning is reconstructed.

Alternatives considered:

- **No written workflow, design notes in pull requests.** Rejected: neither the specified
  behavior nor the reasons for a decision can be found later, and an agent starting a new session
  has nothing to work from.
- **The built-in `spec-driven` schema.** Rejected: it has no ADR step, so durable decisions would
  stay inside individual changes.
- **Adopt without a backfill.** Rejected: the living specs would only cover new work, and the
  reasons for the existing design would stay spread over pull requests and commit messages.

## Consequences

**Positive**

- One place for behavior (`openspec/specs/`), one for open work (`openspec/changes/`), one for
  decisions (`docs/adr/`).
- The same workflow as the library and remote-ui.
- Conventions reach every author, human or agent, through `config.yaml`, and
  `openspec validate --strict` checks the structure in CI.

**Negative / costs**

- Authoring needs Node 22.20 or newer and the OpenSpec CLI. Reading needs nothing.
- Each developer installs the skills for their own coding agent
  (`openspec init --tools <tool>`); they are not tracked.
- The schema copy is re-synced by hand when a new OpenSpec release is adopted.
- Five artifacts are more than a trivial fix needs. A trivial fix needs no change, and a small
  change keeps `design.md` and `adr.md` short.
- Reconstructed reasons in the backfilled ADRs can be wrong; a maintainer who knows better
  supersedes the ADR.
