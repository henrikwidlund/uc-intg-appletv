# Spec Delta

## ADDED Requirements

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

## MODIFIED Requirements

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
