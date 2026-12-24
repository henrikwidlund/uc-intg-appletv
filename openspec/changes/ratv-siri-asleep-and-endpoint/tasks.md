# Tasks

Rules for all phases: run no cargo command while code is still edited. When the edits of a phase
are done, run only the checks for what the phase changed, once: clippy, and the touched tests in
one `cargo test` call per crate, with several filters. The full check set runs once, in phase 6.
Make no new target folder: use the ones that exist. Phases 2, 3 and 4 all change
`src/device/actor/siri.rs`: do them in this order, on one branch. Phase 4 waits for the answer to
Open Question 2 of design.md; phases 1, 2 and 3 do not.

## 1. Pin bump and build

- [x] 1.1 Check that `Cargo.toml` (ratv and ratv-hap) and `tools/remote-sim/Cargo.toml` (ratv) name `a99f1fcde743fcee047cebd23150b1b759650715` and that both lock files have the same commit; verify with `git diff` and `cargo metadata --locked` in both folders
- [x] 1.2 Build the driver and tools/remote-sim with the new pin (`cargo check --locked --all-targets` in both folders); no compile break is expected (design.md, Context); fix a break here and add it to design.md
- [ ] 1.3 Run `tools/third-party-licenses.sh --check`, `cargo audit` and `cargo deny check` for the driver and for tools/remote-sim, because the lock files changed

## 2. Start error mapping and the sim flag

Phase 2 depends on phase 1.

- [x] 2.1 In `src/device/actor/siri.rs`, let `relay_audio` return `Result<SiriRun, ratv::Error>`: an error of `push_pcm` or `finish` with no chunk sent goes through `start_result`; with a chunk sent it stays an error (design.md D3); a push error still drops Siri without `finish` (D4); no device showed a failed start, so the commit message of this fix says that no test device showed the case (ADR 0019)
- [x] 2.2 Update the texts that the bump made wrong to the code as it is: the doc of `relay_audio`, `SiriRun::StartClosed` and `SIRI_CLOSED`, the comment at the `siri.ended()` check (`:339`, a Menu key press ends the session), and in the tests the doc of `FakeSiri::ends_after` (`:762`), the doc of `relay_audio_ends_siri_once` (`:820`) and its message "ended by the Apple TV" (`:833`), and the docs of `SiriFlags::let_go` (`:72-73`) and `SiriDrop::Done` (`:140-143`) where they are wrong after 2.1
- [x] 2.3 Tests in `src/device/actor/siri.rs`, with `FakeSiri` extended by an error for the n-th `push_pcm` and an error for `finish`: `relay_audio_close_before_the_first_chunk_is_a_start_close` (close in the first push, close in `finish` without audio: `SIRI_CLOSED`, fails without 2.1), `relay_audio_close_after_a_chunk_is_unexpected`, `relay_audio_start_error_without_close_is_unexpected` (`NoAnswer`, `SendTimeout`), and that `finish` is not called after a push error; `relay_audio_ends_siri_once` and `siri_start_close_is_unavailable` still pass
- [x] 2.4 In `tools/remote-sim/src/oracle.rs`, `ask_siri` returns `(error, sent > 0)` for an error of `push_pcm` and of `finish`; update its doc and the note of `siri_direct` in `tools/remote-sim/src/checks.rs` (fewer samples than given mean a Menu key press); no test covers the flag, so the review checks it; verify that the tool builds with `cargo clippy --locked --all-targets` and `cargo test --locked` in tools/remote-sim

## 3. End of listening

Phase 3 depends on phase 2 (`relay_audio`). It uses no code of phase 4.

