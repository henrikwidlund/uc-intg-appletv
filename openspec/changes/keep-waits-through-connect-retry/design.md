# Design

## Context

Current State Analysis, measured at commit `c9382ff` (`main`). See proposal.md - Why for the
motivation.

The session and its wait (`src/device/actor/siri.rs`):

- `:41-46` `SiriSession` holds the session id and the shared `SiriFlags`. The actor has one
  session in `siri` (`mod.rs:313`) and the flags of each running session future in
  `siri_running` (`mod.rs:317`).
- `:90-98` `SiriFlags::let_go` sets the flag of the reason and calls `Notify::notify_one`
  (`:97`). When no task waits, Tokio stores one permit; the next `notified()` takes it at once.
- `:153-165` `SiriDrop`. The doc of `Done` (`:160-164`) says that a session that waits for the
  connect or for the session before goes on to the start of Siri.
- `:185-189` `drop_siri` takes `siri` and calls `let_go`. Callers: `close` (`mod.rs:556`,
  `Done`), `new_siri_session` (`:210`, `Replaced`), the end of the session future (`:304`,
  `Done`), `voice_abort` (`:676`, `Aborted`).
- `:226-312` `voice_start`. It reads `running_connect()` (`:246`), makes the session (`:253`) and
  spawns `connect_ended(connecting, join_wait)` (`:296`). Its continuation runs the session future
  `fut(act.tv.clone())`. The future asks `no_start_after_wait` (`:264`, `:106-111`): only a change
  of `closes` (`mod.rs:278-283`), a replace or an abort stop the start.
- `:354-416` `relay_audio`: a `biased` select takes `let_go` first (`:366-377`). A stored permit
  closes the queue at the first poll. `mpsc::Receiver::close` keeps the chunks that are already in
  the queue, so the permit drops audio only when the queue is empty at that poll. The queue is
  empty at that poll in the real flow, because the Remote sends audio only after `Ready`, which the
  future sends just before `relay_audio`. The session then ends with `Sent(0)` or with
  `SiriNoAudio` from `finish`; both give `No audio from the Remote` (`siri_result`, `:621-627`).
- `:516-583` `start_awake`: after `SiriAsleep`, a `biased` select takes `let_go` first
  (`:548-553`). A stored permit gives `Wake::LetGo`, no wake key is sent, and the session ends
  with `StartClosed`, which gives `SIRI_CLOSED` (`:562-567`, `:611-614`).

The connect (`src/device/actor/connect.rs`, `reconnect.rs`):

- `connect.rs:63-73` `running_connect`: a wait while `tv` is `None` and the status is
  `Connecting`, or while MRP joins. `:65-66`: the wait goes on over quick retries.
- `connect.rs:1198-1222` `connect_ended`: waits until the status is not `Connecting` (`:1207`),
  then for the MRP join, all in one `CONNECT_WAIT` (10 s, `mod.rs:79`, `:1221`). The status is a
  `watch`; two changes in one handler (`Disconnected`, then `Connecting`) are seen as the last one.
- `connect.rs:739-742` `start_connect_for_remote` (from `DeviceMsg::Connect` and
  `DeviceMsg::StandbyEnded`: `connect_asked` calls it at `mod.rs:815`, and `standby_ended` calls
  `connect_asked` at `mod.rs:830`) calls `reconnect.rs:69-75` `remote_asked`, which sets `at_once`
  while a connect runs. A voice start uses `connect_for_command` and does not set it.
- `connect.rs:209-220` `connect_failed`: with `take_at_once()` (`reconnect.rs:111-115`) it calls
  `lost_connection` (`:215`) and `connect_anew` (`:216`) in one handler.
- `connect.rs:563-574` `lost_connection`: with `want`, `close` and `Disconnected`; else
  `disconnect`.
- `mod.rs:547-580` `close`: `drop_siri(SiriDrop::Done)` at `:556`. It does not count in `closes`.

The bug, step by step: a connect A runs, `VoiceStart` makes a session that waits for it, a
`Connect` or `StandbyEnded` sets `at_once`, A fails (not the pairing, not a network error inside
the fast retry window). `close` lets go of the session: `siri` is `None`, and a permit is stored.
`connect_anew` sets `Connecting` again, so `connect_ended` goes on to connect B. `closes` did not
change, so the session may start after B. Awake Apple TV: `relay_audio` takes the permit,
`No audio from the Remote`. Sleeping Apple TV: `start_awake` takes it, `SIRI_CLOSED` with the
connection up.

The same root, with the MRP join: a session waits for the join, then `reconnect_now`
(`connect.rs:603-610`) closes and connects again. Here `close` ends the join, so `connect_ended`
ends and the future runs with `tv` `None`: the session ends with `Apple TV is not connected`.
The stored permit is never taken. This needs `command_timed_out` (`:691-713`, three timeouts in
60 s) inside the join right after a connect: `on_connected` clears the timeouts
(`connect.rs:278`), and a loss in the join is not stable, so `all_protocols_closed` takes
`attempt_failed`, not `reconnect_now`. See Decision 5.

Tests today: `waiting_voice_start_goes_on_when_the_connect_ends` (`siri.rs:772`) uses a plain
failed connect. `waiting_voice_start_goes_on_at_a_standby_end` (`siri.rs:841`) already runs the
at-once path: `StandbyEnded` sets `at_once`, `Step::ConnectFailed` closes and starts connect B to
the test address `192.0.2.6` (TEST-NET-1, `config_store.rs:605`), which does real network IO and
fails. The session then ends with `Apple TV is not connected` before and after this change, so
the test does not see the bug: it checks only the text, and the stored permit is never taken
because the future runs with no `tv`. `connect_asked_during_a_connect_retries_at_once`
(`connect.rs:1425`) has no session. The tests have no fake `AppleTv` handle; `relay_audio` and
`start_awake` have fakes (`FakeSiri`, `siri.rs:1046`; `FakeTv`, `:1468`; helpers `relay_with`
`:1177`, `wake` `:1563`, `is_notified` `:1377`, `aborted_session_ends_once` `:922`).

The same root for a held button (press-and-hold on, `src/device/actor/holds.rs`, `run.rs`):

