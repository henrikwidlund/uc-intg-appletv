# AGENTS.md

Rules for people and AI agents that change this repository, the Apple TV integration driver for
the Unfolded Circle Remote Two/3. `CLAUDE.md` links to this file; edit `AGENTS.md` only.
Read [README.md](README.md), [CONTRIBUTING.md](CONTRIBUTING.md),
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md), [docs/workflow.md](docs/workflow.md) and the project
context in [openspec/config.yaml](openspec/config.yaml) first. The durable decisions are in
[docs/adr/](docs/adr/README.md).

## Rules & Boundaries

### Working with the user

- Do only what was asked; questions get answers, not edits. Be brief. Say so when you think the
  user is wrong.
- Commit, push or open a pull request only when asked.
- Run the checks of a piece of work in the checkout that holds it.
- Flag real risks. When the user has decided, follow the decision.
- Report results as they are, including failed or skipped checks.

### Always

- Keep changes small, focused, and traceable to a single feature, bug, or explicit request.
- Match the style of the file you change.
- Keep performance high and allocations low. A change on a hot path keeps its allocation tests
  passing (the tests with `alloc_` in their name).
- Use `ucr-integration` and `ratv` first
  ([ADR 0002](docs/adr/0002-the-driver-builds-on-the-uc-rust-integration-library.md),
  [ADR 0004](docs/adr/0004-ratv-stays-a-generic-apple-tv-library.md)); a change that belongs in a
  library is reported, not built in the driver, unless the user asks for a workaround in the
  driver.
- Run the check commands in [README.md](README.md#development) (not its install lines) before you
  say that code work is ready.
- Add a line under `## [Unreleased]` in `CHANGELOG.md` for a change that users notice: one short
  line, in words that users of the Remote understand.
- Follow
  [ADR 0019](docs/adr/0019-a-fix-for-an-unseen-apple-tv-case-waits-for-device-evidence.md) for a
  fix for an Apple TV or tvOS case.
- Write code, comments and docs in short, simple American English. Comments describe the code as
  it is; they never refer to chats or to earlier versions of the code.
- Test what the driver decides. Do not test again what `ucr-integration` or `ratv` do; their own
  tests cover it.

### Ask First

- New crates and dependencies. Name the license.
- Large refactors or changes that touch many modules.
- Breaking changes for users (`config.json`, backups, entity ids, simple command names). Describe
  them in the pull request and explain why they are needed
  ([CONTRIBUTING.md](CONTRIBUTING.md#breaking-changes)).
- Any run against a real Apple TV or a real Remote (`tools/remote-sim`, `tools/manual_test.sh`).
  A run changes the power and the playback of the Apple TV, and each pairing command adds a paired
  device on it.

### Never

- Introduce dependencies with licenses that `deny.toml` does not allow.
- Run a step that can lock the Apple TV without its opt-in option
  ([`--siri-hold`](tools/remote-sim/README.md#siri-checks)).
- Put IP addresses, device names or other details of a test setup into tracked files.
- Enable the `sensitive-logs` feature in a build that is released (release archive, Docker image),
  or share a log made with it.
- Edit an accepted ADR; supersede it with a new one instead.
- Put a link to a session of a coding agent, or the id of one, into a commit message, a pull
  request or a comment.

---

## Tests and test tools

- Treat `tools/remote-sim`, `tools/manual_test.sh` and other test scripts and probes as test tools,
  not production code: they get no edge-case hardening and no review rounds of their own. A review
  of a change to them checks that they still test the driver behavior and that their device safety
  guards still hold, for example that a step that can lock the Apple TV runs only with its opt-in
  option (`--siri-hold` in tools/remote-sim/README.md). Tests and fake devices are reviewed like
  driver code.
- A new or changed device test script sends each action itself when a command can do it, and logs
  each command with its time. A person acts only where no command can do it, and only on a cue from
  the script, because a person cannot time an action to the second.

---

## Specification workflow

Non-trivial work is planned as an **OpenSpec change** under
[`openspec/changes/<slug>/`](openspec/README.md) before it is implemented. Read
[docs/workflow.md](docs/workflow.md) before creating one.

- **Implementing a change:** read its `proposal.md`, `design.md`, `specs/**/spec.md`, `adr.md` and
  `tasks.md` in full first, and the ADRs in [docs/adr/](docs/adr/README.md). Work through `tasks.md`
  in order and do not exceed its scope. Re-verify every `file:line` reference in `design.md`
  against the current source.
- **Blocked?** If an Open Question in `design.md` blocks you, or an approval a task needs is
  missing, stop and report it. When the code must differ from the artifacts, change the artifacts
  in the same pull request; do not only change the code.
- **Do not archive a change in its implementation pull request.** Archiving happens after the
  merge to `main`: it merges the requirements into the living specs under `openspec/specs/`.
- **Durable decisions** become new, immutable ADRs in [docs/adr/](docs/adr/README.md). Anything
  narrower belongs in the change's `design.md`.
- **Authoring needs Node 22.20+** and the pinned CLI (`npx @fission-ai/openspec@2.4.1`). The skills
  for a coding agent are installed per developer
  (`npx @fission-ai/openspec@2.4.1 init --tools <tool> --scope project`) and are not tracked.

`openspec/config.yaml` holds the project's conventions and the CLI injects them into every
artifact.

---

## General Engineering Rules

### Think Before Coding

- State your assumptions. If uncertain, ask.
- If there are several readings of a request, present them; do not pick one silently.
- If a simpler approach exists, say so and propose it.

### Simplicity First

- No features beyond what was requested.
- No abstractions for single-use code.
- No options or configuration that were not requested.

### Surgical Changes

- Touch only what the request needs. Do not change nearby code, comments, or formatting.
- Do not refactor code that works.
- Never remove a comment unless what it says is resolved.
- Remove imports, variables, or functions that **your** changes made unused. Mention other unused
  code in the pull request; do not delete it unless asked.
