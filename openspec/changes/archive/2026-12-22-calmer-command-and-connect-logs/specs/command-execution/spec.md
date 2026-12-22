# Spec Delta

## ADDED Requirements

### Requirement: A command for an Apple TV that is not connected logs no warning
A command that is not sent, or that fails, because the Apple TV is not connected SHALL be logged at
info level and SHALL cause no warning for the command. The line SHALL be
`[<name>] <command> failed: Apple TV is not connected`, with the reason of a command that is not
sent once more if there is one, or `[<name>] <command> not sent: Apple TV is not connected` when
no connect runs or starts for it. A timeout and each other error that is not a refusal SHALL stay
at warning level.

#### Scenario: An Apple TV that is off
- **WHEN** a Remote sends a command for an Apple TV that is off, and the connect that the command
  starts fails
- **THEN** the command is answered with code 200
- **AND** the log has the info line `[<name>] <command> failed: Apple TV is not connected` for
  the first try, the info line `[<name>] <command> not sent, sending again`, and after the next
  failed connect the same `failed` info line once more, or with ` (waited too long)` at its end
- **AND** the log has no warning for the command

#### Scenario: A timeout
- **WHEN** a call of a command gets no answer in time and the command is not sent once more
- **THEN** the log has the warning `[<name>] <command> failed: Timeout`

## MODIFIED Requirements

### Requirement: Log level of command errors
A command that is refused as not supported, not valid or not found SHALL be logged as
`[<name>] <command> not run: <error>` at info level. Other failures SHALL be logged as
`[<name>] <command> failed: <error>` at warning level, or at info level when it is sent once
more or the error is `Apple TV is not connected`. An answer with an error SHALL be logged as
`<command> for <entity_id> not done: <error>`, at the same levels. Remote texts in a log line are
cut (see `logging-and-diagnostics`).

#### Scenario: A refusal
- **WHEN** the Apple TV refuses a command because the app did not run it
- **THEN** the log has the info line
  `[<name>] <command> not run: Not supported: The app did not run the command`

#### Scenario: A failure
- **WHEN** the first call of a command fails with an error that is not a refusal
- **THEN** the log has the line `[<name>] <command> failed: <error>`, at info level when the
  command is sent once more or the error is `Apple TV is not connected`, else at warning level

### Requirement: A command that is not sent once more is logged
A command that was not sent and is then not sent once more SHALL get the line
`[<name>] <command> failed: <error> (<reason>)`, with the error of the first try and the reason
`device not wanted` (no Remote uses the device), `no new connection` or `waited too long`. The
line SHALL be at info level when the error is `Apple TV is not connected`, else at warning level.
When a pairing error keeps a connect from starting, the line SHALL be a warning with the pairing
error and no reason.

#### Scenario: No send once more
- **WHEN** a command that was not sent is not sent once more because no Remote uses the device,
  because no new connection comes, or because it waited too long for the reconnect
- **THEN** the log has the line `[<name>] <command> failed: <error> (device not wanted)`,
  `[<name>] <command> failed: <error> (no new connection)` or
  `[<name>] <command> failed: <error> (waited too long)`, with the error of the first try
- **AND** the line is at info level when the error is `Apple TV is not connected`, else at
  warning level

#### Scenario: A pairing error before the send once more
- **WHEN** a command that was not sent waits to be sent once more and a pairing error keeps a
  connect from starting
- **THEN** the log has the warning
  `[<name>] <command> failed: Service unavailable: Pairing is not valid, pair the Apple TV again`
