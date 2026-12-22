# ADR 0028 — A command without an Apple TV command answers OK and is logged

|                |                                                                          |
| -------------- | ------------------------------------------------------------------------ |
| **Status**     | Accepted, supersedes part of ADR-0011 and part of ADR-0024               |
| **Supersedes** | [ADR 0011](0011-a-command-is-answered-when-the-device-accepts-it.md), only the 501 answer for a command that has no Apple TV command (the last rejected alternative); [ADR 0024](0024-a-full-command-queue-answers-ok.md), only the 501 answer for such a command in its list of the errors that stay |
| **Date**       | 2026-12-22                                                               |
| **Deciders**   | uc-intg-appletv maintainers                                              |
| **Related**    | change `no-device-command-answers-ok`, capabilities `command-execution`, `media-player` and `remote-entity` |

## Context

The Integration API has command ids that the Apple TV has no command for: `digit_0` to `digit_9`,
the color keys, `info`, `record`, `my_recordings`, `live`, `eject`, `open_close`, `settings` and
`clear_playlist`. A Remote can send them to the media player, or as a name in `send_cmd` and
`send_cmd_sequence` of the remote entity, for example from a button of an activity that is shared
with other devices. ADR 0011 kept 501 for them: "an OK would hide a wrong button mapping". ADR 0024
names 501 for a command that is not supported as one of the errors that stay.

The Remote shows each answer that is not OK as an error that the user must close (doc of
`ServiceError::answers_ok` in `src/errors.rs`). The user can do nothing about this error: the
Apple TV has no such command.

Reason: the maintainer chose on 2026-12-22 that this driver and the Denon AVR driver of the same
maintainer answer OK and write a log line for a command that the user can do nothing about.

## Decision

**A known command id of the Integration API that the Apple TV has no command for is not run,
answered OK and logged at debug level.** The same holds for a repeat mode that the driver does not
know. The rule is one case of the command parse (`Refusal::NoCommand` in `src/entities/mod.rs`) and
applies to the media player, to a name in `send_cmd` and `send_cmd_sequence` of the remote entity,
and to the selects. A command of the library that the driver does not know counts as a command
without an Apple TV command. So does the name `stop_send` in `send_cmd` and `send_cmd_sequence`: it
is a command id of the remote entity, not a button, and the user can do nothing about it. A
`send_cmd_sequence` with such a name is not run at all; a name in it that the driver does not know
still gives 501, at any place in the sequence. The log line is
`<command> for <entity_id> ignored: The Apple TV has no command for <command id>`.

These answers stay 501, with the text `Unknown command: ` and the name:

- a simple command or a name in `send_cmd` or `send_cmd_sequence` that the driver does not know:
  the name can be a typing error that the user can fix;
- the command `stop_send` of the remote entity while press-and-hold is off (ADR 0012). This is
  the command itself, not the name `stop_send` in `send_cmd` or `send_cmd_sequence`, which is
  answered OK.

Shuffle and repeat that the app does not list also stay 501, with their own text. The rest of
ADR 0011 and ADR 0024 stays in force.

Alternatives considered:

- **Keep 501.** A choice of 2026-12-08 ("an OK would hide a wrong button mapping"). Reversed by
  the choice of 2026-12-22: the error popup gives the user nothing to act on, and the log still
  shows the command.
- **Run the other names of a sequence and leave out the one without a command.** Rejected: a
  sequence that runs in part can do something that its author did not plan.

## Consequences

**Positive**

- A button that sends such a command shows no error popup on the Remote.
- Both drivers of the maintainer follow one rule.

**Negative / costs**

- A wrong button mapping to such a command is visible only in the debug log.
- A sequence with such a name does nothing and shows no error.
