# Design

## Context

Current State Analysis, measured at commit `9fb0fea` (`main`). See proposal.md - Why for the
motivation.

The link:

- `src/driver/link.rs:159`: the release branch (`unwanted.released()`) comes before the wake
  branch (`:162`) in the `biased` select.
- `src/driver/link.rs:179-192`, `release`: logs `not used by an awake Remote, disconnecting`
  (`:181`), sends `DeviceMsg::Disconnect` (`:184`), then looks for a wake with
  `woken.woken().now_or_never()` and calls `wake` (call at `:188`, definition at `:200`), which
  sends `DeviceMsg::Connect` when `woken.get()` is true. Both messages go out with no await between.
- The library gives no order between a release and a command. `Wanted::released` and
  `Wanted::woken` (library `crates/ucr-integration/src/device.rs:455`, `:477`) count releases and
  wakes; the count of releases is `pub(crate)` (`device.rs:375`). A command reaches the actor on
  another path (library, device manager, actor mailbox), so it can come before the `Disconnect`.

The actor (`src/device/actor/`):

- `mod.rs:694-695`: `Connect` runs `connect_asked` (`:804`), which starts a connect for a Remote
  and, when connected, reads the state again (`:810`, log `connect asked: reading the state
  again`, `playing.rs:220`).
- `mod.rs:816`, `disconnect_asked`: sets `want = false`, raises `disconnects` (`:818`), calls
  `stop_runs` (`:822`) and `stop_reconnect` (`:825`). When not `Connected` it closes at once
  (`:827`). Else it ends the kept hold with `HoldExit::Disconnect` (`:836`) and waits up to
  `DISCONNECT_WAIT` (2 s) for the command lock (`:843`); a `Connect` in the wait keeps the
  connection (`:851`).
- `mod.rs:274` `disconnects`, `:279` `closes`, `:320` `stop` (a `watch::Sender<u64>`).
- `run.rs:109`, `stop_runs`: raises `stop` by one. One counter for all long remote runs, the
  ones that wait and the ones that send. Also raised by each new command (`run.rs:541`), a release
  of a repeat or key hold, and `end_hold` (`run.rs:277`).
- `run.rs:544`: a long run of the remote entity reads its stop epoch when it is queued.
  `run.rs:567`: its wait for the connect and the command lock runs in `until_stopped`
  (`run.rs:1031`, `biased`: the stop wins also when the wait is ready). A stop in the wait gives
  `not sent: stopped` (`run.rs:584`). The skip check `skip_reason` (`run.rs:611`) also compares the
  epoch. `send_again` (`run.rs:630`) waits in `until_stopped` with the same epoch.
- `run.rs:1257`, `run_command`: the run starts here, in the actor. It passes the same queue-time
  epoch to `exec_prepared` (`run.rs:1184`, called at `:1304`) and `exec_run` (`run.rs:1140`). A
  stop while it sends gives `<command> stopped`.
- `run.rs:952`, `Start`; `Start::running` (`with_lock` `:991`, `at_run` `:999`) tells a running
  single command from a waiting one, for the `disconnects` count only. The stop epoch has no such
  split.
- Kept holds: `run.rs:157`, `:167`, `:188` call `holds.keep` when the hold begin is queued, not
  when its run starts. So a hold that the wake press begins is "kept" while its begin waits, and
  `end_hold(HoldExit::Disconnect)` ends it (for a seek, its end is queued right behind its begin).
- The library ends each hold of a Remote at its `enter_standby` (library
  `crates/ucr-integration/src/engine/core.rs:2323`, `end_holds_of` at `:2472` with
  `ReleaseReason::RemoteGone`). So the driver also gets the release of a hold from before the
  standby, on the path of the hold commands, in no fixed order with the link messages.
- `ctx.rs:21` (module table): an entry started in a handler is polled two passes later. So a
  command and the link messages that come in one mailbox batch are all handled before the wait of
  the command is first polled: the command waits, it does not send.