- [x] 3.1 Add the `Notify` `SiriFlags::endpoint` and the actor method `siri_endpoint`, which logs `[<name>] Siri endpoint from the Apple TV` at debug and notifies `endpoint` of each session in `siri_running`; in `src/device/actor/mod.rs`, `companion_event` gets an arm for `Event::SiriEndpoint` that calls it; the generation check at the top of `companion_event` is existing code and stays as it is
- [x] 3.2 In `relay_audio`, wait on `endpoint` after `let_go` and before the audio: ignore it with no chunk sent, else stop the audio and call `finish`; only a Companion Siri waits on it, through a new method of `SiriAudio` (design.md D5)
- [x] 3.3 Tests in `src/device/actor/siri.rs` with `FakeSiri`: a signal before the first chunk is ignored and both chunks are sent; a signal after the first chunk ends with one `finish`, `Sent(1)` and the second chunk not sent (fails without 3.2); a signal while the queue is empty ends the wait before `SIRI_AUDIO_TIMEOUT` (paused time); a signal for an MRP session changes nothing; an actor test that puts two `SiriFlags` into `siri_running`, calls `siri_endpoint` and finds `endpoint.notified()` of both ready at once (fails without 3.1; the arm of `companion_event` needs an open Companion handle, which the tests do not have; the review checks the one-line arm)
- [x] 3.4 Check the allocations: `relay_audio` gets no allocation per chunk (review of the diff), and every `alloc_` test still passes with its limits unchanged
- [x] 3.5 In `tools/remote-sim/src/checks.rs`, `siri_second_start` keeps the count of the audio that it sent in the second session and adds to its note what `siri_session` writes: `all <ms> ms of audio sent`, or `Siri ended the session after <ms> ms of <ms> ms of audio` (design.md D6); the check still passes in both cases; verify that the tool builds with `cargo clippy --locked --all-targets` and `cargo test --locked` in tools/remote-sim

## 4. Siri on a sleeping Apple TV

Phase 4 depends on phase 2 (`SiriRun`). It comes after phase 3 because both change the same
file. It starts only after the maintainer has answered Open Question 2 of design.md.

