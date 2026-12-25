# Design

## Context

Current State Analysis, measured at commit `afa7909` (`main`). See proposal.md - Why for the
motivation.

- `Cargo.toml:25`, `:54`, `:56`: three pins of the library at `8dd17cb`. `Cargo.lock` has two
  entries of it (`ucr-integration`, `ucr-integration-testing`). `tools/remote-sim/Cargo.toml` has
  none.
- `src/driver/link.rs:72`: `connection` maps `DeviceStatus::AuthError` to
  `DeviceConnection::Unreachable`; its doc comment says so (`:64`), and so does the table in
  `docs/ARCHITECTURE.md:377`. No test checks the mapping: the tests with `AuthError` in
  `src/driver/manager.rs` (`:1432`, `:1853`) and `src/setup/tests.rs` (`:2665`, `:2670`, `:2711`)
  check the unavailable state and the pairing mark, which stay.
- `src/driver/link.rs:159`: the link waits with `unwanted.wait_for(false)` after its `Connect`.
  `:155`: the wake branch comes before it in the `biased` select. `:173`: `wake` sends `Connect`
  when the device is wanted. `docs/ARCHITECTURE.md:391-393` describe it.
- `src/configuration.rs:136`: the library's connect wait is off (`connect_wait(Duration::ZERO)`).
  The driver has no `Supervisor` (ADR 0005).
- `README.md:201-203` and the doc comment of `TestDriver::start_with`
  (`src/test_support.rs:224-226`) say that an invalid `UC_SETUP_TIMEOUT` stops the start.

## Goals / Non-Goals

**Goals:**

- The pin bump, with every text and test true at the new pin.
- A pairing error names `DEVICE_UNAUTHORIZED`.
- A standby that the driver finds together with its end gives the actor a `Disconnect`, as any
  standby does.

**Non-Goals:**

- A close and a new connect at a quick standby. The actor keeps a connection when a `Connect`
  comes within the wait of a requested disconnect (spec `device-connection`, "A requested
  disconnect waits for a running command"), and its `Connect` reads the state again, which finds
  a dead connection. A close at each quick standby is an actor change that is not planned here.
- Hubs, `remotes()`, `replace_media`, the new `clear_*` methods, `VoiceSession::timeout`: the
  driver does not need them now.

## Decisions

- **`AuthError` is `Unauthorized`.** The entities stay unavailable, as for `Unreachable`; only the
  text code of a 503 answer differs. Alternative: keep `Unreachable`. Rejected: with the new pin
  the answer would name `DEVICE_UNREACHABLE` for a refused pairing.
- **`Wanted::released()` in place of `wait_for(false)`.** It counts each release, also one whose
  wake came before the link looked. The release branch comes before the wake branch in the
  `biased` select. It sends `Disconnect` and then looks for a wake (`woken().now_or_never()` in
  `DeviceLink::release`), so a release and a wake found together give `Disconnect`, then
  `Connect`, with no await between.
  Alternative: `changed()`. Rejected: it misses a value that changes and changes back, which is
  the case to fix.
- **A `Connect` from a link that has no open `Connect` first takes the releases so far as seen**
  (`released().now_or_never()` in `wake`). `released()` returns at once for a release since the
  last call, also one before the `Connect`; without this, a standby before the start of the link,
  or a wake and a standby that the link found while it had sent no `Connect`, would disconnect
  right after the next `Connect`. Alternative: a new `Wanted` from `DeviceHandle::wanted` at each
  `Connect`. Rejected: the same effect with one more field and a new receiver for each wake.
- **The `Connect` after the `Disconnect` keeps the connection.** The link sends both in one call,
  with no await between, so the actor reads them in one mailbox run: the `Connect` comes within
  the wait of the requested disconnect. Alternative: the `Connect` in the next turn of the
  select. Rejected: an event of the actor can come first, and its awaited send to the library
  lets the actor handle the `Disconnect` alone and close. The `Disconnect`
  still ends a long remote run and a held button, and the `Connect` reads the state again.
- **Two counts in the actor: `disconnects` for commands, `closes` for Siri.** A voice button
  press that wakes a suspended Remote gives `enter_standby`, `exit_standby` and `voice_start` at
  once. The voice start can reach the actor before the `Disconnect` of the link. A Siri session
  that reads the count of each `Disconnect` then ends with `SIRI_CLOSED`, although the `Connect`
  keeps the connection. So Siri reads `closes`: `disconnect` (each close of a connection that is
  not wanted) and the reconnect for a new configuration raise it. Commands and the wait of a
  `Disconnect` read `disconnects`, which each `Disconnect` raises when it comes: the rule
  "Commands before a disconnect are not sent" (spec `command-execution`) needs it. Alternative:
  one count of real closes for both. Rejected: a command that waits behind another one at a
  standby would run while the Remote sleeps, and delay the close. Con: a command that waits for
  the command lock at a quick standby is still not sent. The button press that wakes the Remote
  takes the lock at once when no other command waits, so it runs. The change
  `release-with-wake-keeps-commands` handles the case where the release comes with the wake.

### Library changes at the new pin

Checked against the library source at `ae9b67e`:

- #229 / #231 (a connection is released at each standby) and #234 / #237 (a command with
  `exit_standby` waits for the connection): only for a device with a `Supervisor`, and the second
  only with a connect wait. The driver has neither, so neither changes the driver. The link
  change above gives the driver the release at each standby.