Device evidence: remote-sim `suspended_wake` on 2026-12-25 (tools/remote-sim/README.md): log
`not used by an awake Remote, disconnecting`, `connect asked: reading the state again`, then
`send_cmd not sent: stopped`. The connection was kept. This is the case that design.md of
`sdk-bump-ae9b67e` (Risks) accepted until a device shows it.

### Texts this change touches

One search over `openspec/specs/`, `docs/ARCHITECTURE.md`, `README.md` and the doc comments in
`src/` (at `9fb0fea`), for `Disconnect` and what it stops, `stop_runs`, the `stop` field,
`HoldExit` and the exits of a kept hold, "disconnect that a Remote asks for", standby and wake,
waiting commands, "not sent", `disconnects`, `closes`, and the `Connect` and `Disconnect` of the
link. Each hit that the change makes wrong or incomplete is a row; the other hits need nothing.
"Update": the text changes. "Pointer": one sentence that points to the rule for a standby found
together with its end. "None": the text stays true, for the reason given. Task: the task that
changes the text.

| Path:line | Change | Why | Task |
| --- | --- | --- | --- |
| `openspec/specs/command-execution/spec.md:94` "A command that was not sent is sent once more" | Pointer | The ADDED rule keeps such a run at `StandbyEnded`, and names the exception for a repeat or key hold that `StandbyEnded` ended | spec delta |
| `openspec/specs/command-execution/spec.md:107` "A new command ends long remote runs" | None | A new command still ends all long runs | - |
| `openspec/specs/command-execution/spec.md:118` "Commands before a disconnect are not sent" | Pointer | Delta | spec delta |
| `openspec/specs/command-execution/spec.md:170` "Log texts of a command that is not sent" | None | The reasons and texts stay | - |
| `openspec/specs/command-execution/spec.md:257` "A requested disconnect ends long remote runs" | Pointer | Delta | spec delta |
| `openspec/specs/device-connection/spec.md:120` "A Remote use, a command or a standby ends the wait" | Pointer | Delta | spec delta |
| `openspec/specs/device-connection/spec.md:170` "Three timeouts in 60 s connect again or close" | None | `StandbyEnded` has no disconnect wait | - |
| `openspec/specs/device-connection/spec.md:292` "A requested disconnect waits for a running command" | None | `StandbyEnded` is no requested disconnect | - |
| `openspec/specs/remote-presence/spec.md:11` "A Remote that uses the device connects it" | None | Its scenario is a wake, then a standby; this change is a standby, then a wake | - |
| `openspec/specs/remote-presence/spec.md:28` "A device that no Remote uses is disconnected" | Pointer | Delta | spec delta |
| `remote-presence` "A standby that has ended by the time the driver looks counts as a standby" (added by `sdk-bump-ae9b67e`) | Update | Delta | spec delta |
| `openspec/specs/press-and-hold/spec.md:78` "Every exit ends a kept hold" | Pointer | Delta; base reworded for the limit, see below | spec delta |
| `openspec/specs/press-and-hold/spec.md:93` "A hold begin is not sent after a close" | None | `StandbyEnded` does not close | - |
| `openspec/specs/press-and-hold/spec.md:103` "The library releases a hold that the Remote no longer sends" | None | Still true | - |
| `openspec/specs/siri-voice/spec.md:153`, `:210` (`SIRI_CLOSED` texts) | None | `StandbyEnded` does not close; the texts of both open changes stay | - |
| `README.md` | None | No text on the standby rules of the actor; `README.md:309` (the Remote going to standby ends a long run) stays true | - |
| `docs/ARCHITECTURE.md:292`, `:297`, `:306`, `:314-316`, `:320`, `:340`, `:380-381`, `:798` (texts that name only `Connect` as the trigger) | None | `StandbyEnded` starts the connect and reads the state as `Connect` does; the `:391-397` item says so | - |
| `docs/ARCHITECTURE.md:44` diagram edge `lnk -- "Connect, Disconnect"` | Update | Add `StandbyEnded` | 2.1 |
| `docs/ARCHITECTURE.md:68-70` link item | Update | Name `StandbyEnded` | 2.1 |
| `docs/ARCHITECTURE.md:391-397` `Wanted::released` item | Update | `StandbyEnded` in place of `Disconnect` and `Connect`; it says that `StandbyEnded` starts the connect and reads the state as `Connect` does | 2.1 |
| `docs/ARCHITECTURE.md:522-525` long runs and `stop_runs` | None | A new command still ends all long runs | - |
| `docs/ARCHITECTURE.md:526-529` a `Disconnect` ends the long runs | Pointer | `StandbyEnded` ends only the runs that send | 1.2 |
| `docs/ARCHITECTURE.md:558-569` key hold and repeat hold: who ends the wait | Update | Add `StandbyEnded` for a run that sends | 1.3 |
| `docs/ARCHITECTURE.md:571-575` the exits of a kept hold | Update | Add the exit `StandbyEnded`; a hold whose begin waits, or whose run waits to be sent once more, stays kept | 1.3 |
| `docs/ARCHITECTURE.md:579-592` a `Disconnect` while connected ends a kept hold | None | Still true for `Disconnect` | - |
| `docs/ARCHITECTURE.md:665-667` a waiting command is not sent after a `Disconnect` | Pointer | `StandbyEnded` keeps it | 1.2 |
| `docs/ARCHITECTURE.md:767-772` `closes` and `disconnects` for Siri and commands | Update | `StandbyEnded` raises neither | 1.4 |
| `src/driver/link.rs:4-12` module docs | Update | `StandbyEnded` for a release with its wake | 2.1 |
| `src/driver/link.rs:174-178` doc of `release` | Update | Same | 2.1 |
| `src/driver/link.rs:144` comment of `asked` | Update | A `StandbyEnded` keeps `asked` set | 2.1 |
| `src/driver/link.rs:157-158` comment in the select | Update | A release with its wake gives `StandbyEnded` | 2.1 |
| `src/driver/link.rs:704`, `:770-771` docs of the reworked tests | Update | The tests change (2.2) | 2.2 |
| `src/device/mod.rs:250-256` `DeviceMsg` | Update | The new variant with its doc; the `Disconnect` doc (`:254`) reads "until the next `Connect`, `StandbyEnded` or command" | 1.1 |
| `src/device/actor/mod.rs:270-273` `disconnects` | Update | Not raised by `StandbyEnded` | 1.4 |
| `src/device/actor/mod.rs:275-279` `closes` | Update | Not raised by `StandbyEnded` | 1.4 |
| `src/device/actor/mod.rs:318-320` `stop` | Update | Two counts | 1.2 |
| `src/device/actor/run.rs:101-108` `stop_runs` | Update | Raises `all` only; the list of what stops | 1.2 |
| `src/device/actor/run.rs:198-264` `end_hold` and its list of exits | Update | The exit `StandbyEnded` | 1.3 |
| `src/device/actor/run.rs:949-970` `Start` | Update | The run-start value of `sends` | 1.2 |
| `src/device/actor/run.rs:1015-1031` `stopped`, `until_stopped` | Update | Two counts | 1.2 |
| `src/device/actor/run.rs:1089-1099` `UntilStop` and the doc of `of` | Update | The phase also ends at a change of `sends` from the run-start value | 1.2 |
| `src/device/actor/run.rs:1129-1139`, `:1241-1245` `exec_run`, `run_command` | Update | Watch `sends` for runs with a stop epoch; the stops at the start of a run in the doc of the new `Start::stops_at_run` | 1.2 |
| `src/device/actor/run.rs:609`, `:787-790` `skip_reason`, `Skip::Disconnect` | None | Still true for `Disconnect` | - |
| `src/device/actor/holds.rs:28` `HoldEnd::stop_run` | Update | Always `false` for the new exit | 1.3 |
| `src/device/actor/holds.rs:4-5` module doc, what the book holds | Update | Add the hold whose run started | 1.3 |
| `docs/ARCHITECTURE.md:582-584` the state of the holds | Update | Add the hold whose run started | 1.3 |
| `src/device/actor/holds.rs:129-143` `HoldBook::end` and its doc ("After this no hold is kept") | Update | The new exit and the started record | 1.3 |
| `src/device/actor/holds.rs:321-331` `HoldExit` | Update | The new variant | 1.3 |
| `src/device/actor/holds.rs:299-303` `Held` epochs | Update | Name the count they compare | 1.3 |
| `src/entities/remote.rs:173-176` what stops a long run | Update | Add `StandbyEnded` for a run that sends | 1.2 |
| `src/device/actor/run.rs` doc of `send_again` | Update | The drop of the retry of a repeat or key hold that `StandbyEnded` ended | 1.7 |
| `docs/ARCHITECTURE.md:676-679` the send once more | Update | One clause for that drop | 1.7 |
| `openspec/specs/command-execution/spec.md:183` "A command that is not sent once more is logged" | Pointer | The ADDED rule names the reason `hold ended`; the line and its level follow this rule | spec delta |
| `src/device/actor/siri.rs:55-58` the wait before the Siri start | None | Ends only at a close | - |
| `src/device/actor/connect.rs:716`, `:744-748` `start_connect`, `want_again` | None | Still true | - |
| `src/device/actor/ctx.rs:34` chained steps and `stop_runs` | None | Still true | - |
| Plain `//` comments of `src/device/actor/mod.rs`, `run.rs` (`:554`, `:587-589`), `holds.rs`, `connect.rs` that name `Disconnect`, standby or the counts | None | They describe `Disconnect`, which stays | - |