- `run.rs:77-99` `queue_command` starts the connect for the command (`connect_for_command`), then
  gives the begin a hold id (`HoldBook::new_hold`, `holds.rs:117-121`). `run.rs:149-183` `hold`
  keeps the hold (`HoldBook::keep`, `holds.rs:153-156`): `Held::Seek`, `Held::Repeat` or
  `Held::Key`. `run.rs:534-622` `start_run`: the begin waits with `connect_ended` and then for the
  command lock; its continuation asks `skip_reason` (`run.rs:630-642`).
- `mod.rs:555` `close` calls `end_hold(HoldExit::Close)` (`run.rs:288-302`, doc `:210-287`).
  `holds.rs:177-226` `HoldBook::end` at `Close` sets `dropped_holds = last_hold`, moves the seek
  ends that wait behind their begin (`queued`) into the lost ends, adds the end of a kept key or
  seek hold to the lost ends, and gives `stop_run` for a kept repeat or key hold, which raises
  `Stops::all`.
- So at the at-once `connect_failed`, the begin is skipped when its wait ends after connect B:
  `is_dropped` gives `Skip::HoldDropped`, logged as
  `not sent: the connection closed after the hold of the button` (`run.rs:841`). For a repeat or
  key hold, the close also raises the stop count, which would end the repeat or the held key of its
  run. A held volume button sends nothing, a held NEXT button starts no fast forward, a held key
  does not go down.
- A command that waits goes on with connect B: it reads `disconnects` (`skip_reason`), which a
  failed connect does not raise.
- `connect.rs:209-220`: in the at-once branch `want` is true, so `lost_connection` takes `close`.
  Connect A had no handle (`tv` is `None` while a connect runs), and every earlier connection
  ended with a close that dropped the holds up to then. So at this close, no begin of a hold with
  an id above `dropped_holds` has been sent. `run_command` marks a run of a hold as started
  (`run.rs:1387-1389`) also with no handle, but during connect A it does not run: the begin's wait
  ends only when the status leaves `Connecting` or at its 10 s deadline, and at that deadline
  `skip_reason` (`run.rs:630-642`) skips the begin as `Skip::TooLate` before `run_command`, because
  `start.queued` (set in `start_run`, `run.rs:534-622`) is older than the deadline, which starts two
  passes later (`ctx.rs:21`). So the kept run never counts as started at this close. This holds
  in real time, where the deadline comes after `start.queued`. In a test with `start_paused`, both
  instants can be equal, and `elapsed() > COMMAND_MAX_WAIT` is then false; no planned test reaches
  the deadline.
- `HoldExit::StandbyEnded` (`holds.rs:360-383`, open change `release-with-wake-keeps-commands`)
  already has the rule "ends the kept hold only when its run has started"
  (`holds.rs:185-187`, `kept_run_started` `:145-150`).

Tests today: `run_of_a_hold_is_not_sent_after_a_failed_connect` (`run.rs:3341`) uses a plain failed
connect (no `at_once`) and stays. `close_drops_the_hold_and_stops_its_repeat_or_key`
(`run.rs:3240`) and `run_of_a_hold_is_not_sent_after_a_close_while_it_waited` (`run.rs:3434`)
use `Step::Close` and stay. `end_hold_per_exit_and_kind` (`holds.rs:678`) and the property model
(`holds.rs:1121` and later, exits at `:1216-1219`, `end` at `:1287`) cover each exit. No test runs
a hold through the at-once path.

The bug is in `v0.0.4-pre05` for the awake Apple TV (`git show v0.0.4-pre05:` has the same
`let_go`, the same `relay_audio` select and `take_at_once`). The wake of a sleeping Apple TV
(`9bb7750`) is not released. The hold case is in `v0.0.4-pre05` too (`close` calls
`end_hold(HoldExit::Close)` there, `mod.rs:539`).

### Texts this change touches

One sweep over every spec in `openspec/specs/` and every delta in `openspec/changes/*/specs/`
(not the archive), for texts about a session or command that waits for the connect, a close or a
closed connection before a start, a failed connect, a connect again at once, `SIRI_CLOSED`,
`SERVICE_UNAVAILABLE`, "not connected" and the text of a missing connection. A second sweep over
the same files for "hold", "held" and "begin" (190 lines, of which 72 also name a close, a
failure, a connect, a wait, an exit, a loss, a drop, a standby or an end) adds the hold rows. Each
hit that names one of these is a row; hits that use "at once", "not connected" or "hold" for
something else (setup, logging, artwork, browse, a protocol that is missing, a channel that holds
values, the actor that holds the connection, the simple command lists) need nothing.

A third sweep covers the code docs and comments (`///`, `//!`, `//`, also of tests) of
`src/device/actor/{siri,holds,run,mod,connect,reconnect}.rs` and the lines of
`docs/ARCHITECTURE.md`, for "close", "closed", "closes", "dropped" and "drop": 208 hits (siri.rs
48, run.rs 44, mod.rs 27, holds.rs 26, connect.rs 22, reconnect.rs 1, ARCHITECTURE.md 40). Each
hit that says what a close does to a hold, a hold begin, a seek end, a lost end, a stop, a Siri
session or a wait is a row below. The others (protocol closes, handles, the WebSocket, artwork,
config fields, queues of audio, dropped commands of a full queue) need nothing.

