# command-execution Specification

## Purpose

Defines how the driver takes an entity command for an Apple TV from a Remote, answers it, and
runs it on the Apple TV: the answer, the order, the limits and the error codes.

## Requirements

### Requirement: A command is answered when the device accepts it
The driver SHALL answer an entity command for the media player, the remote entity or a select as
soon as the device accepts it, and SHALL run the command in the background. The answer SHALL NOT
wait for a connect, for the command before it or for the end of the run. An error that comes
after the answer SHALL only be written to the log.

#### Scenario: A long button run
- **WHEN** a Remote sends `send_cmd` with `CURSOR_UP`, `repeat: 20` and `delay: 5000` to a
  connected Apple TV
- **THEN** it receives `result` with code 200 before the run ends

#### Scenario: An error after the answer
- **WHEN** a Remote sends `play_media` with a `queue:` id of an item that is no longer in Up Next
- **THEN** it receives code 200
- **AND** the log has an info line that the command was not run, with `Item not in Up Next`
  (see `media-player`)

### Requirement: Error codes of the answer
The answer SHALL have code 400 for a bad parameter that the check before the answer finds, 404 for
an unknown entity, 501 for a command name that the driver does not know, and 503 when the pairing
is not valid or the device has stopped (removed, or given up after too many panics). A command id
without an Apple TV command SHALL get code 200 and a debug line in the log. A bad value that the
run finds after the answer, for example an unknown source name, SHALL get code 200 and an info
line.

#### Scenario: A command the driver does not have
- **WHEN** a Remote sends the media player command `digit_1`
- **THEN** it receives code 200, and nothing is sent to the Apple TV
- **AND** the log has the debug line
  `digit_1 for <entity_id> ignored: The Apple TV has no command for digit_1`

#### Scenario: A command name the driver does not know
- **WHEN** a Remote sends `send_cmd` with the command `JUMP`
- **THEN** it receives code 501 (see `remote-entity`)

#### Scenario: A pairing that is not valid
- **WHEN** a Remote sends a command for an Apple TV that rejected its pairing
- **THEN** it receives code 503 with the text `Pairing is not valid, pair the Apple TV again`

#### Scenario: A removed device
- **WHEN** a command reaches the driver after the device of the entity has stopped
- **THEN** the Remote receives code 503 with the text `The Apple TV is not available`

### Requirement: A command starts a connect
A command for an Apple TV that is not connected SHALL start a connect, also when no Remote uses
the device, and its run SHALL wait for the connect. After a pairing error it starts no connect (see
`device-connection`).

#### Scenario: A command while disconnected
- **WHEN** a command comes for an Apple TV that is disconnected
- **THEN** the driver starts a connect, answers with code 200, and runs the command when the
  connect has ended

### Requirement: Commands of a device run one at a time in order
The commands of the entities of one Apple TV SHALL run one at a time, in the order in which they
came. The calls of a command SHALL be planned only when the command before it has ended, so that
a toggle sees the result of the command before it.

#### Scenario: Two toggles
- **WHEN** a Remote sends `toggle` twice to the media player of an Apple TV that is awake
- **THEN** the first command turns the Apple TV off and the second turns it on

### Requirement: A command that waited too long is dropped
A command that waited longer than 10 s for the connect or for the command before it SHALL NOT be
sent. Its log line SHALL have the reason `waited too long`.

#### Scenario: A slow connect
- **WHEN** a command waits for a connect that has not ended after 10 s
- **THEN** the command is not sent to the Apple TV

### Requirement: At most 8 commands wait
When 8 commands of a device wait for the connect or for the command before them, the driver SHALL
drop a further command, answer it with code 200 and log the warning
`[<name>] <command> not sent: Too many commands are waiting for the Apple TV`. A dropped command
SHALL change nothing: it ends no run and starts no connect. Holds have their own rule (see
`press-and-hold`).

#### Scenario: A burst of key presses
- **WHEN** 8 commands wait for a connect and a Remote sends a ninth one
- **THEN** the ninth command is answered with code 200 and is not sent
- **AND** the log has the warning
  `[<name>] <command> not sent: Too many commands are waiting for the Apple TV`
- **AND** the 8 commands that wait stay queued

