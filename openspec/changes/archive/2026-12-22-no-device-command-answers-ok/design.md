# Design

## Context

Current State Analysis, measured at commit `3b33e02` (`main`). See proposal.md - Why for the
motivation.

- `src/entities/mod.rs:25`: `Parsed<T>` is `Result<(&'static str, T), (Cow<'static, str>,
  ServiceError)>`. `not_supported` (`:28-30`) gives `ServiceError::NotSupported` with the bare
  command id as the text.
- `src/entities/media_player.rs`: `parse` maps a library command to an action. Its `_ => None` arm
  (`:628-632`) covers the 22 command ids without an Apple TV command, a hold and its
  release, and a command that the driver does not know; an unknown repeat mode gives `None` too
  (`:594-601`). All end in `not_supported` (`:634-636`). `named` (`:527-552`) maps a name of the
  remote entity through `parse`.
- `src/entities/remote.rs:297` and `src/entities/select.rs:208`: a command that the driver does not
  know ends in `not_supported`. For the remote entity these are the hold, the release and the stop
  of an entity without press-and-hold.
- `src/errors.rs:140`: `NotSupported` is answered as `NotImplemented` (501).
- `src/driver/handlers.rs:138-158`: `send_parsed` answers a refused command through `answer`
  (`:177-200`), which logs `<command> for <entity_id> not done: <error>` at info level.
- Tests: `invalid_commands`, `held_commands_are_not_supported` and `named_commands`
  (`src/entities/media_player.rs`), `parse_does_not_support_press_and_hold` and
  `unknown_command_names` (`src/entities/remote.rs`), `a_refused_command_is_not_sent`
  (`src/driver/handlers.rs`).
- tools/remote-sim checks 501 only for the command `stop_send` of the remote entity, for the
  unknown name `NOT_A_COMMAND` and for shuffle and repeat that the app does not list. All three
  stay 501.

## Goals / Non-Goals

**Goals:**

- A known command id without an Apple TV command is answered OK, logged at debug level, and sends
  nothing.
- The rule is in one place of the code, not at each call site.

**Non-Goals:**

- The other answers: 400, 404, 503, and 501 for a name that the driver does not know, for the
  command `stop_send` of the remote entity while press-and-hold is off and for shuffle or repeat
  that the app does not list.
- The text of the 501 answers (change `error-text-style`).

## Decisions

- **A type `Refusal` for the error side of `Parsed`**, with the cases `NoCommand(&'static str)`
  and `Error(ServiceError)`. The parse functions return `NoCommand` with the command id from the
  helper `no_command`; `send_parsed` answers it OK and logs it. The case holds a `&'static str`, so
  it allocates nothing. Alternative: a new `ServiceError` variant that `answers_ok`. Rejected: the
  case comes only from the parse, never from the device actor, and each match on `ServiceError` in
  the actor and the voice handler would need an arm that cannot happen.
- **The hold and the release of the media player stay 501.** The library sends them only to a
  player with press-and-hold, which the driver does not have. They get their own arm in `parse`.
- **A command of the library that the driver does not know is `NoCommand`**, for the media
  player, the remote entity and the selects, as in the Denon AVR driver. The hold, the release and
  the stop of a remote entity without press-and-hold have their own arm and stay 501 (ADR 0012).
- **The name `stop_send` in `send_cmd` and `send_cmd_sequence` is `NoCommand`**, in any case, as
  in the Denon AVR driver. It is a command id of the remote entity, not a button: the Apple TV has
  no command for it, and the user can do nothing about it. `named` returns it where the library
  refuses the name. The command `stop_send` of the remote entity stays 501 while press-and-hold is
  off (ADR 0012).
- **A `send_cmd_sequence` with such a name is not run at all**, as before for a name that is
  refused. All names of the sequence are checked: a name with an error (an unknown name, a
  `remote.` name) decides the answer at any place in the sequence, so an unknown name is not hidden
  by a name without an Apple TV command before it. Alternative: leave the name out and run the
  rest. Rejected: a sequence that runs in part can do something that its author did not plan.
- **Debug level for the log line**, as the Denon AVR driver logs this case.
- ADR 0028 records the decision. It supersedes only the 501 for these commands in ADR 0011 and
  ADR 0024.

## Risks / Trade-offs

- [A wrong button mapping to such a command shows no error] → The debug log has the line with the
  command id and the entity.
- [A sequence with such a name does nothing and shows no error] → The debug log has the line. The
  names are fixed command ids, not typing errors: an unknown name still gets 501.

## Migration Plan

- Bounds: none new.
- Verification: unit tests, default features: `a_command_without_an_apple_tv_command_is_answered_ok`
  (Remote to handler, fails without the change: the answers are 501),
  `commands_without_an_apple_tv_command`, `named_commands`, `names_without_an_apple_tv_command`,
  `hold_of_an_unknown_command_fails_as_its_tap`. No remote-sim test: the command sends nothing to
  the Apple TV, so the unit tests prove it.
- Nothing to migrate. A rollback reverts the commit.

## Open Questions

None.