| Path:line | Change | Task |
| --- | --- | --- |
| `src/device/actor/siri.rs:41-46` `SiriSession` | The new field and its doc | 1.1 |
| `src/device/actor/siri.rs:160-164` doc of `SiriDrop::Done` | A close keeps a session that waits for the connect; a session after that wait goes on as written | 1.3 |
| `src/device/actor/siri.rs:181-184` doc of `drop_siri` | "Every path that ends or replaces the session calls this" no longer holds at actor stop: `stopped` → `close` (`mod.rs:741`) keeps a `Waits` session, which ends with the actor. Say that a session that waits for the connect ends with the actor without this call | 1.3 |
| `src/device/actor/siri.rs:245` comment in `voice_start` | Siri starts when the connect, or the connect at once after it, has ended | 1.3 |
| `src/device/actor/mod.rs:546` doc of `close` | Names the kept session | 1.2 |
| `src/device/actor/mod.rs:278-283` doc of `closes` | Stays true | - |
| `docs/ARCHITECTURE.md:779-786` the close before the Siri start | One sentence for the kept session | 1.3 |
| `src/device/actor/connect.rs:63-66` doc of `running_connect` | Add the connect at once after a Remote ask, next to the quick retries | 1.3 |
| `openspec/specs/siri-voice/spec.md:106-115` "A session needs a connection" ("Siri SHALL start when the connect has ended") | Stays true: the ADDED text says that only the last of the connects that follow at once counts | - |
| `openspec/specs/siri-voice/spec.md:121-122`, `:135-140` "A session without its protocol has fixed texts" ("When the connect that the session waits for fails, the text SHALL be that of a missing connection") | Stays true: only the last connect counts, so a connect that the driver retries at once is not that connect | - |
| `openspec/specs/siri-voice/spec.md:142-147` "Siri mode" (MRP only waits for MRP at most 10 s) | Stays true: the join wait of connect B is in the same 10 s | - |
| `openspec/specs/siri-voice/spec.md:153-158` "Error texts of a session" (`SERVICE_UNAVAILABLE` when the connection closes while the session waits for the connect) | Stays true: the ADDED text says that a failed connect that the driver retries at once does not end the session; that is a failed connect, not a close of a connection. A requested disconnect, a new configuration and a close while Siri starts still end it with this code | - |
| `openspec/specs/siri-voice/spec.md:165-174` scenarios of a close during and after the start | Stays true: a session past its wait is let go at a close as today | - |
| `openspec/specs/siri-voice/spec.md:210-220` "A close before the Siri start has its own text" | Stays true, no MODIFIED: a failed connect is no closed connection, and the ADDED text says that a connect that the driver retries at once does not end the session. A requested disconnect and a new configuration still give this text (scenario `:216-220`) | - |
| `openspec/changes/ratv-siri-asleep-and-endpoint/specs/siri-voice/spec.md:51-75` MODIFIED "Error texts of a session" | Stays true, for the reason of `:153-158` | - |
| same file `:77-89` MODIFIED "A close before the Siri start has its own text" | Stays true, for the reason of `:210-220` | - |
| same file `:91-112` ADDED "Siri wakes a sleeping Apple TV" | Needed by the scenario "The Apple TV sleeps": archive after that change (Migration Plan) | - |
| same file `:114-139` ADDED "A session that ends during the wake does not start Siri" | Stays true: a session in the wake is past its connect wait and is let go at a close as today | - |
| `openspec/changes/sdk-bump-ae9b67e/specs/siri-voice/spec.md:5-25` MODIFIED "A close before the Siri start has its own text" | Stays true, for the reason of `:210-220`; its connect in the wait of a disconnect is not changed | - |
| `openspec/changes/sdk-bump-ae9b67e/specs/remote-presence/spec.md:5-29` ADDED standby found with its end, voice scenario | Stays true: the scenario has no failed connect | - |
| `openspec/changes/release-with-wake-keeps-commands/specs/remote-presence/spec.md` MODIFIED "A standby that has ended by the time the driver looks counts as a standby" ("SHALL let a waiting voice session go on") | Stays true, and now also holds when the running connect then fails and the driver connects at once | - |
| `openspec/specs/device-connection/spec.md:213-223` "A Remote that asks during a connect gets a connect at once" | Stays true: this change relies on it; it is not changed | - |
| `openspec/specs/device-connection/spec.md:134-148` "A failed connect plans the next connect" | Stays true: a plain failed connect ends the wait of the session with the text of a missing connection | - |
| `openspec/specs/device-connection/spec.md:160-185` stable loss and three timeouts connect again at once | Stays true: a waiting session there can only wait for the MRP join (Decision 5) | - |
| `openspec/specs/device-connection/spec.md:186-196` new configuration ("Siri starts that wait from before the change are dropped") | Stays true: `closes` changes, `SIRI_CLOSED` | - |
| `openspec/specs/device-connection/spec.md:198-211` network not ready | Stays true: no close, the session waits | - |
| `openspec/specs/device-connection/spec.md:64-96` Companion first, MRP join, 0.5 s join wait | Stays true: connect B has the same join wait | - |
| `openspec/specs/device-connection/spec.md:120-132` a Remote use ends the reconnect wait | Stays true: no Siri text | - |
| `openspec/specs/remote-presence/spec.md:56-62` availability after a failed connect | Stays true: the entities follow the status; the session is not an entity state | - |
| `openspec/specs/command-execution/spec.md:54-55`, `:81`, `:156-197`, `:208-219`, `:230-236`, `:285-299` commands that wait for the connect and the text `Apple TV is not connected` | Stays true: commands are not changed (Non-Goals) | - |
| `openspec/changes/release-with-wake-keeps-commands/specs/command-execution/spec.md:50` commands that wait at a standby with its end | Stays true: commands are not changed | - |
| `src/device/actor/holds.rs:360-383` `HoldExit` | A new variant `ConnectRetry` with its doc | 2.1 |
| `src/device/actor/holds.rs:158-176` doc of `HoldBook::end` | One line for `ConnectRetry` | 2.1 |
| `src/device/actor/holds.rs:115-116` doc of `new_hold` ("the close drops the ids up to then") | Stays true: `connect_for_command` closes only through `Close` | - |
| `src/device/actor/holds.rs:122` doc of `is_dropped` ("Whether a close came after the hold `id` started") | Needs a change: a close at `ConnectRetry` came, but the hold is not dropped. Say "a close that drops the holds" | 2.1 |
| `src/device/actor/holds.rs:48-52` doc of `started` ("The kept hold ends at `HoldExit::StandbyEnded` only when this is its id") | Add `HoldExit::ConnectRetry` | 2.1 |
| `src/device/actor/holds.rs:54-55` doc of `dropped_holds` ("at the last close of the connection") | Needs a change: not changed at `ConnectRetry` when the run has not started | 2.1 |
| `src/device/actor/holds.rs:57-68` doc of `lost` ("or the connection closed while a key hold or seek hold was kept", "except at a close") | Needs a change: a close at `ConnectRetry` adds no end when the run has not started | 2.1 |
| `src/device/actor/holds.rs:70-72` doc of `queued` ("A close or a stop moves them into `Self::lost`") | Needs a change: not a close at `ConnectRetry` when the run has not started | 2.1 |
| `src/device/actor/holds.rs:161-163` doc of `end` ("After this no hold is kept, except at `HoldExit::StandbyEnded` ...") | Add `HoldExit::ConnectRetry` | 2.1 |
| `src/device/actor/holds.rs:209-211` comment in the `Close` arm of `end` ("the handle is dropped right after") | Stays true: the fallback of `ConnectRetry` has no handle either | - |
| `src/device/actor/holds.rs:225-228` doc of `seek_end_waited` ("After a close that dropped the hold") | Stays true: it names a close that dropped | - |
| `src/device/actor/holds.rs:373-377` doc of `HoldExit::Close` ("it is lost, a `Disconnect` comes while a connect runs, or a new configuration needs a reconnect") | Needs a change: it does not name a plain failed connect, which also closes with `Close`; add it, and say that a failed connect that the driver retries at once uses `ConnectRetry` | 2.1 |
| `src/device/actor/holds.rs:586` ("a close took it") | Stays true: only `Close`, `Stop` and the fallback take it | - |
| `src/device/actor/holds.rs:670-676` doc of `end_hold_per_exit_and_kind` ("Each exit but `StandbyEnded` ends each kind of kept hold") | Needs a change: also but `ConnectRetry`, see the tests of task 2.6 | 2.1 |
| `src/device/actor/holds.rs:742-743` doc of `end_hold_without_a_hold_ends_nothing` ("A close or a stop still drops the ids") | Stays true: `ConnectRetry` is not a `Close`; the test lists it (task 2.6) | - |
| `src/device/actor/holds.rs:823-824`, `:885`, `:903` test docs of a close | Stays true: they use `HoldExit::Close` | - |
| `src/device/actor/holds.rs:1133-1134`, `:1148`, `:1450`, `:1518` model docs of a close by the connect for a command and of dropped holds | Stays true: that close is `Close` | - |
| `src/device/actor/holds.rs:1624` comment ("A seek end reaches the lost ends only after it waited, at a close or a stop") | Needs a change: also at the fallback of `ConnectRetry` | 2.1 |
| `src/device/actor/run.rs:93` comment ("which can close an old connection first") | Stays true | - |
| `src/device/actor/run.rs:101-108` doc of `stop_runs` ("a close of the connection with a repeat hold or a key hold kept") | Needs a change: not a close at `ConnectRetry` while the run of the hold has not started | 2.2 |
| `src/device/actor/run.rs:233` doc of `end_hold` ("can come after the close") | Stays true | - |
| `src/device/actor/run.rs:309-310` doc of `queue_seek_end` ("After a close it is already there") | Needs a change: not after a close at `ConnectRetry`; the end stays in `queued` | 2.2 |
| `src/device/actor/run.rs:360`, `:379` docs of the lost ends ("the connection closed", "at a close") | Stays true: the adds at a close are those of `Close` and its fallback | - |
| `src/device/actor/run.rs:645` doc of `send_again` | Stays true | - |
| `src/device/actor/run.rs:730-732` comment ("the connection of the hold closed") | Stays true: it names `Skip::HoldDropped`, which a close at `ConnectRetry` does not give | - |
| `src/device/actor/run.rs:825-826` doc of `Skip::HoldDropped` ("the connection closed after the hold started") | Needs a change: a close that drops the holds came; not a close at `ConnectRetry` | 2.2 |
| `src/device/actor/run.rs:1108-1110` doc of `stopped` ("a close of the connection with such a hold kept") | Needs a change, as at `:101-108` | 2.2 |
| `src/device/actor/run.rs:1794`, `:1816`, `:1938`, `:2167`, `:2232-2233`, `:2248`, `:3237`, `:3310`, `:3320`, `:3431`, `:3446`, `:3463`, `:3502`, `:3507`, `:3533`, `:3564`, `:3752-3754`, `:3802-3803`, `:4579` test docs and comments of a close | Stays true: they use `Step::Close`, a `Disconnect` or `HoldExit::Close` | - |
| `src/device/actor/mod.rs:66-74` docs of the command wait limits | Stays true | - |
| `src/device/actor/mod.rs:138`, `:140` "Only `AppleTvActor::close` stops it" | Needs a change: name `close_for`, which has the body of `close` | 2.2 |
| `src/device/actor/mod.rs:278-283` doc of `closes` | Stays true | - |
| `src/device/actor/mod.rs:290-292` doc of the wake rule writes at a close | Stays true | - |
| `src/device/actor/mod.rs:737-739` comments in `stopped` | Stays true: `Stop`, then `close` | - |
| `src/device/actor/mod.rs:845`, `:851` comments in `disconnect_asked` | Stays true | - |
| `src/device/actor/mod.rs:877` doc of `disconnect` | Stays true | - |
| `src/device/actor/reconnect.rs:137` doc of `connect_stopped` ("The connection closed (`close`)") | Stays true: `close_for` calls it | - |
| `src/device/actor/connect.rs:112-114` doc of `connect_now` ("Only `Self::close` stops the connect") | Needs a change: name `close_for` | 2.2 |
| `src/device/actor/connect.rs:150` comment on the dropped handle | Stays true | - |
| `src/device/actor/connect.rs:1397`, `:1495`, `:1509` test docs ("Only `close` stops a running connect") | Stays true | - |
| `src/device/actor/siri.rs:29-32` doc of `SIRI_CLOSED` | Stays true: a failed connect is no closed connection | - |
| `src/device/actor/siri.rs:53-56` doc of `SiriFlags::closed` | Stays true: `closes` is not changed | - |
| `src/device/actor/siri.rs:141-142` doc of `SiriRun::StartClosed` | Stays true: a session past its wait | - |
| `src/device/actor/siri.rs:237-239` comment in `voice_start` (a close for a `Disconnect` or a new configuration) | Stays true | - |
| `src/device/actor/siri.rs:561` comment ("A let go with no reason for `no_start`: the connection closed") | Stays true: a close lets go only of a session past its wait | - |
| `src/device/actor/siri.rs:794`, `:824`, `:838`, `:856`, `:904`, `:968`, `:1201-1202`, `:1224`, `:1250`, `:1560`, `:1701`, `:1721-1722`, `:1752-1753`, `:1777`, `:1819`, `:1857`, `:2022`, `:2038-2039` test docs of a close | Stays true: they test a close of a session past its wait, a `Disconnect`, a new configuration or a close of the start | - |
| `docs/ARCHITECTURE.md:397` a standby found with its end closes nothing | Stays true | - |
| `docs/ARCHITECTURE.md:565`, `:574` a close ends the held key or the repeat of a run | Stays true: that run has started, so it has a handle, and the close is `Close` | - |
| `docs/ARCHITECTURE.md:589` the release can come after the close | Stays true | - |
| `docs/ARCHITECTURE.md:619-621` lost ends at a close with a key or seek hold kept | Needs a change: not at a failed connect that the driver retries at once | 2.3 |
| `docs/ARCHITECTURE.md:655` adds except at a close | Stays true | - |
| `docs/ARCHITECTURE.md:762-763` a close ends the wake wait | Stays true: a session in the wake is past its connect wait | - |
| `src/device/actor/run.rs:210-287` doc of `end_hold` | A paragraph for `ConnectRetry`; the paragraph of the close names the at-once failed connect as the case that keeps a hold whose run has not started | 2.2 |
| `src/device/actor/run.rs:145-148` doc of `hold` ("the run is not sent after a close of the connection") | Add: except a close at a failed connect that the driver retries at once | 2.2 |
| `src/device/actor/mod.rs:546` doc of `close` | Names `close_for`, see Decision 6 | 2.2 |
| `src/device/actor/connect.rs:205-208` doc of `connect_failed` | Says that the waiting holds stay | 2.2 |
| `src/device/actor/connect.rs:557-562` doc of `lost_connection` | Names the `CloseKind` that it passes on; the doc of `lost_connection_for` says that without `want` it goes to `disconnect`, which uses `Close` and ignores `kind` | 2.2 |
| `docs/ARCHITECTURE.md:577-583` the list of the exits of a kept hold | Add the close at a failed connect that the driver retries at once | 2.3 |
| `docs/ARCHITECTURE.md:600-605` "When the connection closes, the actor forgets the hold" | One sentence: not at a failed connect that the driver retries at once, while no run of a hold has started | 2.3 |
| `openspec/specs/press-and-hold/spec.md:93-101` "A hold begin is not sent after a close" | MODIFIED (owner, 2026-12-26): two sentences added to the description (498 chars): the definition of a connect that the driver retries at once, and that it is no such close, so the begin is sent after the next connect within 10 s of the hold. The existing scenario stays; the four scenarios of this case are added. A plain failed connect, a lost connection, a pairing error, a requested disconnect and a new configuration still drop the begin with this line (scenario "The next connect fails too"). No other open change modifies it | spec delta |
| `openspec/specs/press-and-hold/spec.md:78-91` "Every exit ends a kept hold" ("when the connection closes") | Not changed: the text that `release-with-wake-keeps-commands` sets has 496 of 500 characters, so a scope does not fit (Open Questions, answered). The hold still ends at its release; "A hold begin is not sent after a close" says that the retry at once is no close | - |
| `openspec/changes/release-with-wake-keeps-commands/specs/press-and-hold/spec.md:5-19` MODIFIED "Every exit ends a kept hold" | Not changed, as for `:78-91`. No conflict: the two changes modify different requirements. This change archives after it (Migration Plan) | - |
| `openspec/specs/press-and-hold/spec.md:38-46` a held seek ("The end SHALL be sent after the begin, SHALL never be skipped") | Stays true: the seek end that waits behind its begin stays in `queued` at `ConnectRetry`, so it is sent after the begin on connect B. With `Close`, it would go into the lost ends | - |
| `openspec/specs/press-and-hold/spec.md:48-58` a held volume or skip button ("The repeat SHALL end ... when the connection closes") | Stays true: no repeat runs while connect A runs | - |
| `openspec/specs/press-and-hold/spec.md:103-111` the library release | Stays true: a release during connect B ends the kept hold, as during any connect | - |
| `openspec/specs/press-and-hold/spec.md:113-122` lost ends ("at the next connect") | Stays true: the lost ends from before connect A stay and go out at connect B | - |
| `openspec/specs/press-and-hold/spec.md:124-153` known limit, Back and Home ends, kept ends at the stop | Stays true: not changed | - |
| `openspec/specs/press-and-hold/spec.md:155-200` held media player commands | Stays true: they use the same holds, so the fix covers them | - |
| `openspec/specs/command-execution/spec.md:80-84`, `:170-174` holds have their own queue rule and their own skip reason | Stays true | - |
| `openspec/specs/command-execution/spec.md:108` long runs with a hold | Stays true | - |
| `openspec/specs/driver-runtime/spec.md:106-107` the actor stop ends what a held button left running | Stays true: `Stop` is not changed | - |
| `openspec/specs/remote-entity/spec.md:154-165` the `hold` of `send_cmd` | Stays true: it is a long run, not a kept hold; it reads `disconnects` | - |
| `openspec/changes/release-with-wake-keeps-commands/specs/command-execution/spec.md:47-81` ADDED "A standby found with its end keeps the commands that wait" ("SHALL send each ... hold begin that waits for the connect") | Stays true, and now also holds when the running connect then fails and the driver connects at once: today that close drops the begin | - |
| `openspec/changes/release-with-wake-keeps-commands/specs/remote-presence/spec.md:16-29`, `openspec/changes/sdk-bump-ae9b67e/specs/remote-presence/spec.md:5-15` held buttons at a standby found with its end | Stays true: no failed connect in them | - |