### Requirement: A command that was not sent is sent once more
When nothing of a command was sent, because there was no connection or its first call failed
before it was sent, the driver SHALL wait 200 ms, wait for a new connect and send the command
once more. It SHALL do this only when a new connection can help, a Remote still uses the device,
and less than 10 s passed since the command came, and log
`[<name>] <command> not sent, sending again`. Later commands SHALL wait for this.

#### Scenario: The connection closed just before the command
- **WHEN** the first call of a command fails because the connection has closed, and the device is
  still in use
- **THEN** the log has the info line `[<name>] <command> not sent, sending again`
- **AND** the command is sent after the reconnect

### Requirement: A new command ends long remote runs
A long run is a `send_cmd` or `send_cmd_sequence` with more than one press or with a hold. A new
command for the device SHALL end each long run that runs or waits, and then run. A new command
SHALL NOT end a single command. A command that is refused before the answer, and a voice session,
SHALL NOT end a run. A run that a new command ends SHALL log `[<name>] <command> stopped`.

#### Scenario: A sequence and a new command
- **WHEN** a `send_cmd_sequence` with 10 presses runs and a Remote sends `play_pause`
- **THEN** the sequence ends with the info line `[<name>] send_cmd_sequence stopped` in the log,
  and `play_pause` runs

### Requirement: Commands before a disconnect are not sent
A command that waits when a Remote asks to disconnect the device, or when a new configuration
needs a reconnect, SHALL NOT be sent. A command that runs at a requested disconnect has its own
rule (see `device-connection`). A long remote run at a requested disconnect has its own rule too
(see "A requested disconnect ends long remote runs").

#### Scenario: A queued command at standby
- **WHEN** a single command waits for the command before it and the Remote asks to disconnect
- **THEN** the waiting command is not sent, with the log reason `disconnect or new configuration`

### Requirement: Shuffle and repeat that the app does not list are refused
Shuffle and repeat, from the media player or from their selects, SHALL be refused with code 501
and the text `The app does not support shuffle` or `The app does not support repeat` when the
app does not list the command. The check SHALL run only while MRP is open, now playing is known
and no other command waits or runs; otherwise the command is accepted and an error is only
logged.

#### Scenario: An app without repeat
- **WHEN** a Remote sends `repeat` with `ALL` while an app that does not list repeat plays and no
  other command runs
- **THEN** it receives code 501 with `The app does not support repeat`

### Requirement: A command wakes the Apple TV first
Each command other than `on`, `off` and `toggle` SHALL first wake the Apple TV when it is asleep. A
playback command SHALL first end a fast forward or rewind that runs.

#### Scenario: A key press while the Apple TV is asleep
- **WHEN** a Remote sends `cursor_up` while the Apple TV is asleep
- **THEN** the driver wakes the Apple TV and then sends the key

#### Scenario: Play after rewind
- **WHEN** a Remote sends `rewind` and then `play_pause`
- **THEN** the driver ends the rewind before it sends play/pause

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

### Requirement: Log texts of a command that is not sent
A command that a stop, a disconnect, a new configuration or a long wait keeps from being sent SHALL
get the info line `[<name>] <command> not sent: <reason>`, with the reason `stopped`,
`disconnect or new configuration` or `waited too long`. A hold has its own reason (see
`press-and-hold`).

#### Scenario: The reasons
- **WHEN** a command is not sent because a new command or a requested disconnect stopped its run,
  because a Remote asked to disconnect or a new configuration needs a reconnect, or because it
  waited longer than 10 s
- **THEN** the log has the info line `[<name>] <command> not sent: <reason>`, with the reason
  `stopped`, `disconnect or new configuration` or `waited too long`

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

### Requirement: Error texts in the log
An error in a log line SHALL read `<kind>: <text>`, with the kind `Bad request`, `Not found`,
`Service unavailable` or `Not supported`. A missing connection SHALL read
`Apple TV is not connected`, and a timeout `Timeout`. The Remote SHALL get the text of an error
without its kind.

#### Scenario: A pairing error in the log and in the answer
- **WHEN** a command fails before the answer because the pairing is not valid
- **THEN** the log line has `Service unavailable: Pairing is not valid, pair the Apple TV again`,
  and the Remote gets `Pairing is not valid, pair the Apple TV again`

