# Design

## Context

Current State Analysis, measured at commit `805e4a6` (`main`), which has `ucr-integration` at
`a71ff9a`.
See proposal.md - Why for the motivation.

- `src/entities/media_player.rs:102`: `entity` builds the media player without
  `with_press_and_hold()`.
- `src/entities/media_player.rs:585`: `parse` refuses `MediaPlayerCommand::Hold` and `Release`
  (501). The test `held_commands_are_not_supported` (`:1121`) checks this.
- `src/driver/handlers.rs:30`: `MediaPlayerHandler` sends each command as
  `EntityCommand::MediaPlayer`. It has no press-and-hold flag.
- `src/driver/handlers.rs:74`: `RemoteHandler` has the flag. With it, `remote::parse_held`
  (`src/entities/remote.rs:255`) maps a hold, a release and a stop to `PressAndHold`
  (`src/entities/remote.rs:239`), and `send_parsed` sends a `HoldCommand`
  (`src/device/mod.rs:171`) to the device actor.
- `src/entities/remote.rs:201`: `HoldKind::of` picks what a hold does from the `Action` of the
  command. It does not depend on the entity.
- `src/driver/manager.rs:858` and `:917`: the media player is added and redefined without the
  flag. The remote entity gets `self.ctx.press_and_hold`.
- `src/main.rs:75`: the info line `Press-and-hold of the remote entity is on (UC_PRESS_AND_HOLD)`.
- The library gives a media player with press-and-hold one `Hold { command }` and one
  `Release { command, reason }`, with the held command typed. It holds only a simple command and a
  command without parameters, not `on`, `off` and `toggle`, and only when `press: true` is the
  only parameter of the request. Each other request is a normal command. A hold owns the lane of
  its device: a command of another entity of the device ends it. The library answers a `stop_send`
  that matches no hold itself, with OK.
- `with_press_and_hold()` adds the feature at the end of the feature list. `with_features` replaces
  the list, so it is called first.
- Without the feature, the library gives the handler a command with `press: true` as a normal
  command, and answers `stop_send` with 501 itself.
- `src/device/actor/run.rs:114`: `hold_command` uses only the name and the `PressAndHold` of a
  `HoldCommand`. It runs each hold as a run of the remote entity (`Command::remote`).

## Goals / Non-Goals

**Goals:**

- A held media player command acts as the same held command of the remote entity.
- One hold path in the device actor for both entities.

**Non-Goals:**

- A change of the default. ADR 0012 keeps press-and-hold off by default.
- A switch of its own for the media player (ADR 0030).
- New hold kinds or other pauses than those of the remote entity.

## Decisions

- **The switch `UC_PRESS_AND_HOLD` covers both entities** (ADR 0030). Alternatives: a switch of
  its own, or always on. Both rejected in ADR 0030.
- **The media player handler sends the `HoldCommand` of the remote entity.** A `Hold { command }`
  is mapped with `media_player::parse` to its `Action`, and sent as `PressAndHold::Hold(action)`.
  A `Release` is sent as `PressAndHold::Release`. The actor then picks the `HoldKind` from the
  action, as for the remote entity. Alternative: a hold message of its own for the media player.
  Rejected: a second path for the same behavior, and every exit of a hold would need both.
- **A held command that is refused as a tap is refused the same way as a hold.** An unknown simple
  command gives 501. A command that the Apple TV has no command for is answered 200 and logged at
  debug level (ADR 0028). The library still sends the release, and the actor takes a release
  without a hold, as for the remote entity.
- **No `PressAndHold::Stop` from the media player.** The library does not pass a `stop_send`
  without a hold to the handler of a media player.
- **`media_player::entity` and `MediaPlayerHandler` get the flag**, as `remote::entity` and
  `RemoteHandler` have it. The redefine at a new name keeps the feature.
- **The log line at the start becomes `Press-and-hold is on (UC_PRESS_AND_HOLD)`.**
- The name of a hold for the log is the command id, or the name of the simple command.

## Risks / Trade-offs

- [The Remote firmware may not send `press: true` for a media player command yet] → Nothing
  changes for such a Remote: it sends taps and repeats. The remote-sim check does not depend on the
  firmware.
- [The tap before the hold (unfoldedcircle/remote-ui#127) is expected for the media player too; it
  is not checked on a Remote yet] → The switch stays off by default.
- [A hold of the media player ends a hold of the remote entity of the same device, and the other
  way round] → This is the rule of the library lane, and one device has one held button at a time.
- [A held media player command is a run of the remote entity in the actor] → A held
  `PLAY_PAUSE_HOLD` is a key hold of 1 s that the next command, or a `stop_send` of the remote
  entity, ends early. As a tap of the media player it is not ended early. Accepted: it is the
  behavior of the same held command of the remote entity.
- [With a tap of the firmware before the hold, a held command that runs once runs twice] → A held
  `play_pause` or `mute_toggle` then changes nothing, and a held `next` skips two tracks. The
  media player is the entity of the default UI, so users see this more than on the remote entity.
  The switch stays off by default, and `README.md` says that such a command can run twice.

Failure Mode Analysis (the actor and its holds):

- [The release of a held media player command is lost] → The library releases the hold after
  about 300 ms, as for the remote entity.
- [A new hold comes while a hold is kept] → The actor ends the kept hold first.
- [A Remote asks for a disconnect, or the connection closes, during a hold] → The rules of
  capability `press-and-hold` for a kept hold and for lost ends apply.
- [The device is stopped or removed during a hold] → The kept ends are sent once, as today.
- [A hold is refused (501, or no Apple TV command)] → Nothing is kept. The actor takes the release
  that follows without a hold.

## Migration Plan

- Bounds: none new. The hold state of the device actor is the one of the remote entity: one kept
  hold per device.
- Verification: unit tests in `src/entities/media_player.rs` and `src/driver/handlers.rs`
  (default features), a remote-sim check for holds over the media player, and one device run of
  it. A check on a real Remote waits for a firmware that sends holds for a media player.
- Nothing to migrate. A rollback reverts the commit.

## Open Questions

None.