## Goals / Non-Goals

**Goals:**

- A voice session that waits for a connect starts Siri on the connect that the driver starts at
  once after that connect failed, and gets its audio.
- Every other way that ends a waiting session gives the same result as today.
- A hold whose begin waits for a connect keeps its hold through a failed connect that the driver
  retries at once: the begin is sent on the next connect, and the release ends the hold.
- Every other exit of a hold gives the same result as today.

**Non-Goals:**

- The MRP join case of Context (Decision 5).
- A session that waits for the session before (`siri_lock`) at a close: it is past the connect
  wait and is let go as today.
- Commands. They do not end at `close`; they read `disconnects` and already go on with the next
  connect.
- A hold begin at a plain failed connect, at a lost connection, at a pairing error and in the MRP
  join case: it is dropped as today. For a plain failed connect, a lost connection and a pairing
  error, see Decision 6, Alternatives, first item; for the MRP join case, Decision 5.

## Decisions

### 1. `close` keeps a session that waits for the connect

`close` calls `drop_siri(SiriDrop::Done)` only when the session does not wait for the connect.
A kept session stays in `siri`, so `voice_abort` and `new_siri_session` find it and let go of
it as today, and the end of its future drops it (`siri.rs:299-305`). No permit is stored for it,
so `relay_audio` and `start_awake` work on the next connect. This is the behavior that the doc of
`SiriDrop::Done` already describes. The doc of `running_connect` (`connect.rs:65-66`) names only
the quick retries while the network is not ready; task 1.3 adds the connect at once after a Remote
ask.

