# ADR 0011 — A command is answered when the device accepts it, not when it ends

|                |                                                                          |
| -------------- | ------------------------------------------------------------------------ |
| **Status**     | Accepted                                                                 |
| **Supersedes** | — (none)                                                                 |
| **Date**       | 2026-12-19                                                               |
| **Deciders**   | uc-intg-appletv maintainers                                              |
| **Related**    | change `remote-commands`, capability `command-execution`, `7243edd`, `de77f0a`, `f125d65` |

## Context

A Remote sends an `entity_command` and waits for its `result`. The Remote core waits at most 10 s
for that answer (code comment in `src/device/actor/run.rs`). Many commands take longer than that or
must wait first: a connect after the Remote leaves standby, a `send_cmd_sequence` with a delay
between presses, a held key, or the command before it on the same Apple TV. The Remote shows each
answer that is not OK as an error that the user must close (doc of `ServiceError::answers_ok` in
`src/errors.rs`).

Before `7243edd`, the driver answered when the run had ended. The reason for the answer at
acceptance is in code comments (`src/device/actor/run.rs`, `ServiceError::answers_ok`); `7243edd`
gives none. The reasons for rejecting "Answer every command OK" are given with it below.
`de77f0a` added the cap of waiting commands and gives its own reason: a Remote can send commands
faster than the Apple TV takes them, and a long burst of key presses would otherwise run much
later.

## Decision

**The driver answers an entity command as soon as the device actor has checked and queued
it.** The run happens in the background, after the connect and after the command before it on
the same device.

1. **Checks before the answer.** The parameters (by the library), the command name, the
   pairing state, the queue limit and, when the app's command list is known, shuffle and repeat
   that the app does not list. A refused command is answered with its error and changes nothing.
2. **One lane per device.** The commands of all entities of one Apple TV run one at a time, in
   order. A command is planned only when the one before has ended.
3. **Bounds.** A command that waited more than 10 s is not sent. At most 8 commands wait; a
   ninth is refused with 503. The end of a fast forward or rewind hold is never refused.
4. **Errors after the answer are only logged.** A command whose connect fails after the
   answer keeps its OK answer and is logged, so the Remote does not show an error the user
   cannot act on.
5. **A new command ends a long remote run**, so that a sequence or a hold does not block the
   device.

Reason for the 10 s bound of item 3: the maintainer (2026-11-22), on a command that waited while the
Remote went to sleep: "is this to send a command that was received when the remote is going to
sleep, and then it sends that command when it wakes up? that we do not want".

Reason for item 5: the maintainer (2026-12-08): "a long running command from remote entity should be
cancelled, we do not want it to live forever blocking everything else."

Alternatives considered:

- **Answer at the end of the run**, as the driver did before `7243edd`. Rejected: a connect, a
  sequence or a held key can take longer than the Remote waits, and the Remote then shows a
  timeout for a command that works.
- **No limit on waiting commands.** Rejected (`de77f0a`): old presses would run long after the
  user stopped pressing.
- **Answer every command OK, also refused ones.** Rejected: a user should see that a command
  is not supported or that the pairing must be done again. A choice of 2026-11-23 kept 503 for a
  pairing that is not valid, so that the user pairs again. A choice of 2026-12-08 kept 501 for a
  command that has no Apple TV command, because an OK would hide a wrong button mapping.

## Consequences

**Positive**

- The Remote gets an answer within milliseconds, also during a connect.
- The order of commands per device is fixed, and a toggle sees the result of the command before.
- The memory for waiting commands is bounded.

**Negative / costs**

- The `result` says only that the command was accepted. A failure after it is visible only in
  the log.
- Each new check must run before the answer to reach the user, as the shuffle and repeat check
  does (`f125d65`), and can then only use what the device actor knows at that time.
