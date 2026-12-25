# Spec Delta

## MODIFIED Requirements

### Requirement: Commands before a disconnect are not sent
A command that waits when a Remote asks to disconnect the device, or when a new configuration
needs a reconnect, SHALL NOT be sent. A command that runs at a requested disconnect has its own
rule (see `device-connection`). A long remote run at a requested disconnect has its own rule too
(see "A requested disconnect ends long remote runs"). A standby that the driver finds together
with its end has its own rule (see "A standby found with its end keeps the commands that wait").

#### Scenario: A queued command at standby
- **WHEN** a single command waits for the command before it and the Remote asks to disconnect
- **THEN** the waiting command is not sent, with the log reason `disconnect or new configuration`

### Requirement: A requested disconnect ends long remote runs
A disconnect that a Remote asks for, for example at standby, SHALL end each long remote run of the
device that runs, waits, or waits to be sent once more. The run SHALL stay ended when a connect
keeps the connection. A run that is ended while it runs SHALL log `[<name>] <command> stopped`; a
run that waits SHALL log the reason `stopped`. A single command SHALL NOT be ended (see
`device-connection`). A lost connection SHALL NOT end a long run. A standby found with its end has
its own rule.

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

## ADDED Requirements

### Requirement: A standby found with its end keeps the commands that wait
When the driver finds a standby of the last Remote together with its end, for example after a
suspend, it SHALL end each long remote run that sends and each kept hold whose run started, as at
a standby. It SHALL send each command, long run and hold begin that waits for the connect, for the
command before it, or to be sent once more, as if no standby came. The limit of 10 s for a waiting
command still applies. A repeat or key hold that it ends SHALL NOT be sent once more (reason
`hold ended`).

#### Scenario: A press with repeat wakes the Remote
- **GIVEN** the driver connected the Apple TV for a Remote and was suspended with it
- **WHEN** the driver finds `enter_standby`, `exit_standby` and a `send_cmd` with `repeat: 5` at
  once
- **THEN** all 5 presses are sent, and the log has no line `[<name>] send_cmd stopped` and no line
  `[<name>] send_cmd not sent: stopped`

#### Scenario: A held button wakes the Remote
- **GIVEN** press-and-hold is on, and the driver was suspended with the Remote
- **WHEN** the driver finds `enter_standby`, `exit_standby` and the hold of a volume button at once
- **THEN** the volume repeats until the release of the button

#### Scenario: A sequence that sends from before the standby
- **WHEN** a `send_cmd_sequence` with 10 presses sends, and the driver then finds a standby
  together with its end
- **THEN** the sequence ends with the info line `[<name>] send_cmd_sequence stopped`, and no
  further press is sent

#### Scenario: A held key from before the standby
- **WHEN** a key is held, and the driver then finds a standby together with its end
- **THEN** the driver sends the key up, and the next release of the button ends nothing

#### Scenario: A hold whose first try fails after the standby
- **WHEN** the run of a held volume button has started, the driver then finds a standby together
  with its end, and the first try of the run then fails without sending anything
- **THEN** the run is not sent once more, and the volume does not repeat
- **AND** the log has the line `[<name>] <command> failed: <error> (hold ended)`, at the level of
  "A command that is not sent once more is logged"

#### Scenario: A single command waits behind another
- **WHEN** a single command waits for the command before it, and the driver then finds a standby
  together with its end
- **THEN** the waiting command is sent after the command before it