Alternatives (rejected before this design):

- **(A)** End the session as `SIRI_CLOSED` after its wait. The user would have to press again,
  although the next connect can work.
- **(C)** Clear the permit before the start. It keeps a session that the actor has let go of: a
  `VoiceAbort` then takes the path for a session that the actor let go of, and the actor no
  longer knows the session that runs.

### 2. How the actor knows that the session waits for the connect

A two-value enum, `ConnectStage { Waits, Past }`: the session waits for the connect (or the MRP
join), or it is past that wait. The name says what it describes; a session that is `Past` can
still wait for `siri_lock` or for the wake. The name is free in `src/` (`ConnectWait` is taken by
the struct at `connect.rs:57`). `new_siri_session` gets it as a new parameter, so a call reads
`new_siri_session(token, id, ConnectStage::Past)` and not a bare `false`. `voice_start` passes
`Waits` when `connecting.is_some()`, else `Past`. The session keeps the same enum in a field
(not a `bool`), so the parameter and the field have one meaning. The continuation of
`connect_ended` sets it to `Past` for its own session (`Arc::ptr_eq` on the flags, as at
`:299-302`) before it runs the session future, in one method, for example
`siri_connect_wait_ended`. Only the actor reads and writes it: no atomic, no allocation (the enum
is `Copy`, one byte). The field and the enum stay private to `siri.rs`: `close` asks one method,
for example `SiriSession::waits_for_connect() -> bool` used by an actor method such as
`drop_siri_at_close`, so `close` makes one call and does not read the field.

