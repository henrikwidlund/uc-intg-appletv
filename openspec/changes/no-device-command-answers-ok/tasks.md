# Tasks

## 1. Answer OK for a command without an Apple TV command

- [x] 1.1 Add `Refusal` and `no_command` in `src/entities/mod.rs` and use `Refusal` in `Parsed`; return `NoCommand` from `parse` and `named` (`src/entities/media_player.rs`), in `named` also for the name `stop_send`, from `send_cmd` names (`src/entities/remote.rs`) and from `parse` of `src/entities/select.rs`; answer it OK and log it at debug level in `send_parsed` (`src/driver/handlers.rs`)
- [x] 1.2 Tests: add `a_command_without_an_apple_tv_command_is_answered_ok` (`src/driver/handlers.rs`), which fails without the change, `commands_without_an_apple_tv_command` (`src/entities/media_player.rs`) and `names_without_an_apple_tv_command` (`src/entities/remote.rs`); add `only_the_listed_commands_have_no_apple_tv_command`; cover the name `stop_send` in `named_commands`, `names_without_an_apple_tv_command` and the handler test; update `invalid_commands`, `named_commands` and `hold_of_an_unknown_command_fails_as_its_tap`
- [x] 1.3 No remote-sim test: the command sends nothing to the Apple TV; remote-sim checks 501 only for answers that stay 501

## 2. Records

Phase 2 depends on phase 1: it describes its behavior. No shared files.

- [x] 2.1 Update `docs/ARCHITECTURE.md` and write ADR `docs/adr/0028-a-command-without-an-apple-tv-command-answers-ok.md` (supersedes the 501 for these commands in ADR 0011 and ADR 0024)
- [x] 2.2 Add the `CHANGELOG.md` entry
- [x] 2.3 Write the `command-execution`, `media-player` and `remote-entity` deltas and run `openspec validate --changes --strict`; the archive merges them into `openspec/specs/`. The requirement "Error codes of the answer" has the same text here and in `error-text-style`, so the archive order of the two changes does not matter
