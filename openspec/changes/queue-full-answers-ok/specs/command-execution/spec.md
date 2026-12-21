# Spec Delta

## MODIFIED Requirements

### Requirement: Error codes of the answer
The answer SHALL have code 400 for a bad parameter that the check before the answer finds, 404 for
an unknown entity, 501 for a command that the driver does not support, and 503 when the pairing is
not valid, or when the device has stopped (removed, or given up after too many panics). A bad value
that the run finds after the answer, for example an unknown source name, SHALL get code 200 and an
info line in the log.

#### Scenario: A command the driver does not have
- **WHEN** a Remote sends the media player command `digit_1`
- **THEN** it receives code 501 with the text `digit_1`
- **AND** the log has the info line `digit_1 for <entity_id> not done: Not supported: digit_1`

#### Scenario: A pairing that is not valid
- **WHEN** a Remote sends a command for an Apple TV that rejected its pairing
- **THEN** it receives code 503 with the text `Pairing is not valid, pair the Apple TV again`

#### Scenario: A removed device
- **WHEN** a command reaches the driver after the device of the entity has stopped
- **THEN** the Remote receives code 503 with the text `The Apple TV is not available.`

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
