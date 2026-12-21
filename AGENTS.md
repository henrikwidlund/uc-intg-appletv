# AGENTS.md

Rules for people and AI agents that change this repository. Read [README.md](README.md),
[CONTRIBUTING.md](CONTRIBUTING.md), [docs/workflow.md](docs/workflow.md) and the project context in
[openspec/config.yaml](openspec/config.yaml) first. The durable decisions are in
[docs/adr/](docs/adr/README.md).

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
- A fix for an Apple TV or tvOS case follows
  [ADR 0019](docs/adr/0019-a-fix-for-an-unseen-apple-tv-case-waits-for-device-evidence.md).
