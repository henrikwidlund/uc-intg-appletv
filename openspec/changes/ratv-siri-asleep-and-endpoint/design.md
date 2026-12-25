# Design

## Context

Current State Analysis, measured at commit `1af766c` (`main`). See proposal.md - Why for the
motivation. The working tree already pins ratv and ratv-hap to `a99f1fc` in `Cargo.toml` and
`tools/remote-sim/Cargo.toml`, with updated lock files; nothing is built with the new pin yet.

The driver:

- `src/device/actor/siri.rs` (1068 lines, 20 tests).
  - The session future (`:221-246`) waits for the connect and for the session before
    (`SIRI_WAIT`, 15 s, `:27`), asks `SiriFlags::no_start_after_wait` (`:90`) after each wait,
    starts Siri (`:237`), sends `SiriEvent::Ready` with the audio queue (`:244`) and runs
    `relay_audio` (`:245`).
  - `start_result` (`:386`) turns an error of `start_siri` that `ratv::Error::is_closed` accepts
    into `SiriRun::StartClosed` (`:126`). It is called only for the error of `start_siri`
    (`:239`).
  - `relay_audio` (`:301`) ends with the first error of `push_pcm` (`:337`) and drops Siri
    without `finish`. After each chunk it asks `siri.ended()` (`:340`) and then calls `finish`
    (`:348`). `ended()` is the only way the driver learns that the Apple TV stopped listening.
  - `siri_result` (`:397`) has 8 arms. No arm names `Error::SiriAsleep`: it falls to the last
    arm (`:452`), `UNEXPECTED_ERROR` with the error text.
  - `SiriFlags` (`:41`) has the marks `replaced`, `closed` and `aborted` and one `Notify`
    (`let_go`, `:58`). `SiriFlags::no_start` (`:99`) tells why a session must not start Siri.
  - The fake `FakeSiri` (`:755`) implements the trait `SiriAudio` (`:273`) for the tests of
    `relay_audio`.
- `src/device/actor/mod.rs`: the actor reads the Companion events of the connection in
  `companion_event` (`:744`). The arm `Some(_) => {}` (`:779`) drops `Event::SiriEndpoint`. The
  actor keeps the flags of each session whose future runs in `siri_running` (`:307`).
- `src/device/actor/connect.rs:323`: the one subscription to `companion::Client::events()`. It
  is made when the Companion connection is taken into use, before any Siri start.
- `src/device/actor/playing.rs:167`: `set_attention` gets each power state: from the events,
  from a state read and after lost events (`read_power`, `:141`).