Two deltas reword their base only as far as the 500-character limit forces; the meaning stays.
In "Every exit ends a kept hold", "At a disconnect that a Remote asks for while connected"
becomes "At such a disconnect while connected", and "is then dropped" becomes "is dropped". In
"A standby that has ended by the time the driver looks counts as a standby", the example "for
example after it was suspended with the Remote" goes; its first scenario still names it. In "A
requested disconnect ends long remote runs" the base stays as it is; the limit makes its pointer
short, so it names no requirement.

## Goals / Non-Goals

**Goals:**

- A press that wakes the Remote of a suspended driver runs in full: a repeat, a sequence, a held
  button, and a single command that waits behind another.
- A run or a kept hold that sends from before the standby still ends.

**Non-Goals:**

- A standby that the link sees before its end. It keeps `Disconnect`, then `Connect`.
- An exact order between a release and a command. The library has none (Decision 1, (C)).
- A close and a new connect after a suspend (non-goal of `sdk-bump-ae9b67e`, unchanged).

## Decisions

### 1. A distinct message for a release with its wake (option A)

The link's `release` keeps the order of today (`link.rs:185-207`): the wake check comes before
the step that takes the releases as seen, as in `release` today. It takes the wake first
(`woken.woken().now_or_never()`), then the releases so far as seen
(`unwanted.released().now_or_never()`, as `wake` does at `link.rs:201-203`), and then reads
`woken.get()`. With a wake and `woken.get()` true, it calls `position.forget_pair()` (as
`link.rs:187` does for a wake), sends one new message, `DeviceMsg::StandbyEnded`, logs
`[<key>] standby ended before it was seen, ending the runs that send` at debug level, sends no
`Disconnect` and no `Connect`, and returns `true`: the `Connect` of the link stays open, so the
next standby takes the release branch (`link.rs:159`, `if asked`) and sends `Disconnect`.
Otherwise it sends `Disconnect` and returns `false`, as today. A wake with `woken.get()` false
calls no `forget_pair`; this is harmless, because the next wake forgets the pair. The message is
not a flag on `Disconnect`: the two paths share almost nothing (no `want = false`, no count, no
wait, no close).

