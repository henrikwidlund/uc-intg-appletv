# Spec Delta

## ADDED Requirements

### Requirement: The name stop_send in send_cmd
The name `stop_send` in `send_cmd` or `send_cmd_sequence`, in any case, SHALL be answered with code
200 and logged at debug level, as a media player command id that the Apple TV has no command for.
The command, also a whole sequence, is then not run. An unknown name at any place in the sequence
SHALL still give code 501.

#### Scenario: The name stop_send
- **WHEN** a Remote sends `send_cmd` with the command `stop_send`
- **THEN** it receives code 200, and nothing is sent to the Apple TV
- **AND** the log has the debug line
  `send_cmd for <entity_id> ignored: The Apple TV has no command for stop_send`

#### Scenario: A sequence with the name stop_send
- **WHEN** a Remote sends `send_cmd_sequence` with the names `HOME` and `stop_send`
- **THEN** it receives code 200, and no name of the sequence is run

#### Scenario: A sequence with the name stop_send and an unknown name
- **WHEN** a Remote sends `send_cmd_sequence` with the names `stop_send` and `JUMP`
- **THEN** it receives code 501 with the text `Unknown command: "jump"`

## MODIFIED Requirements

### Requirement: Names in send_cmd that the driver does not run
An unknown name in `send_cmd` or `send_cmd_sequence` SHALL be answered with code 501 and
`Unknown command: "<command>"`. A name of up to 32 bytes SHALL be written in lower case; a longer
name keeps its case. A media player command id that the Apple TV has no command for, in any case,
SHALL be answered with code 200 and logged at debug level (see `media-player`). The command, also
a whole sequence, is then not run. An unknown name at any place in a sequence SHALL give code 501.

#### Scenario: An unknown name
- **WHEN** a Remote sends `send_cmd` with the command `JUMP`
- **THEN** it receives code 501 with the text `Unknown command: "jump"`

#### Scenario: A media player command that the driver does not have
- **WHEN** a Remote sends `send_cmd` with the command `DIGIT_1`
- **THEN** it receives code 200, and nothing is sent to the Apple TV

#### Scenario: A sequence with a command without an Apple TV command
- **WHEN** a Remote sends `send_cmd_sequence` with the names `HOME` and `record`
- **THEN** it receives code 200, and no name of the sequence is run

#### Scenario: A sequence with an unknown name after a command without an Apple TV command
- **WHEN** a Remote sends `send_cmd_sequence` with the names `digit_1` and `JUMP`
- **THEN** it receives code 501 with the text `Unknown command: "jump"`
