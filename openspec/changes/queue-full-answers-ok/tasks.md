# Tasks

## 1. Answer OK for a full queue

- [x] 1.1 Add `ServiceError::TooManyWaiting` in `src/errors.rs`, answered OK by `answers_ok`; return it from `HoldBook::admit` (`src/device/actor/holds.rs`); log the warning in `queue_command` (`src/device/actor/run.rs`) and log the handler line at debug (`src/driver/handlers.rs`); map `TooManyWaiting` in `start_error` (`src/driver/voice.rs`); update the doc of `MAX_WAITING_CMDS` (`src/device/actor/mod.rs`); export `MAX_WAITING` for driver tests (`src/device/actor/tests.rs`, `src/device/mod.rs`)
- [x] 1.2 Tests: add `a_command_for_a_full_queue_is_answered_ok` (`src/driver/handlers.rs`), which fails without the change; update `an_error_to_send_again_is_answered_ok`, `command_is_refused_when_the_queue_is_full`, `seek_end_waits_beyond_a_full_queue` and `admit_refuses_at_the_limit_only`
- [x] 1.3 No remote-sim test: the queue fills only during a connect, which the unit tests drive; remote-sim has no check of the 503 or its text

## 2. Records

Phase 2 depends on phase 1: it describes its behavior. No shared files.

- [x] 2.1 Update `docs/ARCHITECTURE.md` and write ADR `docs/adr/0024-a-full-command-queue-answers-ok.md` (supersedes the 503 of item 3 of ADR 0011)
- [x] 2.2 Add the `CHANGELOG.md` entry
- [x] 2.3 Write the `command-execution` and `press-and-hold` deltas and run `openspec validate --changes --strict`; the archive merges them into `openspec/specs/`