The actor handles `StandbyEnded`:

- It raises a second stop counter, for runs that send only (see Decision 2). Runs that wait keep
  their epoch.
- It ends the kept hold only when the run of that hold has started (see Decision 3).
- It does not set `want = false`, does not raise `disconnects` or `closes`, and does not close.
  It does not call `stop_reconnect`; the connect for a Remote replaces the wait.
- It then does what `connect_asked` does: start a connect for a Remote (this ends a reconnect
  wait and keeps a running connect, `connect.rs:739`), and read the state again when connected,
  with the same log line `connect asked: reading the state again` (`playing.rs:220`).

Alternatives:

- **(B) A time window**: spare the long runs that were queued less than N ms before the release.
  Rejected. It needs the same split between "waits" and "sends" as A, plus a new bound with no
  good value. On a suspended Remote the clock of Tokio may not count the suspend, so a run from
  before the standby can look new. It gives no better result than A.
- **(C) Ask the library for an order** between a release and a command, for example the count of
  releases when the command was read. This would let the driver keep only commands from after
  the wake. Not a fix the driver can do now (AGENTS.md: a library change is reported). A covers
  the device case without it. The driver does not ask the library now. It asks only if a device
  shows that Decision 4 causes a problem.
- **(D) Leave it.** Rejected: the sim shows it, and the cut comes with code that is not released
  yet. Without a fix, the next release makes a press with repeat or a held button that wakes the
  Remote do nothing, where the release before ran it.