Alternatives:

- **The status at the close** (`Connecting` and no `tv`, or the join). Rejected: a session can be
  past its wait (it waits for `siri_lock`, or wakes the Apple TV) while the status says
  `Connecting`, and the status changes in the same handler as the close.
- **An `AtomicBool` in `SiriFlags`, set by the future.** Rejected: the continuation already runs
  in the actor; a shared flag adds a second writer for no gain.
- **Ask `Ctx` whether the spawned wait still runs.** Rejected: `Ctx` has no such query, and the
  handle of the wait is not kept.

### 3. What each close or drop does to a waiting session

`close` keeps the waiting session for all its callers. What ends it is the `closes` count, the
status that ends the wait, or the end of the actor, as today.

| Caller | Waiting session | Why |
| --- | --- | --- |
| `connect_failed` with `at_once` → `lost_connection` → `close`, then `connect_anew` | Kept, goes on with connect B | The fix. The status is `Connecting` again before the wait sees it |
| A network error inside the fast retry window (`network_retry`, `connect.rs:664`) | No close; the session waits | The status stays `Connecting` and the reconnect timer starts the next connect. No change |
| A plain failed connect B, or one that the reconnect timer started (both spawned after the wait), then a new connect from a message in the next mailbox batch (`Connect`, `StandbyEnded`, a command) before the wait sees `Disconnected` | Kept, goes on with that connect, inside the same 10 s | The watch shows `Connecting` again when the wait is polled. Today the stored permit breaks this case too; the fix makes it work. Connect A has no such window: it is spawned before the wait, so the wait sees `Disconnected` after the callback of A in the same pass |
| `connect_failed` plain → `attempt_failed` → `lost_connection` → `close` | Kept until the wait ends; ends with `Apple TV is not connected` | `Disconnected` ends the wait; the future runs with no `tv`. Same text as today (`siri.rs:772` stays) |
| `pairing_failed` → `lost_connection` → `close` | Kept until the wait ends; ends with `PAIRING_INVALID` | `AuthError` ends the wait; `siri_end` reads the status. Same as today. A `Connect` in the same mailbox batch, before the wait sees `AuthError`, resets it in `start_connect` and starts a new connect, so the session goes on with that connect: harmless, as for the race below |
| `all_protocols_closed` → `attempt_failed` (a loss in the join) | Kept until the wait ends; `Apple TV is not connected` | `close` ends the join and sets `Disconnected`. Same as today |
| `reconnect_now` with `want` (stable loss, `command_timed_out`) | Kept; in the join it ends with `Apple TV is not connected` | `close` ends the join, so the wait ends. Same as today (Decision 5) |
| `reconnect_for_config` → `reconnect_now` | Kept until the wait ends; `SIRI_CLOSED` | It raises `closes` first, so `no_start` gives `Closed`. Same as today (`siri.rs:797` stays) |
| `disconnect` (a `Disconnect`, the end of its wait, a loss or reconnect without `want`) | Kept until the wait ends; `SIRI_CLOSED` | It raises `closes` first and sets `Disconnected` or keeps `AuthError`. Same as today (`siri.rs:810`, `:827`, `:907` stay) |
| `stopped` (actor stop) → `close` | Kept in `siri`; dropped with the actor | The session futures are dropped with the actor; the event channel closes with no end event, as today |
| `new_siri_session` (`Replaced`), `voice_abort` (`Aborted`) | Let go | They find it in `siri`. The log of an abort is `Siri session <id> aborted`, not the line for a session that the actor let go of |
| End of the session future (`Done`) | Let go | Unchanged |

A session that is past its wait is let go at every close, as today.

