# Tasks

Phases 2 and 3 need phase 1. Verify each task of phase 1 with its unit tests (default features).

## 1. Media player entity and handler

- [x] 1.1 In `src/entities/media_player.rs`, give `entity` the `press_and_hold` flag and call `with_press_and_hold()` with it, after `with_features`. Update its callers: `src/driver/manager.rs` (add and redefine, with `self.ctx.press_and_hold`) and the tests in `src/driver/handlers.rs`, `src/driver/link.rs` and `src/entities/mod.rs`
- [x] 1.2 Tests for 1.1: in `src/entities/media_player.rs`, the feature follows the switch and is the last feature, after `unmute`; in `src/driver/manager.rs`, a new name keeps the feature of the media player
- [x] 1.3 In `src/entities/media_player.rs`, add a function that maps `Hold` and `Release` to `PressAndHold`, with `parse` for the held command
- [x] 1.4 Tests for 1.3, in `src/entities/media_player.rs`: a held key, seek, volume, `SKIP_FORWARD` and `next` map to their action; a held unknown simple command gives 501; a held command without an Apple TV command is a `Refusal::NoCommand`. Keep a test that plain `parse` refuses `Hold` and `Release` (`held_commands_are_not_supported`)
- [x] 1.5 In `src/driver/handlers.rs`, give `MediaPlayerHandler` the flag and send a `HoldCommand` for a hold and a release
- [x] 1.6 Tests for 1.5, with the flag: a hold and its release of the media player reach the actor as `HoldCommand`; a refused hold (unknown simple command, `info`) is not sent and its release is; `stop_send` with nothing held gives 200 and the actor gets nothing; a hold of the media player while a key of the remote entity is held gives the release before the hold; `on` with `press: true`, and `cursor_up` with `press: true` and one more parameter, reach the actor as normal commands
- [x] 1.7 Tests for 1.5, without the flag: a media player command with `press: true` is a tap (200), and `stop_send` gives 501 and does not reach the actor
- [x] 1.8 In `src/main.rs`, change the info line to `Press-and-hold is on (UC_PRESS_AND_HOLD)`. Verify: read the line in the log of a start with `UC_PRESS_AND_HOLD=1`
- [x] 1.9 Update the comments that name only the remote entity: `ENV_PRESS_AND_HOLD` and `Settings::press_and_hold` (`src/configuration.rs`), `HoldCommand` and `DeviceContext::press_and_hold` (`src/device/mod.rs`), `PressAndHold` (`src/entities/remote.rs`), `hold_command` (`src/device/actor/run.rs`), `src/device/actor/holds.rs`, `add_entities` and `redefine` (`src/driver/manager.rs`), `parse` (`src/entities/media_player.rs`). Verify: `tools/fmt-comments.sh --check`

## 2. Device test

- [x] 2.1 `tools/remote-sim`: a check `hold_media_player` that holds a key, a seek and a volume command over the media player. It needs `UC_PRESS_AND_HOLD=1` and runs only with `--only hold_media_player`. The script sends each action and logs it with its time. Update `tools/remote-sim/README.md`. Verify: the remote-sim checks of `README.md`, Development
- [x] 2.2 Ask the maintainer, then run the check of 2.1 against the Apple TV and note the result in this file. Result (2026-12-22, run by the maintainer): `hold_media_player` passed: one key down for Down, one run each for volume up, volume down and fast forward, the Apple TV played after the release, and the driver log had no warnings and no errors

## 3. Records

- [x] 3.1 Update `README.md`: the row of `UC_PRESS_AND_HOLD` in the table of variables and its paragraph (both entities; with a tap of the firmware before the hold, a held command that runs once can run twice)
- [x] 3.2 Update `docs/ARCHITECTURE.md`: the `stop_send` and press-and-hold points
- [x] 3.3 Add the `CHANGELOG.md` entry
- [x] 3.4 Run the checks of `README.md`, Development, and `openspec validate --changes --strict`

## Workflow follow-up

- At the archive, update the Purpose of `openspec/specs/press-and-hold/spec.md`: it names only the remote entity.
