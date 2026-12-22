# Tasks

## 1. Longest reconnect wait of 5 s

- [x] 1.1 In `src/device/actor/reconnect.rs`, add `RECONNECT_MAX_DELAY` (5 s) and `retry_policy`, and use it in `reconnect_wait` and in `all_protocols_closed` (`src/device/actor/connect.rs`); verify with `reconnect_waits_follow_the_retry_policy` and the proptests in `reconnect.rs`, and the loss tests in `connect.rs`
- [x] 1.2 No remote-sim test: the unit tests check the waits

## 2. Records

- [x] 2.1 Update `README.md`, `docs/ARCHITECTURE.md`, new ADR 0018 (supersedes ADR 0005 for the longest wait) and the manual test step "Apple TV restart and reconnect" in `tools/manual_test.sh`
- [x] 2.2 Add the `CHANGELOG.md` entry
- [x] 2.3 Write the `device-connection` delta and run `openspec validate --changes --strict`; the archive merges it into `openspec/specs/`
