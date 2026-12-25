# Tasks

Rules for all phases: run no cargo command while code is still edited. Make no new target folder.
The phases run in order, on one branch: phase 2 needs the pin of phase 1.

## 1. Pin bump

- [x] 1.1 Move the three pins in `Cargo.toml` to `ae9b67e8fe99f33c9e1b75fa040443bad1f8527d` with `cargo update -p ucr-integration -p ucr-integration-testing`; only the two library entries of `Cargo.lock` change; `tools/remote-sim` does not use the library
- [x] 1.2 `cargo check --locked --all-targets`: no compile break
- [x] 1.3 Update the texts that the pin made wrong: `README.md` and the doc comment of `TestDriver::start_with` (`src/test_support.rs`) for an invalid `UC_SETUP_TIMEOUT` (#243), and for `UC_INTEGRATION_WEBSOCKET_TOKEN` (#247): a row in the env table of `README.md` and a line in that doc comment
- [x] 1.4 Run `tools/third-party-licenses.sh --check`, `cargo audit` and `cargo deny check`, because the lock file changed

## 2. Pairing error and standby release

Phase 2 depends on phase 1.

- [x] 2.1 In `src/driver/link.rs`, map `DeviceStatus::AuthError` to `DeviceConnection::Unauthorized`; update the doc of `connection` and the table in `docs/ARCHITECTURE.md`
- [x] 2.2 Test `a_pairing_error_answers_device_unauthorized` in `src/driver/manager.rs`: a command that the actor refuses after a pairing error gets 503 with `DEVICE_UNAUTHORIZED` (fails without 2.1); test `a_given_up_device_answers_device_unreachable`: a command for a given-up device gets 503 with `DEVICE_UNREACHABLE`
- [x] 2.3 In `src/driver/link.rs`, wait with `Wanted::released()` after a `Connect` of the link, before the wake branch in the select; a `Connect` from a link without an open `Connect` takes the releases so far as seen; update the module docs and `docs/ARCHITECTURE.md`
- [x] 2.4 Tests in `src/driver/link.rs`: `a_quick_standby_disconnects_and_connects` (`enter_standby` and `exit_standby` at once give `Disconnect`, then `Connect`; fails with `wait_for(false)`), `a_standby_before_the_connect_does_not_disconnect` (fails without the step in `wake` that takes the releases as seen) and `a_wake_without_a_connect_takes_the_releases_as_seen` (fails when that step runs only at the start of the link) and `a_release_sends_the_connect_of_its_wake_at_once` (fails when `release` does not send the `Connect` of a wake that came with it)
- [x] 2.4a In `src/device/actor/`, a second count `closes` for Siri: `disconnect` and `reconnect_for_config` raise it, and `no_start_after_wait` reads it; commands and the wait of a `Disconnect` keep `disconnects`. Tests in `src/device/actor/siri.rs`: `waiting_voice_start_goes_on_when_a_connect_keeps_the_connection` (fails when Siri reads `disconnects`) and `waiting_voice_start_ends_when_a_disconnect_closes_the_connection` (fails without the count in `disconnect`)
- [x] 2.5 In `tools/remote-sim`, the step `wrong_creds` checks `DEVICE_UNAUTHORIZED` in the 503 answer, and the new steps `suspended_wake` and `siri_suspended` stop the driver with SIGSTOP, like a Remote in standby, while they send standby, wake and a `send_cmd` with `repeat` or a `voice_start`
- [x] 2.6 Add the `CHANGELOG.md` entry for #243; the pairing error and the standby release show nothing new on the Remote
- [x] 2.7 Write the `command-execution`, `remote-presence` and `siri-voice` deltas and run `openspec validate --changes --strict`; the archive merges them into `openspec/specs/`

## 3. Checks and device checks

Phase 3 depends on phase 2.

- [x] 3.1 Run the full check set of README.md, Development, once
- [x] 3.2 remote-sim `--only wrong_creds`: the answer to a command has `DEVICE_UNAUTHORIZED`, and the device connects again after the PIN (needs the maintainer's approval). Passed on 2026-12-25: rejected once, no new connect in 20 s, 503, paired again with the same 26 entities
- [x] 3.3 remote-sim `--only quick_wake,suspended_wake`: both pass; the `send_cmd` with `repeat` that comes with the wake is not cut (needs the maintainer's approval). Run on 2026-12-25: `quick_wake` passed. `suspended_wake` failed on the accepted case of design.md: the link logged the release, the actor kept the connection (`connect asked: reading the state again`), then `send_cmd not sent: stopped`. The command reached the actor before the `Disconnect` of the release, which stopped it while it waited. The fix is its own change. Rerun after release-with-wake-keeps-commands, task 3.5. Rerun on 2026-12-25 with 1061ebf: both passed; `suspended_wake` found the standby with its end, kept the connection and ran the repeat of the wake.
- [x] 3.4 remote-sim `--only siri_suspended`: the session goes on to the end, and the log has no `Siri session <id> not started: connection closed` (needs the maintainer's approval). Passed on 2026-12-25: connection kept, ready after 12 ms, Siri answered
- [ ] 3.5 Real Remote, in the run of task 7.6 of the change `ratv-siri-asleep-and-endpoint`: a voice button press that wakes the Remote after a standby of more than one minute starts Siri, with no `Siri session <id> not started: connection closed` in the log; a held button that wakes the Remote keeps its repeat (needs the maintainer's approval)