- `src/device/commands.rs:488`: the only call of `AppleTv::turn_on`. It runs for the power
  commands and for the wake that the planner puts before each other command while the Apple TV
  is off (`src/device/commands.rs:92-95`; spec `command-execution`, "A command wakes the Apple
  TV first"). That path calls `turn_on` and goes on; it does not wait for the awake state.
- `src/device/actor/connect.rs:482`: `protocol_lost` handles a close of one protocol while the
  other stays open. It does not call `close` and not `set_attention`, so the session is not let
  go. `AppleTv::last_power_state` is then `AttentionState::Unknown`.
- `companion_event` returns early when the actor has no handle with an open Companion
  (`src/device/actor/mod.rs:747-754`). The actor tests have no `AppleTv` handle, so they cannot
  reach its arms.
- `src/device/actor/connect.rs:91`: `client_options` sets `ClientOptions::stall_timeout` to
  0.5 s (`STALL_TIMEOUT`, `src/device/actor/mod.rs:83`). `connect_timeout` is not set, so a
  connect step has the limit `timeout`, 5 s.
- After `finish` the driver does nothing to keep the connection. It stays open while a Remote
  uses the device (ADR 0007). A `Disconnect` closes it after at most 2 s (`DISCONNECT_WAIT`,
  `src/device/actor/mod.rs:64`, used in `disconnect_asked`, `:802`), also right after a Siri
  session. The driver has no 20 s rule.
- `src/driver/voice.rs` (716 lines, 11 tests): the voice handler sends `ready` to the Remote
  after `SiriEvent::Ready` and ends the session at `SiriEvent::End`. It needs no change.
- No allocation test (`alloc_`) covers the Siri audio path. `relay_audio` reuses one `Vec` for
  the samples of each chunk (`:306`, `:329`).
- tools/remote-sim: `Oracle::ask_siri` (`tools/remote-sim/src/oracle.rs:339`) returns
  `(error, true)` for each error of `push_pcm` (`:359`) and of `finish` (`:363`). `true` means
  "Siri had started". Its one caller, `siri_direct` (`tools/remote-sim/src/checks.rs:6328`),
  waits for a late Siri answer and presses Back when the flag is set (`:6355`). `ask_siri` stops
  its audio when `siri.ended()` is true (`:353`). `siri_session` waits 15 s for `ready`
  (`tools/remote-sim/src/checks.rs:6465`).

ratv at `a99f1fc`, compared with `2720a0a`:

- `companion::Client::start_siri` (`crates/ratv/src/companion/siri.rs:142`) clicks and presses
  the Siri key, waits for both answers (at most `ClientOptions::timeout` together), queues
  `_siriStart` and returns without its answer. When the last power state is
  `AttentionState::Asleep`, it releases the key, sends no `_siriStart` and fails with
  `Error::SiriAsleep`; this call can take two times the timeout. `Error::is_not_sent` is false
  for it. `AppleTv::start_siri` (`crates/ratv/src/apple_tv.rs:1615`) does not try MRP then.
  When a key message fails, the call returns that error, also on a sleeping Apple TV
  (`siri.rs:182-185`). Before any message it fails with `Error::Closed`, `Error::SiriDisabled`
  or `Error::SiriActive` (`siri.rs:144-152`). A dropped `start_siri` future queues the key up.
- A failed start (an error answer, `Error::NoAnswer`, `Error::SendTimeout`, `Error::Closed`,
  `Error::Disconnected`) fails the next `push_pcm`, `send` or `finish` with a copy of that error
  (`check_start`, `siri.rs:441`). `finish` (`siri.rs:355`) returns the first of: an error of the
  audio; the first error of a release message; the start error; `Ok` after a Menu key ended the
  session; `Error::SiriNoAudio`; `Ok`. After an error of the audio, `finish` returns before the
  release, and the drop queues the release.
- The drop of `Siri` (`siri.rs:632`) queues the Siri key up and then `_siriStop`, when it is
  owed. It does not wait for answers.
- `Siri::ended` (`siri.rs:492`) is true only after a Menu key press over the same Companion
  connection. At `2720a0a` it was true after `_siriEndpoint` once audio was sent, and `finish`
  then sent no release.
- `Event::SiriEndpoint` goes to the receivers of `companion::Client::events`
  (`crates/ratv/src/companion/client.rs:2016`). ratv answers the request and does not end the
  session.
- `companion::Client::turn_on` (`client.rs:1593-1604`) waits until 6 s have passed since a
  known sleep start, then presses Wake (`press`, `client.rs:1165-1170`): a key down and a key
  up, each with a wait for its answer of at most the timeout. So it can take up to 16 s. `Ok`
  does not mean awake; the awake state comes about 5 s later. A dropped `turn_on` future sends
  nothing during the 6 s wait; after the key down was queued, the drop of its `ButtonHold` queues
  the key up (`client.rs:1172-1193`, `:1730-1740`). `last_power_state` (`client.rs:1404`) is
  updated with each power state event.
- `AttentionState` has the values `Unknown`, `Asleep`, `Screensaver`, `Awake` and `Idle`.
  `AttentionState::is_on` (`crates/ratv-companion/src/message.rs:609`) is true for
  `Screensaver`, `Awake` and `Idle`.
- `companion::Siri::finish` waits for the answers to the key up and to `_siriStop`, up to two
  times the timeout (rustdoc, `siri.rs:313-316`). At `2720a0a` it waited for one answer.
- The connect sends `FetchSiriStatus` as one more optional request (`client.rs:572`). All
  requests of the step run at the same time, each with the step limit. Its answer sets
  `siri_enabled` when it can be read, else the system information does (`siri_answered`,
  `client.rs:368-379`). At `2720a0a` only the system information set it. `start_siri` fails with
  `Error::SiriDisabled` when the value is false.
- Other API changes: `ratv_companion::message::SiriAudio` has the new public field `gain`;
  `Siri::set_gain` and `companion::Siri::set_gain` are new; `push_pcm` and `finish` can return
  `Error::SendTimeout`. `git grep` at `1af766c` finds no use of `SiriAudio` of ratv-companion, of
  `set_gain` or of a match on `SendTimeout` from Siri in `src/` or `tools/`. `ratv::Error` and
  `companion::Event` are `#[non_exhaustive]`, and the driver matches both with a last arm.
  Expected compile breaks: none, in the driver and in tools/remote-sim.
- Changes on the wire with no API for the driver: `_siriStart` and `_siriStop` send `_vtDurMs`
  and `_vtTwoShotSec` as floats, each audio event sends its level, and `_siriEndpoint` gets an
  error answer where it got an empty one. ratv tested these messages on tvOS 27.3 only.

Device evidence (ADR 0019). The source is the device test of ratv on tvOS 27.3, recorded in the
`design.md` of the ratv change `2026-12-24-siri-hold-as-iphone-remote` at `a99f1fc`, and the
rustdoc of `companion::Siri::finish` and `companion::Siri::ended` for tvOS 26 and 27.2.1.

For each behavior: the device evidence that exists, and what the tasks must show on the
maintainer's device.

- `Error::SiriAsleep`. Evidence: on tvOS 27.3 a Siri start on a sleeping device failed with it,
  and the device stayed asleep. To show: the same through the driver.
- Wake, wait, start again. Evidence: the ratv rustdoc of `turn_on` (a Wake is ignored less than
  about 5 s after the sleep start; the awake state comes about 5 s after the Wake). No run of a
  Siri start right after the awake state exists. To show: Siri answers after a voice start on a
  sleeping Apple TV, the time from `voice_start` to `ready`, and what the real Remote shows
  during that time.
- A failed start shows later. Evidence: a read of the iOS code (ratv ADR 0044) and tests with a
  fake device. No device showed a failed start, and a test cannot cause one on a real device. To
  show: nothing. The mapping is a small safe fix: it only changes the code and text of an error.
- `_siriEndpoint` during the audio. Evidence: on tvOS 27.3 it came 2.7 s after the start, during
  6 s of silence. On tvOS 26 it comes only after the release. To show: the driver ends the
  session at the signal (`--siri-hold`), and Siri still answers. The run shows it only when the
  signal comes before the end of the audio, see Open Questions.
- A late `_siriEndpoint`. Evidence: on tvOS 27.3 it came about 7 to 20 ms after `_siriStop` of a
  normal release, and in one run about 10 ms after the answer to `_siriStop`. To show: the
  second session of `siri_cases` gets all its audio after the late signal of the first one is
  in the driver log (tasks.md 7.3).
- A Menu key press ends Siri. Evidence: on tvOS 27.3 a Menu press while Siri was held closed
  Siri, and `finish` returned `Ok`. To show: nothing more; the driver code for it
  (`siri.ended()`) does not change.
- The dimmed layer. Evidence: on tvOS 27.2.1 it stayed when Siri was held past the end of
  listening, also with Apple's Siri Remote. On tvOS 27.3 it did not stay after 5.6 s more audio.
  To show: whether it stays when the driver releases at the signal. Either result is recorded;
  it does not block the change.
- `FetchSiriStatus`. Evidence: tvOS 27.3 answered it. To show: the connect time before and
  after the bump, and that Siri still starts (a wrong answer would give `Error::SiriDisabled`).
- A text field in focus. Evidence: on tvOS 27.3 a Siri hold with a text field in focus dictated
  into the field. It is not known whether this is new with the bump. To show: nothing; the
  driver does nothing for it.

## Goals / Non-Goals

**Goals:**

- The driver builds and passes its checks with ratv `a99f1fc`.
- A voice start on a sleeping Apple TV wakes it and starts Siri in the same session.
- The driver ends Siri when the Apple TV stops listening, as it does with the old pin.
- A close before any audio was sent keeps the text of a close before the start.

**Non-Goals:**

- A wake before the first Siri start, from the power state that the driver knows. The driver
  wakes the Apple TV only after `start_siri` failed with `Error::SiriAsleep` (D2).
- Siri over MRP on a sleeping Apple TV. `mrp::Client::start_siri` has no asleep error, and no
  device showed the case (ADR 0019).
- A rule that keeps the connection open after `finish`. ratv says that on tvOS 27.2.1 Siri did
  not answer when the connection closed a few seconds after `finish`, and names 20 s. The driver
  still closes the connection at most 2 s after a `Disconnect`. Decided by the maintainer: a
  delay of the disconnect is its own change with its own device proof, because it adds a bound
  to the standby path.
- `Siri::set_gain` and `companion::SiriOptions::ptt_flags`. The driver sends PCM with
  `push_pcm`, which measures the level itself.
- A change of the connect code for `FetchSiriStatus`.
- `Error::QueueFull` of `push_pcm`. It ends the session as before.

## Decisions

### D1. One pin for the driver and tools/remote-sim

Both `Cargo.toml` files name `a99f1fcde743fcee047cebd23150b1b759650715` for ratv, and the driver
also for ratv-hap. The lock files follow. No code change is needed to build.

### D2. `Error::SiriAsleep`: wake, wait, start again once

The start of Siri with the wake is one function, `start_awake`. The session future calls it in
place of `start_siri` and sends `Ready` only when it returns a Siri. The function gets the Apple
TV through a small trait, `SiriDevice` (start Siri, `turn_on`, the last power state, whether
Companion is open), with a fake in the tests. Reason: the wake needs tests without a device,
and `relay_audio` uses the same pattern with `SiriAudio` and `FakeSiri`.

1. The first start. `Ok` returns the Siri. An error other than `SiriAsleep` goes through
   `start_result`, as today.
2. After `SiriAsleep`: the deadline is `SIRI_WAKE_WAIT` (15 s) from this error. The function
   asks `SiriFlags::no_start_after_wait` first, because the failed start can take up to 10 s.
   The wake logs at info `[<name>] Siri session <id>: Apple TV is asleep, waking it` when it
   starts, so the line is not logged when a let go ends the wait before the wake.
3. One wait holds `turn_on` and the wait for the awake state. It ends at the first of: a let
   go, the deadline, or the end of the wake. The wake is `turn_on`, and then a loop that ends
   when Companion is not open or when the last power state is awake, and else waits for a
   notification of `SiriFlags::power`.
4. Awake: the function logs at info `[<name>] Siri session <id>: Apple TV is awake after <ms> ms`,
   asks `no_start_after_wait` again and starts Siri one more time. `Ok` returns the Siri. A
   second `SiriAsleep` returns `SiriRun::NotAwake` with that error. Other errors go through
   `start_result`. No second wake is made.
5. The deadline: `SiriRun::NotAwake(ratv::Error::SiriAsleep)`, the error of the first start.
6. `turn_on` fails: `SiriRun::StartClosed` when the error is a close or Companion is not open,
   else `SiriRun::NotAwake` with the error of `turn_on`.
7. Companion is not open in the loop: `SiriRun::StartClosed(ratv::Error::Closed)`.
8. A let go: the function asks `no_start_after_wait`. `Closed`, `Replaced` and `Aborted` return
   `SiriRun::NotStarted`, as today. A let go with no such reason means that the connection
   closed (the `drop_siri` call at `src/device/actor/mod.rs:539`, in `close`, `:530`):
   `SiriRun::StartClosed(ratv::Error::Closed)`. The function never goes on after it took a let
   go, so `relay_audio` cannot miss one.

`siri_result` maps `SiriRun::NotAwake` to `SERVICE_UNAVAILABLE` with the new text
`SIRI_NOT_AWAKE`, `Apple TV did not wake up in time for Siri`, and logs
`[<name>] Siri failed: <error>`.

Awake means `AttentionState::is_on`: `Screensaver`, `Awake` or `Idle`. `Unknown` and `Asleep` do
not end the wait. ratv starts Siri also for `Unknown`, but after a lost Companion the state is
`Unknown`, and the Apple TV can still sleep.

The value 15 s: ratv can wait up to 6 s before the Wake, and the awake state comes about 5 s
after the Wake, so a wake takes up to about 11 s; 4 s are margin. Decided by the maintainer.
`turn_on` alone can take up to 16 s on an Apple TV that answers nothing; the deadline ends it.
Dropping the `turn_on` future is safe: ratv queues the key up for a key down that it queued
(`crates/ratv/src/companion/client.rs:1172-1193`, `:1730-1740`).

How the wait learns the state: `SiriFlags` gets a `Notify`, `power`. A new actor method,
`siri_power_changed`, notifies it for each session in `siri_running`. `set_attention`
(`src/device/actor/playing.rs:167`) calls it, and `protocol_lost`
(`src/device/actor/connect.rs:482`) calls it for a lost Companion. The loop reads the state
first and after each notification. `Notify` keeps a notification that comes before the wait, so
no change is missed. No polling and no second subscription to the Companion events.

The Siri lock: a session holds it from before the first start to its end, and a session that
replaces it waits for the lock up to `SIRI_WAIT` (15 s). After a let go, the old session holds
the lock for at most: the rest of the first start (up to 10 s, not ended by a let go, 5 s
today), nothing in the wait, or the rest of the second start (up to 10 s when the Apple TV is
asleep again). Each is under 15 s. A let go during a second start that works is as a let go
during a start today: the rest of the start (up to 5 s), then `relay_audio` sees the let go and
calls `finish` (up to 10 s). That reaches 15 s only when the Apple TV answers no message for 15
s, see the Failure Mode Analysis. Without the let go and the deadline around `turn_on`, the wake
alone could hold the lock for 16 s.

The notifications of `power`, `endpoint` and `let_go` use `Notify::notify_one`, which keeps one
permit when no task waits. `notify_waiters` keeps none and must not be used for them.

The audio of the Remote: the Remote sends audio only after `ready`, and `ready` comes after the
second start. So no audio waits or is lost during the wake. The user speaks when the Remote
shows that it listens.

The power state on the Remote changes through the power state event, as for any wake. The wake
does not take the command lock, as the Siri start does not take it today. The session future
gets the device name and the session id for the two log lines: one copy of the name for each
session, none for each chunk.

Alternatives:

- Check the power state before the first start and wake at once. Not chosen: the state can be
  old or unknown, so the error arm is needed in any case, and one path is simpler. It would save
  the three key messages that ratv sends to a sleeping device.
- Poll `last_power_state` on a timer. Rejected: the driver must not poll when an event exists.
- A second `events()` subscription in the session future. Rejected: the actor already reads the
  stream and handles lost events (`read_power`).
- Use the wake that the planner puts before a command (`Call::TurnOn`,
  `src/device/commands.rs:92-95`). Rejected: that path calls `turn_on` and goes on. It does not
  wait for the awake state, and `start_siri` fails with `SiriAsleep` until ratv has that state.
- `turn_on` outside the wait, with its own limit. Rejected: an abort would wait up to 16 s, and
  the wake could take 31 s.
- End the wait at each state that is not `Asleep`, as ratv tests it. Rejected: `Unknown` after a
  lost Companion would start Siri over MRP on an Apple TV that may sleep.
- Test the wake only on a device. Rejected: the error mapping and the one retry need a test
  that runs in CI.
- End the session with a text that tells the user to wake the Apple TV. Rejected by the
  maintainer: the driver wakes it.

### D3. An error before the first chunk is a start error

`relay_audio` returns `Result<SiriRun, ratv::Error>`. An error of `push_pcm` or `finish` while no
chunk was sent (`chunks == 0`) goes through `start_result`: a closed connection becomes
`SiriRun::StartClosed`, other errors stay errors. With one chunk or more sent, an error stays an
error, as today. One function, `audio_error`, makes this choice for both calls.

When ratv reports a failed start: a closed connection fails the next `push_pcm` at once. An
error answer to `_siriStart` fails the first call after the answer came, and a missing answer
the first call after the timeout (5 s). Both are mostly after the first chunk.

The results:

- `SERVICE_UNAVAILABLE` with `SIRI_CLOSED` and the warning `Siri failed`: a close while
  `start_siri` runs, a close reported by the first `push_pcm`, and a close reported by `finish`
  of a session without audio.
- `UNEXPECTED_ERROR` with the error text, as today: a close after a chunk was sent, also when
  the Apple TV had not taken the start yet.
- `UNEXPECTED_ERROR` with the error text: `Error::NoAnswer`, `Error::SendTimeout` and an error
  answer of the device to `_siriStart`, before or after the first chunk. `start_siri` gave the
  same result for them at the old pin. They now come after `ready`.

Alternative: test `is_closed` on any error in `siri_result`. Rejected, as in the archived change
`2026-12-20-siri-start-close-unavailable`: a close after audio was sent would get the text
"closed before Siri started".

### D4. A push error is not followed by `finish`

After an error of `push_pcm`, `relay_audio` returns and drops Siri, as today. The drop queues the
same release as `finish`: the Siri key up, then `_siriStop` when it is owed.

Alternative: call `finish` after the error, as the ratv rustdoc suggests for a start error. Not
chosen: `finish` waits for the answers to two release messages, up to two times the timeout (10
s), on a connection that just failed. The end event of the session and the next Siri session
would wait that long. Its result could only be logged: the Remote gets the push error, which
came first.

### D5. The driver ends the session at `Event::SiriEndpoint`

- `companion_event` gets an arm for `Event::SiriEndpoint` that calls a new actor method,
  `siri_endpoint`. The method logs `[<name>] Siri endpoint from the Apple TV` at debug and
  notifies a `Notify` of `SiriFlags`, `endpoint`, for each session in `siri_running`. The
  tests call the method: they cannot reach the arm without an `AppleTv` handle. The check of
  the Companion generation at the top of `companion_event` is existing code and is not changed.
- `relay_audio` waits on `endpoint` in its `select!`, after `let_go` and before the audio. With
  no chunk sent yet (`chunks == 0`) it takes the notification and goes on: this drops a late
  signal of the session before, and a signal that came while the session waited for its start.
  With a chunk sent it stops: the audio in the queue is dropped, as after an abort, and `finish`
  runs. A notification that comes while `push_pcm` runs is kept and seen before the next chunk.
- The result is `SiriRun::Sent(chunks)`, so the Remote gets `finished`, the normal end of a
  voice session. The voice handler ends at the end event and takes no more audio.
- Only a Companion Siri uses the signal. The path is known from the Siri that the start
  returns (`ratv::Siri::Companion`); `SiriAudio` gets a method for it, `has_endpoint`, so
  `FakeSiri` can be both. For `ratv::Siri::Mrp`, `relay_audio` does not wait on `endpoint`: MRP
  has no such event, and no device showed that the Companion signal belongs to an MRP session.
- The check `siri.ended()` after each chunk stays. It is now true after a Menu key press that
  the driver sent over Companion (Back or Menu on the Remote, or the Menu press of `play_pause`
  on the screensaver).
- The subscription exists before any Siri start (`src/device/actor/connect.rs:323`), as ratv
  asks.
- Allocations: three `Notify` values live in the `SiriFlags` of the session, which is allocated
  once per session. The audio path gets one more `select!` branch and no allocation per chunk.

"Sent" means that `push_pcm` returned `Ok` for one chunk. ratv sends audio in events of 100 ms,
so the first event can leave up to 100 ms later. Decided by the maintainer. The rule is weaker
than at the old pin, where ratv counted a signal only after it had sent audio.

Alternatives:

- A second `events()` receiver in `relay_audio`. Rejected: one more subscription and one more
  wake of the audio task for each Companion event.
- Count the samples and take the signal only after 1600 samples (the first ratv event).
  Rejected: it copies a number of ratv into the driver. The late signal comes 7 to 20 ms after
  the release; the next session needs two key answers and the first chunk of the Remote before
  it counts signals.
- Keep sending audio until the Remote stops, as the iPhone remote does. Rejected by the
  maintainer: the driver keeps the short hold of the old pin. On tvOS 27.2.1 a Siri held past
  the end of listening can leave the dimmed layer. It is not known whether the short hold
  prevents the layer: ratv saw it also without a release (`crates/ratv/src/companion/siri.rs`,
  rustdoc of `finish`, `:342-346`).

### D6. tools/remote-sim

- `ask_siri` returns `(error, sent > 0)` for an error of `push_pcm` and of `finish`: Siri counts
  as started when audio was sent. Its doc and the note of `siri_direct` say that fewer samples
  than given mean a Menu key press, the only cause at the new pin.
- A new check `siri_asleep`: it turns the Apple TV off through the driver, waits until the
  second connection shows it asleep (as `sleep_clear` does), starts a voice session in the Auto
  mode, waits up to 30 s for `ready`, sends the speech of `siri_speech` and asks whether Siri
  answered. It fails when the driver log has no line `Apple TV is asleep, waking it`: without
  that line the run did not test the wake. It reports the ms to `ready`. It skips with
  `--no-power`, and without the Companion connection of the second connection, which shows the
  sleep. It turns the Apple TV on first, when the driver shows it off, so that the driver knows
  the power state before the sleep. Its name goes into the step list in
  `tools/remote-sim/src/main.rs`.
- `siri_second_start` (case 3 of `siri_cases`) keeps the count of the audio that it sent in the
  second session; today it drops the count. It still passes when that session ends early. Its
  note gets the text that `siri_session` writes: `all <ms> ms of audio sent`, or
  `Siri ended the session after <ms> ms of <ms> ms of audio`. Both use one function,
  `sent_note`. The device run reads it.
- `tools/manual_test.sh` gets one step for the real Remote, with two tries: the voice button on
  a sleeping Apple TV with a question, and the voice button let go during the wake.
- The silence after the speech stays 300 ms, and 1500 ms only with `--siri-hold`. No other step
  sends more.

## Risks / Trade-offs

Bounds:

- `SIRI_WAKE_WAIT`, 15 s: from the `SiriAsleep` error to the awake state, `turn_on` included.
  When it passes: `SERVICE_UNAVAILABLE` with `SIRI_NOT_AWAKE`.
- One second start per session. A second `SiriAsleep`: `SERVICE_UNAVAILABLE` with
  `SIRI_NOT_AWAKE`.
- Time to `ready` on a sleeping Apple TV. Expected: about 5 to 12 s. Worst case for one
  session: the first start (10 s), the wake (15 s) and the second start (5 s), 30 s. A session
  that replaces another one first waits for the Siri lock, up to 10 s (D2), and then has its
  own 30 s: 40 s. The library ends each session with `TIMEOUT` at the limit of `voice_start`,
  30 s when the Remote gives none; the abort that follows ends the wait.
- The Siri lock after a let go: at most 10 s before `Ready` (D2), under `SIRI_WAIT` (15 s).
- `finish`: up to 10 s for the two release answers, 5 s at the old pin.
- No new queue. `SIRI_QUEUE` (256), `SIRI_WAIT` (15 s) and `SIRI_AUDIO_TIMEOUT` (10 s) stay.

Failure Mode Analysis (voice audio streaming, standby and wake, the connection):

- [The Apple TV does not wake] → The wait ends at 15 s with `SIRI_NOT_AWAKE`.
- [`turn_on` gets no answer and takes up to 16 s] → It runs inside the wait: the deadline and a
  let go end it. ratv queues the key up for a key down that it queued.
- [The Apple TV sleeps again between the awake state and the second start] → The second
  `SiriAsleep` ends the session with `SIRI_NOT_AWAKE`; no loop.
- [The awake event is lost] → `companion_event` reads the power again after lost events
  (`read_power`), and `set_attention` notifies the wait.
- [The power state is `Unknown` at the first start] → ratv starts Siri for every state but
  `Asleep`, so no `SiriAsleep` comes and no wake is made, as at the old pin.
- [Companion closes during the wake and MRP stays open] → No let go comes, and the power state
  becomes `Unknown`. `protocol_lost` notifies the wait, which ends with `SIRI_CLOSED` because
  Companion is not open. `Unknown` never ends the wait as awake, so Siri does not start over MRP
  on an Apple TV that may sleep.
- [An abort or a new session during the wake] → The wait ends at the let go, also while
  `turn_on` runs, and Siri is not started. The Apple TV can be awake after it.
- [A `Disconnect` during the wake] → The actor closes the connection at once, or after up to 2 s
  while a command runs. The let go of the close ends the wait, and the changed disconnect count
  gives `SIRI_CLOSED` with the info line of a session that was not started.
- [The connection closes during the wake] → The let go without a reason ends the session with
  `SIRI_CLOSED`.
- [The session time limit of the library passes during the wake] → The library sends `TIMEOUT`
  and drops the handler; the `VoiceAbort` of the guard ends the wait.
- [A second session waits for the Siri lock while the first one wakes the Apple TV] → The new
  session replaces the first one, which frees the lock within 10 s (D2). `SIRI_WAIT` is 15 s.
  The new session then makes its own start and wake, up to 30 s more; the session time limit of
  the library ends it before that.
- [The user lets the voice button go during the wake, or the Remote ends the session before
  `ready`] → The library does not abort the session for it. It puts the end of the audio into
  the audio queue of the session, and the handler reads that queue only after `ready`
  (`src/driver/voice.rs:52-54`, `next_event`, `:197-206`). The library aborts a session only
  when the Remote disconnects, starts a new session, sends another audio format than announced
  or fills the audio queue, and it drops a handler at the time limit of the session (the
  `timeout` of the Remote, else 30 s). So the wake goes on, Siri starts on the Apple TV, and
  the session ends with `No audio from the Remote` when the handler reads the end of the audio.
  Siri opens and closes on the TV with no question. Not handled: the driver cannot read the
  end before `ready`, and what the Remote sends for an early let go is not known. The step on
  the real Remote (tasks.md 7.6) records it.
- [ratv holds `Asleep` while the Apple TV is awake, because no awake event came; a fetch answer
  does not replace a state from an event (`crates/ratv/src/companion/client.rs:1391-1401`)] →
  Each Siri start then sends the Siri key and the Wake, waits 15 s and ends with
  `SIRI_NOT_AWAKE`. Not handled: no device showed it (ADR 0019). It is bounded by 15 s for each
  session and ends at the next power state event or at a reconnect.
- [The power state is `Unknown` after a fresh connect, for example when the voice button wakes
  the Remote from standby, and the Apple TV sleeps] → ratv returns no `SiriAsleep`, so no wake
  is made, and Siri is started on a sleeping Apple TV. Not handled: by ADR 0019 it waits for
  the result of the step on the real Remote (tasks.md 7.6), which notes whether a wake happened.
- [The wake delays a missing-protocol try] → The try is skipped while a Siri session runs, as
  today. A session can now take up to 25 s longer before `Ready` (30 s, 5 s today).
- [A command runs while the wake is sent] → The wake is one key press on the same connection;
  ratv sends the messages in order.
- [A start error comes after `ready`] → The Remote gets an error event after `ready`. The voice
  handler handles an end event at each stage (`error_event_of_the_actor_ends_the_session`).
- [A close after the first chunk, before the Apple TV took the start] → It cannot be told from a
  close after the start: `UNEXPECTED_ERROR`, as today.
- [The release is not sent after a push error] → The drop of ratv queues it; on a closed
  connection there is nothing to release.
- [`finish` waits up to 10 s for the two release answers on an Apple TV that does not answer] →
  The end event of the session and the next session come up to 10 s late. `SIRI_WAIT` (15 s)
  covers it. A start (5 s) and a `finish` after it reach 15 s only when the Apple TV answers no
  message for 15 s; the new session then ends with `UNEXPECTED_ERROR` (`Error::SiriActive`).
- [A `_siriEndpoint` is lost in lagged events, or the Apple TV does not send it] → The session
  ends as without the signal: at the end of the audio, after 10 s without audio or at the
  session time limit. On tvOS 27.2.1 the dimmed layer can then stay.
- [A `_siriEndpoint` comes before the first chunk and no audio follows] → The ignored signal
  starts the 10 s wait for audio again, as a let go without an abort does. A session with no
  audio can live up to 10 s after the signal. Kept: a deadline across the turns of the audio
  loop would add state to it.
- [A late `_siriEndpoint` of the session before comes after the first chunk of the next
  session] → The session would end early with `finished`. The late signal was seen 7 to 20 ms
  after `_siriStop`, and once about 10 ms after the answer to `_siriStop`. The next session
  starts only after that answer and needs two key answers and a chunk of the Remote before it
  counts signals. The rule is weaker than at the old pin, where ratv counted a signal only
  after it had sent audio. The run of `siri_cases` (tasks.md 7.3) shows it in the driver log:
  the debug line `[<name>] Siri endpoint from the Apple TV` comes after the first session was
  let go, and the second session still has its audio count line,
  `[<entity_id>] Siri session <id>: <chunks> chunks, <bytes> bytes, <seconds> s of audio`. The
  voice handler writes that line only when the Remote ended the audio
  (`src/driver/voice.rs:102-106`); an end by the actor returns before it (`:76-79`).
- [The Apple TV sends `_siriEndpoint` early, while the user still speaks] → The session ends, as
  with the old pin, where ratv ended it.
- [The release at the signal still leaves the dimmed layer on tvOS 27.2.1] → Not known. The
  device run with `--siri-hold` records it. Siri, then Back twice, removes the layer.
- [The run with `--siri-hold` ends its audio before the signal comes] → The run shows nothing
  about the end at the signal and is reported as "not shown", see Open Questions.
- [The Remote goes to standby right after the session and the connection closes before Siri
  answers] → Not changed by this change, see Non-Goals.
- [`FetchSiriStatus` gets no answer] → With the stall timeout of the driver, the setup step of
  the first connect try ends after 0.5 s, not at once. The connect does not fail. A second try,
  after a stalled required step, has the limit 5 s, as for the other optional requests.
- [The Siri key click and press make the start slower] → The device run records the ms to
  `ready`.
- [A key message of the first start gets no answer on a sleeping Apple TV] → ratv returns the
  error of that message (`Error::NoAnswer`), not `SiriAsleep` (`siri.rs:182-185`). The session
  ends with `UNEXPECTED_ERROR` after up to 5 s (click and press) or up to 10 s (the key up),
  and no wake is made. Not handled: no device showed it (ADR 0019); on tvOS 27.3 the sleeping
  device answered the key messages.
- [The Apple TV answers `FetchSiriStatus` with "Siri is off" while Siri is on, on a tvOS
  version that ratv did not test] → Each session ends with `SERVICE_UNAVAILABLE` and
  `Siri is off on the Apple TV: Settings > General > Siri`, until a Siri status event comes. Not
  handled (ADR 0019). The run of tasks.md 7.3 shows it: its checks fail with that text.
- [The new Siri messages (the key click and press, the floats in `_siriStart`, the error answer
  to `_siriEndpoint`) do not work on a tvOS version other than 27.3] → Siri fails or does not
  answer. The run of tasks.md 7.3 on the maintainer's device shows it before a release. A
  rollback reverts the pin.
- [A session without audio whose start failed] → `finish` returns the error of the release or
  of the start before `Error::SiriNoAudio`. The session ends with `SIRI_CLOSED` for a close and
  else with `UNEXPECTED_ERROR` and the text of that error, not with `No audio from the Remote`.
- [`FetchSiriStatus` gets an error answer, for example on an older tvOS] → ratv logs
  `FetchSiriStatus failed` at debug and reads the Siri setting from the system information, as
  at the old pin. No wait.
- [A text field has the focus when the voice button is held] → On tvOS 27.3 the hold dictated
  into the field (ratv device record). Not handled: the driver does not know the focus.

## Migration Plan

- Verification: unit tests in `src/device/actor/siri.rs` with `FakeSiri`, the fake of
  `SiriDevice` and the actor test helpers, default features; the full check set of the project
  context, also in tools/remote-sim. Then tools/remote-sim against a real Apple TV (`siri_wake`,
  `siri_direct`, `siri_cases`, `siri_asleep`, one run with `--siri-hold`, and the connect time
  with the old and the new pin). One step needs the physical Remote: the voice button on a
  sleeping Apple TV, because only the Remote shows what a user sees during the wake. The
  maintainer approves each device run first.
- The driver for the device runs is built with the default features.
- Nothing to migrate. A rollback reverts the commits, the pin included: the driver code of this
  change needs the new pin.

Results of the device runs, tvOS 27.2.1, tools/remote-sim, all checks passed:

- Connect time (tasks 7.1, 7.2), three runs for each pin, 25 Companion connects each. Old pin:
  Companion 24 to 41 ms (average 34 ms), MRP 39 to 55 ms. New pin: Companion 26 to 67 ms, and
  199 ms and 128 ms once each in one run of quick wakes (average 50 ms), MRP 41 to 55 ms. The
  log has no line `FetchSiriStatus failed`, and ratv logs `Siri enabled siri=Some(true)` for
  each connect. So the Apple TV answers the request, and no connect waited 0.5 s for it.
- Siri, normal (task 7.3): `siri_wake`, `siri_direct` and `siri_cases` passed, Siri answered,
  `ready` came after 670 ms, and the TV was not left in Siri. The late signal (D5) was shown:
  the line `Siri endpoint from the Apple TV` came 55 ms after `Siri session 4723 aborted`, and
  session 4724 sent all 1040 ms of audio and has its audio count line. In each normal session
  the signal came about 20 ms after the audio count line.
- Siri while the Apple TV sleeps (task 7.4): `siri_asleep` passed and Siri answered. The log
  has `Apple TV is asleep, waking it` and `Apple TV is awake after 11117 ms`; `ready` came
  after 11133 ms. That is 3.9 s under `SIRI_WAKE_WAIT`.
- End of listening (task 7.5): `siri_wake --siri-hold` passed and Siri answered. The signal
  came 1.52 s after the start of the session, and the note says
  `Siri ended the session after 1536 ms of 2240 ms of audio`. The session has no audio count
  line. So the driver ended the session at the signal (D5), and 1500 ms of silence is enough
  for this proof (Open Question 1). The dimmed Siri layer did not stay on the TV.
- Later pin `fb2d33b`: ratv does not register `_siriEndpoint`. A `siri_wake --siri-hold` run
  passed: the Apple TV sent the signal without the registration, the note says
  `Siri ended the session after 1536 ms of 2240 ms of audio`, and the connect time did not
  change (Companion 34 and 48 ms, 52 and 36 ms at `a99f1fc`).
- The step on the real Remote (task 7.6) is open.

## Open Questions

1. A longer silence with `--siri-hold`? The option sends 1500 ms of silence after the speech
   (`SILENCE_HOLD_MS`, `tools/remote-sim/src/checks.rs:6023`). In the ratv record the signal came
   2.7 s after the start. With a short question the audio can end before the signal, and the
   run then does not show D5. The question does not change the driver, the specs or the other
   tasks.
   - Option A (recommended): keep 1500 ms for now. Run task 7.5 and report "not shown" when the
     audio ends first; decide then. Pros: no change of a test tool before it is known that one
     is needed; the time that the Apple TV is held past the end of listening stays short. Cons:
     D5 may stay without device proof after the first run.
   - Option B: raise the silence under `--siri-hold` only, for example to 4000 ms. Pros: the
     signal comes during the audio, so the run shows D5. Cons: when the driver does not end at
     the signal, Siri is held longer, and on tvOS 27.2.1 the dimmed layer blocks navigation
     until Siri, then Back twice, are pressed. The option stays opt-in.
2. Answered: does an end of the Remote before `ready` stop the wake? No. The library source
   (`ucr-integration` at the pinned commit, `engine/core.rs`, `voice_frame`) puts an end frame
   into the audio queue of the session and aborts nothing. The result is in Risks / Trade-offs
   and adds no task: the driver cannot read the end before `ready`. What the Remote sends when
   the button is let go early is still open; task 7.6 records it.