- **(E) Send only `Connect` for a release with its wake.** Rejected: a long run or a held key from
  before the standby would go on after the wake, which breaks "A requested disconnect ends long
  remote runs" and "Every exit ends a kept hold".

### 2. Two stop counts: all long runs, and runs that send

`stop` holds two counts, for example `watch<Stops { all, sends }>` (both `Copy`, no new
allocation). `stop_runs` raises only `all`: every long run watches `all` in each phase, so one raise
ends the runs that wait and the runs that send. `StandbyEnded` raises only `sends`.

- A long run reads `all` when it is queued, as today (`run.rs:544`). Its waits (`run.rs:567`,
  `send_again`) and `skip_reason` compare `all` only.
- `run_command` reads `sends` when the run starts, in the actor. `exec_prepared` and `exec_run`
  stop at a change of `all` (from the queue epoch) or of `sends` (from the run-start value).
  The repeat phase and the key-down phase of a hold run do the same.
- `sends` applies only to runs with a stop epoch (`epoch: Some`, the long remote runs) and to
  the `until_stop` phases of a hold run. A single command (`epoch: None`) never watches it, as it
  never watches `all`: "A single command SHALL NOT be ended". `run_command` builds the stops
  that the run watches at its start with `Start::stops_at_run` (`Option<StopAt>` for the calls,
  `None` for a single command, and `UntilStop::at_start` for the phase), so `exec_run` gets no
  bare counts.

So a run that started to send before `StandbyEnded` stops; a run that still waits, or that waits
to be sent once more, is not touched, and when it starts, it reads the new `sends` value.

Alternative: one counter, and `StandbyEnded` reads it again into each waiting run. Rejected: the
waits are futures that own their epoch; there is no list of them to change.

### 3. A kept hold ends only when its run started

`HoldBook` records the id of the hold whose run has started (`run_command` sees `Start::hold`).
The handler ends the hold through `end_hold` with a new exit, `HoldExit::StandbyEnded`. It acts as
`HoldExit::Disconnect` only when the started id is the kept hold, and it never calls
`stop_runs`; the handler raises `sends` itself, so `HoldEnd::stop_run` is `false` for this exit.
A hold whose begin waits stays kept, and its release from the library ends it later. A seek hold
whose begin has run gets its end queued, as at a `Disconnect`; one whose begin waits keeps its
begin.

A hold run whose first try sent nothing and that waits for `send_again` does not count as started:
the record is cleared when the run goes to `send_again`, and set again when the second try starts.
Reason: nothing was sent, so the hold waits like a hold whose begin waits, and Decision 2 treats a
run that waits to be sent once more the same way. The other choice, to keep the record, would end
the hold that the wake press began when its first try failed on a connection that died in the
suspend.