- #248 / #249 (`voice_start` right after a wake waits for the end of the released connection):
  only for a device with a `Supervisor`. No change for the driver.
- #239 / #242 (`clear_media` with a position keeps the time): the driver gives each position with
  its time (`with_position`), except for a time that a `SystemTime` cannot hold. No change that a
  Remote sees.
- #241 / #243 (an invalid `UC_SETUP_TIMEOUT` does not stop the driver): applies to the driver. The
  library logs an error and uses the setup timeout of the driver, which is none. README.md, the
  doc comment of `TestDriver::start_with` and `CHANGELOG.md` say so.
- #240 / #244 (setup texts in the language of the user and English): the setup texts of the
  driver are English only (`src/setup/mod.rs:504`), so they do not change. The library texts of
  the standard flow come in the language of the user and in English, where they came in all
  languages of the library. The tests of the driver read the English text only.
- #230 (`ErrorCode`, 503 answers name the reason): a 503 answer for an entity of a given-up device,
  which the manager shows as `Unreachable`, names `DEVICE_UNREACHABLE`; the text stays as it is:
  it ends with `The Apple TV is not available`, after the library prefix `service unavailable: `
  (library `entity/mod.rs:267`).
- #232 (hubs, entity lists, typed error codes, connected Remotes), side effects: `redefine` with
  the definition that the entity has already sends no `entity_available`. The driver's `redefine`
  (`src/driver/manager.rs:913-933`) then only sends fewer messages. The library asks each Remote
  for `get_localization_cfg` at each `connect` and `exit_standby`; tools/remote-sim ignores
  requests of the driver, so this is harmless.
- #236 (refused credentials are not tried again for a wake during the attempt) and #238
  (`SupervisorHandle::set_policy`): only for a device with a `Supervisor`. No change for the
  driver.
- #245 (an error ends a voice session without `finished`): docs only.
- #246 / #247 (`UC_INTEGRATION_WEBSOCKET_TOKEN`): without a token in code, the library takes the
  token that each Remote must send from this variable (library `integration.rs:645-647`). The
  driver sets no token in code, so the variable applies to it. It is for a driver that does not
  run on the Remote. README.md lists it, and the doc comment of `TestDriver::start_with` names it.
- #250 (the supervisor ends when a device is removed while a Remote uses it): the fix is in the
  `Supervisor` and in `Wanted::wait_for`. The link does not use `wait_for`, so no change for the
  driver.
- #251 (hub loading fixes): only for hubs. No change for the driver.

