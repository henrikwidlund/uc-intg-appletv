# Tasks

## 1. One style for the error texts

- [x] 1.1 Change `DEVICE_STOPPED` (`src/device/mod.rs`), `SIRI_CLOSED` and the three texts of `siri_result` (`src/device/actor/siri.rs`); write `Unknown command: <id>` in `not_supported` (`src/entities/mod.rs`); add the style rule to the doc of `ServiceError` (`src/errors.rs`)
- [x] 1.2 Tests: update `device_stopped_error`, `siri_without_audio_is_an_error`, `parse_does_not_support_press_and_hold`, `held_commands_are_not_supported` and `without_press_and_hold_a_held_button_is_a_tap` to the new texts
- [x] 1.3 No remote-sim test: remote-sim reads none of the changed texts

## 2. Records

Phase 2 depends on phase 1: it describes its behavior. No shared files.

- [x] 2.1 Update `docs/ARCHITECTURE.md`
- [x] 2.2 Add the `CHANGELOG.md` entry
- [x] 2.3 Write the `command-execution` and `siri-voice` deltas and run `openspec validate --changes --strict`; the archive merges them into `openspec/specs/`. The requirement "Error codes of the answer" has the same text here and in `no-device-command-answers-ok`, so the archive order of the two changes does not matter
