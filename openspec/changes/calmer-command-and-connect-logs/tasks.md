# Tasks

## 1. Log levels

- [x] 1.1 Add `failure_level` in `src/device/actor/run.rs` and use it in `start_run`, `log_failure` and `send_again`; update the comments and docs that name the level
- [x] 1.2 Log `network not ready` at debug in `network_retry` (`src/device/actor/connect.rs`)
- [x] 1.3 Tests: add `not_connected_is_logged_at_info` (`src/device/actor/run.rs`)
- [x] 1.4 No remote-sim test: the sim checks the texts, which stay; `CONNECT_FAILED` still finds `] connect failed: `

## 2. Records

Phase 2 depends on phase 1: it describes its behavior. No shared files.

- [x] 2.1 Add the `CHANGELOG.md` entry
- [x] 2.2 Write the `command-execution` and `device-connection` deltas and run `openspec validate --changes --strict`; the archive merges them into `openspec/specs/`