### Requirement: A pairing error and a stopped device have fixed texts
A pairing that is not valid SHALL give the text `Pairing is not valid, pair the Apple TV again`,
and a device that has stopped `The Apple TV is not available`. A missing connection, a pairing that
is not valid and a device that has stopped SHALL give the same texts to a command and to a voice
session.

#### Scenario: A pairing that is not valid or a device that has stopped
- **WHEN** a command or a voice session fails because the pairing is not valid, or because the
  device has stopped
- **THEN** the error text is `Pairing is not valid, pair the Apple TV again` or
  `The Apple TV is not available`

### Requirement: Errors of a run have fixed texts
A run error SHALL read `Service unavailable: <protocol> not connected` when the command needs a
protocol that is not connected, and `Service unavailable: Apple TV does not read, not sent` when
the Apple TV does not read.

#### Scenario: A protocol that is not connected
- **WHEN** a command needs MRP and MRP is not connected
- **THEN** its log line has `Service unavailable: MRP not connected`

#### Scenario: The Apple TV does not read
- **WHEN** a command is not sent because the Apple TV does not read
- **THEN** its log line has `Service unavailable: Apple TV does not read, not sent`

### Requirement: Refusals of a run have fixed texts
A refusal in a run SHALL read `Not supported: The app does not support <command>` (`shuffle`,
`repeat` or `playback speed`) when the app does not list the command,
`Not supported: The app did not run the command` when the app did not run it, and
`Not supported: The Apple TV refused the command: <error>` for another refusal.

#### Scenario: A command that the app does not list
- **WHEN** the app does not list a command that the run sends after the answer
- **THEN** its log line has `Not supported: The app does not support <command>`, where
  `<command>` is `shuffle`, `repeat` or `playback speed`

#### Scenario: A refusal of the Apple TV
- **WHEN** the Apple TV refuses a command for another reason than an app that did not run it
- **THEN** its log line has `Not supported: The Apple TV refused the command: <error>`

### Requirement: A requested disconnect ends long remote runs
A disconnect that a Remote asks for, for example at standby, SHALL end each long remote run of the
device that runs, waits, or waits to be sent once more. The run SHALL stay ended when a connect
keeps the connection. A run that is ended while it runs SHALL log `[<name>] <command> stopped`; a
run that waits SHALL log the reason `stopped`. A single command SHALL NOT be ended (see
`device-connection`). A lost connection SHALL NOT end a long run.

#### Scenario: A sequence at standby
- **WHEN** a `send_cmd_sequence` with 10 presses runs and the Remote goes to standby
- **THEN** the sequence ends with the info line `[<name>] send_cmd_sequence stopped` in the log,
  and no further press is sent

#### Scenario: A queued sequence at standby
- **WHEN** a `send_cmd_sequence` waits for the command before it and the Remote asks to
  disconnect
- **THEN** the sequence is not sent, with the info line
  `[<name>] send_cmd_sequence not sent: stopped`

#### Scenario: A Remote that wakes at once
- **WHEN** a Remote asks to disconnect while a `send_cmd_sequence` runs, and asks to connect
  again before the connection has closed
- **THEN** the connection stays open, and the sequence is not sent further

#### Scenario: A sequence and a lost connection
- **WHEN** the connection is lost before the first press of a `send_cmd_sequence` was sent, and
  the device is still in use
- **THEN** the sequence is not ended: it is sent once more after the reconnect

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

### Requirement: Style of the error texts
An error text that the driver writes for the Remote SHALL start with a capital letter and have no
period at the end. An error text of a library SHALL be passed on as it is. A 501 answer for a
command id that an entity does not support SHALL have the text `Unknown command: <command id>`.

#### Scenario: stop_send without press-and-hold
- **WHEN** a Remote sends `stop_send` to the remote entity while press-and-hold is off
- **THEN** it receives code 501 with the text `Unknown command: stop_send`

#### Scenario: A text of the library
- **WHEN** a Remote sends `send_cmd` with the command `seek`, which needs a parameter
- **THEN** it receives code 400 with the text of the library, `missing parameter: media_position`