The ADDED requirement names this case in user words ("a press, or a Remote that asks for the device,
starts a new connect before the session has seen the failed connect"). It is a race of well under
a millisecond: only the messages already in the mailbox when the actor handles the failed connect
can start that connect. In the code it is a message (a command, `Connect`,
`StandbyEnded`) that starts a new connect after a failed connect and before the wait of the session
sees `Disconnected`; the session then goes on with that connect, inside the same 10 s (test 1.6b).
The scenario "The next connect fails too" excludes it in its WHEN. Holds have no such case: a plain
failed connect closes with `Close`, which drops the begin before any new connect (Decision 7).

### 4. One wait limit for all connects

The session keeps its one `connect_ended` wait and its `CONNECT_WAIT` (10 s) over connect A and
connect B. When B has not ended in that time, the future runs with no `tv` and the session ends
with `Apple TV is not connected`, as for one slow connect.

Alternative: a new wait for each connect. Rejected: each Remote ask during a connect adds one
more, so the wait has no fixed end, and the user stopped speaking long before.

### 5. The MRP join case stays as it is

Answered: leave it, owner 2026-12-26. A session that waits for the MRP join, followed by
`reconnect_now`, ends with `Apple TV is not connected`, today and with this change (Context).
Reason: it needs three command timeouts inside the join right after a connect, and the result is
a clear error. The other choice, to wait again in the continuation for the rest of the 10 s when a
new connect runs, adds one more loop on the Siri path for a case that no device showed.

### 6. The close at a failed connect that the driver retries at once keeps the waiting holds

A new exit `HoldExit::ConnectRetry`. `HoldBook::end` at `ConnectRetry` gives `HoldEnd::default()`
and changes nothing when the run of the kept hold has not started (`kept_run_started`), as at
`StandbyEnded`: the kept hold, the hold ids (no change of `dropped_holds`), the seek ends in
`queued` and the lost ends stay, and no `stop_run` comes. When the run of the kept hold has
started, it ends as at `Close`, because a started run may have sent. Context shows that this
branch is not reached at this close: it is a fallback for safety, not a path that the driver
takes. With no kept hold, `ConnectRetry` also gives the default and drops no ids (`Close` drops
them). The begin then waits on with its one
`connect_ended` wait and ends with it, as a command does: sent after connect B, inside
`CONNECT_WAIT` and `COMMAND_MAX_WAIT` (10 s each, `mod.rs:68`, `:79`).

How the reason reaches `close`: a private two-value enum in `mod.rs`,
`CloseKind { Plain, ConnectRetry }` (the name is free in `src/` and `tools/`). `close(ctx)` stays
for all callers and calls a new `close_for(CloseKind::Plain, ctx)`; `lost_connection(ctx)` stays
and calls a new `lost_connection_for(CloseKind::Plain, ctx)`; the at-once branch of
`connect_failed` calls `lost_connection_for(CloseKind::ConnectRetry, ctx)`. `close_for` maps
`Plain` to `HoldExit::Close` and `ConnectRetry` to `HoldExit::ConnectRetry` and passes the exit to
`end_hold`, so no other exit can reach `close`. It keeps one `debug_assert!`:
`kind == CloseKind::Plain || self.tv.is_none()`, which is why `ConnectRetry` is safe: with no
handle, no begin was sent. Without `want`, `lost_connection_for` goes to `disconnect`, which uses
`Close` and ignores `kind`; the at-once branch has `want`. The Siri part of `close` (Decision 1)
does not change.

Alternatives:

- **Keep waiting holds at every close, by their state, as for the voice session (Decision 1).**
  Rejected: after a plain failed connect, a pairing error or a lost connection, the begin would
  run with no handle and log an error, not the line of `press-and-hold`, `:93-101`; at a requested
  disconnect or a new configuration it would log `disconnect or new configuration`. The voice
  session has no such change: its texts there come from the status and `closes`.
- **Skip `end_hold` in the at-once branch with a flag on the actor that `close` reads once.**
  Rejected: a flag that one caller sets and another clears is easy to leave set.
- **A `bool` parameter on `close`.** Rejected: about 25 callers, most of them tests, and a bare
  `bool` does not say what it means.
- **`close_for` takes a `HoldExit`.** Rejected: it would accept all six exits, guarded only by a
  `debug_assert!`.
- **A new exit that is a no-op in all cases.** Rejected: it would also keep a started run, which
  must end at a close.

### 7. What each close or drop does to a waiting hold begin

| Caller | Waiting hold begin | Why |
| --- | --- | --- |
| `connect_failed` with `at_once` → `lost_connection_for(CloseKind::ConnectRetry)` → `close_for`, then `connect_anew` | Kept, sent after connect B | The fix |
| A network error inside the fast retry window (`network_retry`) | No close; the begin waits | No change |
| A plain failed connect (`attempt_failed`), a pairing error (`pairing_failed`), a loss in the join (`all_protocols_closed`) | Dropped, `HoldDropped` | `Close`, as today |
| `reconnect_now` (stable loss, three timeouts, a new configuration) | Dropped | `Close`, as today (MRP join case: Non-Goals) |
| `disconnect` (a requested `Disconnect` while a connect runs, a loss without `want`) | Dropped | `Close`, as today; `disconnects` is raised too |
| `stopped` (actor stop) | Dropped with the actor | `Stop`, then `close` with `Close`, as today |
| The release of the library during connect B | The hold ends as at any release | `Release`, as today; a seek end waits behind its begin |
| A new hold, or a command, during connect B | The new hold ends the kept hold first (`Release`); a command raises the stop count (`stop_runs`), which ends the repeat or the held key of the hold's run | As today |
| Connect B fails with `at_once` again | Kept again, inside the same 10 s | The fix |

### Bounds

None new. `CONNECT_WAIT` (10 s) limits the wait over all connects, from the start of the session
(the wait is first polled two actor passes later, `ctx.rs:21`). The kept session is in `siri`
at most that long before its future runs.

## Risks / Trade-offs

Failure Mode Analysis (voice audio streaming, the reconnect, the actor lifecycle):

- [The field stays at `Waits` after the wait, so a close keeps a session that sends
  audio] → `relay_audio` would not close the queue at the close; the audio ends at its end or
  after 10 s with no audio. Mitigation: one method sets it to `Past` in the continuation, before
  the future starts; test 1.5. The call of that method in the continuation is checked by review
  only (no test has a handle to run a session future past its wait), so the review of the
  implementation must check it.
- [The field is `Past` for a session that waits] → the bug stays. Test 1.4 fails then.
- [The continuation never runs] → only when the actor stops, which drops all futures. No leak.
- [Connect B connects with Companion only] → `connect_ended` waits for the join in the same wait,
  as for one connect.
- [Connect B fails with `at_once` again, from one more Remote ask] → the session waits for connect
  C, inside the same 10 s.
- [A new configuration or a `Disconnect` during connect B] → `closes` changes; `SIRI_CLOSED`.
- [A pairing error on connect B] → `PAIRING_INVALID`, as today.
- [`VoiceAbort` during connect B] → the session is in `siri`; `Aborted`; no start, no error.
- [A second `VoiceStart` during connect B] → replaces the kept session; the old one does not
  start.
- [`retry_missing_at` reads `siri.is_some()`, `connect.rs:792`] → a kept session is in `siri`
  with no `tv` (the check returns before), in the join (the check is skipped), or with `tv` Some
  after connect B worked and before the continuation runs in a later pass. In that last case
  `start_missing` and `retry_missing_at` skip the try as busy, as they do today for a session that
  waits for the first connect when it works. No change.
- [The device stops during connect B] → as today, no end event; the voice handler ends the session
  with its error.
- [A session that waits for `siri_lock` at a `reconnect_now`] → let go as today, with a permit;
  it holds a clone of the old handle. Rare (three timeouts while a second session waits) and not
  changed here.
- [The MRP join case] → `Apple TV is not connected`, as today (Decision 5).
- [The run of the kept hold counts as started at `ConnectRetry`] → not reached (Context): the
  begin is skipped as `Skip::TooLate` before its run starts. The `Close` branch stays as a
  fallback for safety; the property model checks both branches.
- [A kept repeat or key hold through `ConnectRetry`] → no `stop_run`, so the repeat or the held
  key of its run is not ended when the run starts after connect B; it ends at its release, as on
  one connect.
- [A seek end in `queued` through `ConnectRetry`] → it stays behind its begin and waits with its
  own `connect_ended` wait, so it goes out after the begin on connect B. With `Close` it would go
  into the lost ends and could be sent before the begin.
- [Connect B has not ended 10 s after the begin started to wait] → the wait ends at its deadline,
  and `skip_reason` skips the begin as `Skip::TooLate` (`waited too long`), as it does for a plain
  command after one slow connect today. The kept hold ends at its release; a seek end with no
  begin does nothing on the device.
- [`close_for` called with `CloseKind::ConnectRetry` while a handle is set] → the
  `debug_assert!` fails in tests. Another exit cannot reach `close_for`: `CloseKind` has two
  values.
- [Test risk: `waiting_voice_start_goes_on_at_a_standby_end` does real network IO to
  `192.0.2.6`] → connect B can take until its own timeout; `CONNECT_WAIT` (10 s) ends the wait of
  the session first, inside the test limit (`WAIT_LIMIT`, 15 s). Not changed here. The new tests
  start and stop connects A and B in one handler, before their first poll, and do no IO before
  the end event; after it, the reconnect timer of the plain failed connect could start a real
  connect if a test runs long.

Trade-off: `close` gets one condition for Siri, and `SiriSession` one field. `HoldExit` gets one
variant, and `close` and `lost_connection` one sibling each.

## Migration Plan

- Verification: unit and actor tests with the default features (tasks.md, 1.4 to 1.6). Tests
  1.4, 1.6, 1.6b and the `close` test of 1.5 fail with the `close` of `c9382ff` (tasks.md, 1.4,
  break); each compares one tuple, so the break shows every part. The full flow (connect B works,
  Siri starts, audio reaches it) needs a real handle, which the tests do not have; the
  tests prove its parts: the session is kept with no stored permit, and with these flags
  `relay_audio` sends audio that comes after its first poll, as in the real flow, and
  `start_awake` wakes the Apple TV. For holds, the tests of phase 2 fail with the code of `c9382ff`
  in each part they compare (tasks.md, 2.4 to 2.6). They prove that the hold stays kept, its id is
  not dropped, no stop comes, its seek end stays behind the begin and its begin still waits after
  the at-once close; the send of the begin needs a handle, which the tests do not have.
- No remote-sim run: the case needs a connect that fails (not the network, not the pairing) while
  the Apple TV can be reached for the next connect, and a Remote ask in between. The sim cannot
  make the Apple TV fail one connect. ADR 0019 asks for device data for an Apple TV case; this is
  a timing case of the driver, so unit tests are the evidence.
- Nothing to migrate: no stored data changes.
- Archive after `ratv-siri-asleep-and-endpoint`: the scenario "The Apple TV sleeps" needs its
  requirement "Siri wakes a sleeping Apple TV". This is already the planned order of the open
  changes. The `siri-voice` delta has one ADDED requirement and no MODIFIED one, so it has no
  conflict with the deltas of `ratv-siri-asleep-and-endpoint` and `sdk-bump-ae9b67e`.
- The `press-and-hold` delta has one MODIFIED requirement, "A hold begin is not sent after a
  close", which no other open change modifies. The open change `release-with-wake-keeps-commands`
  modifies "Every exit ends a kept hold" in the same spec. This change archives after both
  `ratv-siri-asleep-and-endpoint` and `release-with-wake-keeps-commands`, so its text is read next
  to their final texts. The code of `release-with-wake-keeps-commands` (`HoldExit::StandbyEnded`)
  is on `main`; this change adds a variant next to it.

## Open Questions

None.

Answered (owner 2026-12-26): "Every exit ends a kept hold" says that a kept hold ends "when the
connection closes", and the text that `release-with-wake-keeps-commands` sets has 496 of 500
characters, so a scope does not fit, and the schema forbids trimming existing text. It stays as it
is: "A hold begin is not sent after a close" (MODIFIED here) says that the retry at once is no such
close, and the kept hold still ends at its release, so no user sees a hold that does not end. A
reader of "Every exit" alone does not see the case. Rejected: a split of "Every exit" in a change
made for that purpose, which costs one more change and its review rounds.

The MRP join case is answered in Decision 5.