## Risks / Trade-offs

Note: for a release that comes with its wake, the change `release-with-wake-keeps-commands`
replaces the path of `Disconnect` then `Connect` below, the risk of `SIRI_CLOSED` while
`Connecting`, and the link tests `a_quick_standby_disconnects_and_connects` and
`a_release_sends_the_connect_of_its_wake_at_once`.

Failure Mode Analysis (standby and wake):

- [A release and a wake come together] → `Disconnect`, then `Connect`, in one call of the link;
  the actor keeps the connection and reads the state again.
- [A Siri session waits while the actor is `Connecting`, for example after a stall or a lost
  connection after a resume, and a quick standby comes] → A `Disconnect` while not `Connected`
  closes at once, so the session still ends with `SIRI_CLOSED` (test
  `waiting_voice_start_ends_at_a_disconnect_and_connect`). Not handled until a device shows it
  (ADR 0019); tasks 3.4 and 3.5 say to watch the log for it.
- [Siri starts inside the wait of a `Disconnect` that ends in a close, while a command holds the
  command lock, up to `DISCONNECT_WAIT`] → The close then ends Siri. Accepted.
- [A release before the `Connect` of the link] → Taken as seen when the `Connect` is sent; no
  `Disconnect` follows it.
- [A release while the link handles events] → Counted, and handled at the next turn of the select,
  as before.
- [The device is removed] → With a release that the link has not seen, `released()` first
  returns `Ok` once, and the link sends a harmless `Disconnect`. Then it fails with
  `Error::Stopped`, and the link ends, as with `wait_for(false)`.
- ["`Connect` keeps the connection" while the actor is not `Connected`] → It holds only while the
  actor is `Connected`. While it is `Connecting`, a `Disconnect` closes at once, and the `Connect`
  starts a new connect. In the wait before the next reconnect, the entities show their stale state
  during the next connect, as at a normal standby.
- [A command connected the device without a Remote] → No `Connect` of the link, so the release
  branch does not run, as before (ADR 0007).

Bounds: none new.

- [A press that wakes the Remote of a suspended driver starts a long remote run or a kept hold,
  for example with repeat or `UC_PRESS_AND_HOLD`] → The command can reach the actor before the
  `Disconnect` of the link, and `Disconnect` ends the run or the hold. A single press is not cut:
  it takes the command lock at once, and the `Disconnect` waits for it. Not handled until a device
  shows it (ADR 0019); tasks 3.3 and 3.5 watch for it. The change
  `release-with-wake-keeps-commands` handles the case where the release comes with the wake.

Open points:

- `openspec/specs/command-execution/spec.md:47`, `:51` and `:215` name the bare text of a 503
  answer, without the library prefix `service unavailable: `. They are fixed when this change is
  archived.
- The siri-voice delta modifies the requirement "A close before the Siri start has its own text",
  which the open change `ratv-siri-asleep-and-endpoint` also modifies. This delta holds the text
  of both changes. Archive `ratv-siri-asleep-and-endpoint` first, then this change.

## Migration Plan

- Verification: the unit tests with the default features. `a_quick_standby_disconnects_and_connects`,
  `a_standby_before_the_connect_does_not_disconnect` and
  `a_wake_without_a_connect_takes_the_releases_as_seen` and
  `a_release_sends_the_connect_of_its_wake_at_once` in `src/driver/link.rs`,
  `a_pairing_error_answers_device_unauthorized` and `a_given_up_device_answers_device_unreachable`
  in `src/driver/manager.rs`, `waiting_voice_start_goes_on_when_a_connect_keeps_the_connection`
  and `waiting_voice_start_ends_when_a_disconnect_closes_the_connection` in
  `src/device/actor/siri.rs`, and the full test run
  at the new pin. remote-sim runs and one check on a real Remote by the maintainer (tasks.md,
  3.2 to 3.5).
- Nothing to migrate: no stored data changes.

## Open Questions

None.