A repeat or key hold that `StandbyEnded` ends while its first try runs is not sent again when that
try sent nothing: `send_again` drops the retry when the hold is no longer the kept hold and `all`
is still the epoch of the phase (`UntilStop::epoch`). It logs
`[<name>] <command> failed: <error> (hold ended)` at the level of `failure_level`. Reason: the
retry would start after the stop and read the new `sends`, so its repeat or held key would end
only at the next stop of `all`; the release of the library finds no kept hold. The other exits
(release, a new hold, `Disconnect`, close) move `all`. A hold run has no stop epoch, so
`skip_reason` does not drop its retry: it keeps today's path, where the second try sends its first
step and its phase ends at once ("The first step SHALL be sent also when the release or a new
command comes before it"), and a close gives `not sent: the connection closed after the hold of
the button`.

Reason: the key-down and repeat phases of a hold run already end through `sends` (Decision 2).
The book end matters for the end of a seek hold, which is a queued command and not a phase of a
run, and for the hold bookkeeping (the kept hold, its lost ends). It is also the guard when the
release of the library (`end_holds_of` at `enter_standby`) comes late.

The docs to update are in Context, "Texts this change touches".

Alternative: end no hold at `StandbyEnded`. Rejected: a fast forward from before the standby
would run on until the release of the library, which comes in no fixed order.

### 4. Commands that wait from before the standby are sent too

`StandbyEnded` keeps every command and long run that waits, also one that came before the
standby. A voice start that waits from before the standby also goes on. Reason: it cannot be
told from the press that woke the Remote, because the library gives no order between a release
and a command (Decision 1, (C)). The window is small: a new command ends each long run, so a
command waits only for a connect or for a single command. Bound:
`COMMAND_MAX_WAIT` (10 s) by the clock of the driver; the clock may not count a system suspend.
The same holds for another release of the last Remote that the link finds with its end, such as a
quick disconnect and connect, or an unsubscribe and subscribe: the link sees only a release and a
wake, not their cause.

Alternative: drop a waiting command older than a short time (for example 1 s) at `StandbyEnded`.
Rejected: it adds a bound, and because the clock may not count the suspend, it does not close the
gap.

### 5. A running connect goes on at `StandbyEnded`

`StandbyEnded` does not close and does not stop a running connect, in each status. It starts a
connect for a Remote, which ends a reconnect wait and keeps a running connect. Reason: the Remote
is awake, and a command that waits for that connect is sent when it ends. This also covers the
case that `sdk-bump-ae9b67e` left open: a Siri session that waits while the actor is `Connecting`
does not end with `SIRI_CLOSED` at a standby found together with its end, because nothing closes.
The `remote-presence` delta says that this case does not stop a running connect; the
`device-connection` and the other `remote-presence` requirement point to it.

Alternative: close and connect again while not `Connected`, as `Disconnect` and then `Connect`
do. Rejected: the press that waits for that connect is lost again, and the waiting Siri session
ends.

### Bounds

None new. `DISCONNECT_WAIT` does not apply to `StandbyEnded`. `COMMAND_MAX_WAIT` (10 s) still
drops a command that waited too long. The second count wraps as the first does.

## Risks / Trade-offs

Failure Mode Analysis (standby and wake, actor lifecycle):

- [The wake press reached `run_command` before `StandbyEnded`] → It counts as a run that sends
  and is still cut (`<command> stopped`). This needs at least two passes of the actor loop between
  the command and the link message (`ctx.rs:21`); the sim did not show it. Not handled further
  until a device shows it (ADR 0019); the sim step finds it (`RUN_CUT` has `SEND_STOPPED`).
- [A command from before the standby still waits at the suspend] → It is sent after the wake.
  Bounded by `COMMAND_MAX_WAIT`, but the clock may not count a system suspend. Accepted:
  Decision 4.
- [A long run from before the standby still waits, for example behind a single command] → It
  is sent after the wake. Same bound and decision as above.
- [A connect runs or a reconnect waits at `StandbyEnded`, for example after a lost connection] →
  The connect goes on, or starts at once; nothing closes (Decision 5). A Siri session that waits
  while `Connecting` goes on, so the `SIRI_CLOSED` case that `sdk-bump-ae9b67e` left open does not
  occur for a standby found together with its end.
- [A Siri session runs from before the standby] → It goes on until its audio timeout
  (`SIRI_AUDIO_TIMEOUT`, 10 s) or the endpoint: `StandbyEnded` closes nothing, and the library does
  not end voice at `enter_standby`. Accepted: `drop_siri` at `StandbyEnded` would also drop a wake
  press that is itself a voice start.
- [A connection that died in the suspend] → As today: the state read (`refresh`) or the next
  command finds it, and the reconnect rules apply. `StandbyEnded` does not hide it.
- [A second standby comes before the actor handles `StandbyEnded`] → The link sees a new release
  in the next turn of its select and sends `Disconnect`, which stops everything as today.
- [`StandbyEnded` while `AuthError`] → `connect_asked` behavior: a connect for a Remote after a
  pairing error tries again, as `Connect` does today.
- [The device is removed or the actor stops between the messages] → `StandbyEnded` goes to a
  closed mailbox and is dropped, as `Disconnect` is today. `Stop` ends the kept hold with
  `HoldExit::Stop` as before.
- [`StandbyEnded` during the wait of an earlier `Disconnect`] → The link sends `StandbyEnded` only
  after a `Connect` of its own, which came after that `Disconnect`. Also without that `Connect`,
  the connect for a Remote sets `want` (`connect.rs:719-724`, `want_again` while connected), so
  the wait does not close. Task 1.8 covers it. With a configuration that changed in that wait,
  `want_again` calls `reconnect_for_config` (`connect.rs:751-753`), which raises `disconnects` and
  `closes`: the wake press and a waiting Siri session are dropped. Accepted: a `Connect` does the
  same.
- [A second standby and wake come between the wake check and the step that takes the releases as
  seen] → The release is taken as seen, `woken.get()` is true, and `StandbyEnded` is right. The
  second wake, and any wake that is counted before the next turn, is handled in the next turn of
  the select and sends one more `Connect`, which reads the state again. A release after that step
  is counted, and the next turn sends `Disconnect`; its wake then sends `Connect`. The other
  order (releases first) is wrong: a second pair between the steps lets the wake check take both
  wakes, the next turn sends `Disconnect` with no `Connect`
  after it, and the device stays closed while the Remote is awake.
- [A release with a wake while the link has no open `Connect`] → The release branch does not run
  (`asked` is false), as today.

Trade-off: the link and the actor get one more path for a standby. The rest of the standby rules
stay on one path (`Disconnect`).

## Migration Plan

- Verification: unit tests with the default features (tasks.md, 1.3, 1.5 to 1.10, 2.2 and
  2.3). Each fails without the fix, as tasks.md names. The allocation tests (`alloc_`) must keep
  passing: the command path is a hot path, and the change adds no allocation.
- remote-sim against a real Apple TV, after the full check set: `--only suspended_wake` must
  pass; `--only quick_wake,siri_suspended,standby` must still pass (tasks.md, 3.5; needs the
  maintainer's approval). The sim builds the driver with the default features.
- Real Remote: folded into task 3.5 of `sdk-bump-ae9b67e` (a held button that wakes the Remote
  keeps its repeat), which runs in task 7.6 of `ratv-siri-asleep-and-endpoint`.
- Nothing to migrate: no stored data changes.
- Archive order: `ratv-siri-asleep-and-endpoint`, then `sdk-bump-ae9b67e`, then this change. The
  `remote-presence` delta modifies the requirement "A standby that has ended by the time the
  driver looks counts as a standby", which `sdk-bump-ae9b67e` adds; archive refuses it before.
  The `command-execution` deltas do not overlap with the delta of `sdk-bump-ae9b67e` (it adds
  only "A 503 answer names why the device cannot be used"). No other open change has a
  `device-connection` delta.

## Open Questions

None. The maintainer decided the former questions: Decisions 4 and 5 and the library note in
Decision 1, (C).
