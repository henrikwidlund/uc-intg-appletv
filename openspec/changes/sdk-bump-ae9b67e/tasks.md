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
- [x] 2.5 No remote-sim test: the sim cannot suspend the driver; the device check is task 3.2
- [x] 2.6 Add the `CHANGELOG.md` entry for #243; the pairing error and the standby release show nothing new on the Remote
- [x] 2.7 Write the `command-execution`, `remote-presence` and `siri-voice` deltas and run `openspec validate --changes --strict`; the archive merges them into `openspec/specs/`

## 3. Checks and device checks

Phase 3 depends on phase 2.

- [ ] 3.1 Run the full check set of README.md, Development, once
- [ ] 3.2 Real Remote, with a configured Apple TV whose pairing was removed on the Apple TV: the entities show as unavailable, and a button press gives the same error on the Remote as before; the driver log of the answer (with `UC_API_MSG_TRACING=out`) has `DEVICE_UNAUTHORIZED` (needs the maintainer's approval)
- [ ] 3.3 Real Remote, a quick standby: press the power button of the Remote to put it in standby and wake it at once, also after a longer standby in which the driver is suspended; the driver log has `not used by an awake Remote, disconnecting` for each standby, and then the debug line `connect asked: reading the state again` while the connection stays; a button press that wakes the Remote works; a held button that wakes the Remote keeps its repeat (needs the maintainer's approval)
- [ ] 3.4 Run task 7.6 of the change `ratv-siri-asleep-and-endpoint` on this driver: a voice button press that wakes the Remote after a long standby, in which the driver is suspended, starts Siri; the log has no `Siri session <id> not started: connection closed` (needs the maintainer's approval)
