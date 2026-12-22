# Handover: press-and-hold for the media player (2026-12-22)

## Goal

Implement the OpenSpec change `media-player-press-and-hold`. With `UC_PRESS_AND_HOLD` on, the
media player entity has the feature `press_and_hold`, and a held media player command acts as the
same held command of the remote entity. The plan is written and committed. No code is written yet.

## State

- Branch `main`, 2 commits ahead of `origin/main`, not pushed, working tree clean:
  - `805e4a6` Update SDK to a71ff9a
  - `22d0bf1` Plan press-and-hold for the media player
- Pins: `uc_api` v0.27.0, SDK (`ucr-integration`) `a71ff9a`, ratv `2720a0a`.
- The plan had three full review rounds. `openspec validate --changes --strict` passes.

## Read first

- `openspec/changes/media-player-press-and-hold/`: `proposal.md`, `design.md`, `adr.md`,
  `tasks.md` and the three spec deltas under `specs/`.
- `docs/adr/0030-press-and-hold-of-the-media-player-uses-the-same-switch.md` and
  `docs/adr/0012-press-and-hold-is-off-by-default.md`.
- `AGENTS.md` and `docs/workflow.md`.

## Decisions of the maintainer

- One switch, `UC_PRESS_AND_HOLD`, for the remote entity and the media player (ADR 0030). No
  switch of its own, and not always on.
- Plan now, implement after. The implementation is the next step.
- Device runs come last, and only after the maintainer says so for that run.

## Facts that the plan depends on

Checked against the driver source and the library at `a71ff9a`:

- The hold path of the device actor does not depend on the entity. `hold_command`
  (`src/device/actor/run.rs`) uses only the name and the `PressAndHold` of a `HoldCommand`. The
  media player handler can send the same `HoldCommand` as the remote handler.
- The library gives the handler `MediaPlayerCommand::Hold { command, .. }` and one
  `Release { command, reason, .. }`. The variants are `#[non_exhaustive]`: match them with `..`.
- The library holds only a simple command or a command without parameters, not `on`, `off` and
  `toggle`, and only when `press: true` is the only parameter of the request.
- The library answers a media player `stop_send` that matches no hold with OK. The handler gets
  nothing, so the media player sends no `PressAndHold::Stop`.
- Without the feature, a command with `press: true` is a normal command, and the library answers
  `stop_send` with 501.
- `with_press_and_hold()` adds the feature at the end of the list. Call it after `with_features`.
- A release follows also after a refused hold. The actor takes a release without a hold.
- `media_player::parse` gives a `&'static str` name for a held command, also for a simple command.
- A held media player command runs as a run of the remote entity in the actor. A held
  `PLAY_PAUSE_HOLD` is therefore ended early by the next command. This is accepted (see
  `design.md`, Risks).

## Next steps

1. Work through `tasks.md` in order: phase 1 (code and unit tests), phase 2 (remote-sim check
   `hold_media_player`, then the device run after the maintainer agrees), phase 3 (records).
2. Re-verify each `file:line` reference of `design.md` against the source before using it.
3. Run the checks once per round, after the edits. Then full review rounds with a fresh review
   agent until a round finds nothing new.
4. Do not archive the change in the same commit as the implementation.

## Open points, not part of the change

- `cargo audit` is not installed on this machine. It was not run for the SDK update.
  `cargo deny check` passed, and CI runs `cargo audit`.
- unfoldedcircle/remote-ui#127 (tap before the hold) is closed since 2026-12-21. Firmware 2.15.0
  does not have the fix. Whether a Remote sends holds and the tap for a media player is not
  checked on a Remote yet. A change of the default needs a new ADR.
- The Purpose of `openspec/specs/press-and-hold/spec.md` names only the remote entity. Update it
  at the archive (`tasks.md`, Workflow follow-up).