- [ ] 4.1 Add `SIRI_WAKE_WAIT` (15 s), the text `SIRI_NOT_AWAKE`, `SiriRun::NotAwake(ratv::Error)` and the `Notify` `SiriFlags::power`; `siri_result` maps `NotAwake` to `SERVICE_UNAVAILABLE` with `SIRI_NOT_AWAKE` and the warning `[<name>] Siri failed: <error>`
- [ ] 4.2 Add the trait `SiriDevice` (start Siri, `turn_on`, the last power state, whether Companion is open) with its implementation for the `AppleTv` handle and the Siri mode, and the function `start_awake` as design.md D2 says: the flag check before the wake, one wait around `turn_on` and the awake loop that also ends at a let go and at the deadline, awake only for `AttentionState::is_on`, the end when Companion is not open, one second start, and the two info lines; the session future calls it in place of `start_siri` and sends `Ready` only for a returned Siri (no test reaches the session future without a device, so the review checks these lines); update the docs of `SiriFlags::let_go` (`:72-73`) and `SiriDrop::Done` (`:140-143`) so that they cover the wake wait
- [ ] 4.3 Add the actor method `siri_power_changed`, which notifies `power` of each session in `siri_running`; call it from `set_attention` (`src/device/actor/playing.rs`) and from `protocol_lost` (`src/device/actor/connect.rs`) for a lost Companion
- [ ] 4.4 Tests of `start_awake` in `src/device/actor/siri.rs`, with a fake `SiriDevice` and paused time: a first start that works returns its Siri with no `turn_on`; a first start that fails with a close returns `StartClosed`, and one that fails with another error returns that error, both with no `turn_on`; a second start that fails with a close returns `StartClosed`, and one that fails with another error returns that error; after `SiriAsleep`, the awake state after a notification gives a second start and its Siri (fails without 4.2); a state that is already awake after `turn_on` needs no notification; `Unknown` does not end the wait; the deadline returns `NotAwake(SiriAsleep)` at `SIRI_WAKE_WAIT`, also while `turn_on` still runs; a second `SiriAsleep` returns `NotAwake` and the fake counts two starts and one `turn_on`; a `turn_on` error that is a close returns `StartClosed`, another one `NotAwake` with that error, and another one while Companion is not open `StartClosed` (D2 step 6); Companion not open after a notification returns `StartClosed`; a let go with `Aborted`, `Replaced` and a changed disconnect count returns `NotStarted` with that reason, also while `turn_on` runs, and a let go with `Done` returns `StartClosed`; a disconnect count that changed with no let go, seen at the check after the awake state, returns `NotStarted` and the fake counts one start (D2 step 4); a flag set during the first start gives no `turn_on`
- [ ] 4.5 Tests: `siri_result` gives `SERVICE_UNAVAILABLE` and `SIRI_NOT_AWAKE` for `NotAwake` (fails without 4.1); an actor test that puts two `SiriFlags` into `siri_running`, calls `siri_power_changed` and finds `power.notified()` of both ready at once; an actor test that `set_attention` makes `power.notified()` of a session in `siri_running` ready (fails without 4.3) (as the test at `src/device/actor/run.rs:3179` calls it); the call in `protocol_lost` needs a handle with an open protocol, which the tests do not have, so the review checks it
- [ ] 4.6 Add the check `siri_asleep` to tools/remote-sim (design.md D6), also in the step list in `tools/remote-sim/src/main.rs`: it sends each action itself and logs each command with its time; it fails when the driver log has no line `Apple TV is asleep, waking it`; it skips with `--no-power`; describe it in `tools/remote-sim/README.md` (Checks, Questions on the terminal); verify that the tool builds with `cargo clippy --locked --all-targets` and `cargo test --locked` in tools/remote-sim
- [ ] 4.7 Add one step to `tools/manual_test.sh` for the real Remote, with two tries in its text: (1) the voice button on a sleeping Apple TV while the Remote is in standby, with a question; (2) the same start, and the button let go during the wake; the step says how to get the Apple TV asleep before each try (the power button of the Remote or Apple's remote, then a wait until the TV is dark and the Remote sleeps) and what to watch for in each try (task 7.6); verify with `bash -n tools/manual_test.sh`

## 5. Records

Phase 5 depends on phases 2 to 4: it describes their behavior.

- [ ] 5.1 Update `docs/ARCHITECTURE.md`, section "Siri voice": the wake of a sleeping Apple TV with `SIRI_WAKE_WAIT`, the end at the signal of the Apple TV, an error before the first chunk, and `ready` without the answer to the start
- [ ] 5.2 `README.md`: check the Siri texts (features, "Siri does nothing"); change a text only if it is wrong after this change
- [ ] 5.3 `tools/remote-sim/README.md`, section "Siri checks": say what `--siri-hold` shows with this change (the driver ends Siri when the Apple TV stops listening); the option stays the only way to send the long silence
- [ ] 5.4 Add the `CHANGELOG.md` entry under `## [Unreleased]`, `### Changed`: "The voice button wakes a sleeping Apple TV and then starts Siri."
- [ ] 5.5 Run `OPENSPEC_TELEMETRY=0 npx --yes --ignore-scripts @fission-ai/openspec@2.4.1 validate --changes --strict --no-interactive`; it passes

## 6. Full check set

Phase 6 runs once, after a full review of phases 1 to 5 finds nothing new.

- [ ] 6.1 Driver: the checks of README.md, section "Development" (fmt, `tools/fmt-comments.sh --check`, `tools/spdx-check.sh`, clippy with the three feature sets, doc, tests, `cargo check` with the minimum Rust version, coverage); all pass
- [ ] 6.2 tools/remote-sim: fmt, clippy, test and doc; all pass
- [ ] 6.3 `python3 tools/openspec-version.py` and both `openspec validate` commands pass

## 7. Device runs

Phase 7 comes last. The maintainer approves each run before it starts, and runs it. Each run
changes the power or the playback of the Apple TV. No IP address or device name goes into a
tracked file; the results go to `test-results/`.

- [ ] 7.1 Connect time before the bump: make a git worktree at `1af766c` (the old pin), build the driver there with `CARGO_TARGET_DIR` set to the `target` folder of the repository, copy the binary to `test-results/` and delete the worktree; run tools/remote-sim with `--driver <path> --only standby,remote_wake,quick_wake` three times and record the `connected in <ms> ms` lines of the driver log (needs the maintainer's approval)
- [ ] 7.2 Connect time after the bump: the same run with the driver of this change; record the same lines and compare; start these three runs with `RUST_LOG=ratv=debug` in the environment of tools/remote-sim, because its default log filter has no debug lines of ratv; search the driver log for the ratv line `FetchSiriStatus failed` (`crates/ratv/src/companion/client.rs:1787`, `"{id} failed"`); that line with a connect that is about 0.5 s slower shows that `FetchSiriStatus` got no answer, and that line with no slower connect shows an error answer (needs the maintainer's approval)
- [ ] 7.3 Siri, normal: run `--only siri_wake,siri_direct,siri_cases`; the three checks pass, the maintainer answers that Siri answered, the notes give `ready after <ms> ms`, and the TV is not left in Siri; a failure with the text `Siri is off on the Apple TV: Settings > General > Siri` while Siri is on means a wrong `FetchSiriStatus` answer (design.md, Failure Mode Analysis); the proof of the rule for a late signal (design.md D5) is in the driver log and the note of case 3, all three: the debug line `Siri endpoint from the Apple TV` comes after `Siri session 4723 aborted`, the second session has its audio count line `Siri session 4724: <chunks> chunks, <bytes> bytes, <seconds> s of audio`, and the note says `all <ms> ms of audio sent`; a second session with `Siri ended the session after <ms> ms of <ms> ms of audio` and no count line, less than 1 s after that debug line, is a failure of the rule; a run with no such debug line after the first session is reported as "late signal not shown" (needs the maintainer's approval)
- [ ] 7.4 Siri while the Apple TV sleeps: run `--only siri_asleep`; the check passes (it fails without `ready` in 30 s, on an error event, and when the driver log has no line `Apple TV is asleep, waking it`), the driver log also has the info line `Apple TV is awake after <ms> ms`, and the maintainer answers that Siri answered; record the ms to `ready` and the ms of that line (needs the maintainer's approval)
- [ ] 7.5 End of listening: run `--only siri_wake --siri-hold`, which can leave the dimmed Siri layer on tvOS 27.2.1 (needs the maintainer's approval for this run and for the option); the proof of design.md D5 is both: the note of the check says `Siri ended the session after <ms> ms of <ms> ms of audio`, and the driver log has the debug line `Siri endpoint from the Apple TV` before the end of the session; the debug line more than 1 s before the audio count line of the session (`Siri session 4711: <chunks> chunks, <bytes> bytes, <seconds> s of audio`) together with the note `all <ms> ms of audio sent` means that the driver did not end at the signal, a failure; a debug line less than 1 s before that count line is not a failure, because the audio queue stays open until `finish` returns, and is reported as "not shown"; a run with no debug line before that count line proves nothing and is reported as "not shown" (design.md, Open Question 1); record whether Siri answers and whether the dimmed layer stays (Siri, then Back twice, removes it)
- [ ] 7.6 Real Remote, the step of `tools/manual_test.sh` from task 4.7 with its two tries; first try, the main path of a user: the Apple TV is asleep and the Remote is in standby, so the voice button makes a new connection; hold the voice button and speak when the Remote shows that it listens; record whether the driver woke the Apple TV at all (the log line `Apple TV is asleep, waking it`; after a new connect the power state can be `Unknown`, then no wake is made), the time until the Remote listens, what the Remote shows while it waits, whether Siri answers, and the time limit that the Remote gives in `voice_start`, if the message trace of the driver log shows it; second try: let the button go during the wake and record whether the TV wakes, whether Siri opens, what the Remote shows and how the session ends in the driver log (design.md, Open Question 2) (needs the maintainer's approval)
- [ ] 7.7 Write the results of 7.1 to 7.6 into design.md (Migration Plan): the tvOS version, the times and what the TV and the Remote showed

## Workflow follow-up

- Archive the change after its pull request has merged to `main`, in its own commit.
