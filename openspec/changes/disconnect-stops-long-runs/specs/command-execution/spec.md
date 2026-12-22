# Spec Delta

## ADDED Requirements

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

## MODIFIED Requirements

### Requirement: Commands before a disconnect are not sent
A command that waits when a Remote asks to disconnect the device, or when a new configuration
needs a reconnect, SHALL NOT be sent. A command that runs at a requested disconnect has its own
rule (see `device-connection`). A long remote run at a requested disconnect has its own rule too
(see "A requested disconnect ends long remote runs").

#### Scenario: A queued command at standby
- **WHEN** a single command waits for the command before it and the Remote asks to disconnect
- **THEN** the waiting command is not sent, with the log reason `disconnect or new configuration`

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
