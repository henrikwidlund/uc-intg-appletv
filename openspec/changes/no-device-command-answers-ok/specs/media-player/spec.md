# Spec Delta

## MODIFIED Requirements

### Requirement: Unknown and unsupported media player commands
A simple command that the driver does not have SHALL be answered with code 501 and the text
`Unknown command: "<command>"`. The commands `digit_0` to `digit_9`, the color keys, `info`,
`record`, `my_recordings`, `live`, `eject`, `open_close`, `settings` and `clear_playlist`, and a
repeat mode that the driver does not know, SHALL be answered with code 200, send nothing to the
Apple TV and be logged at debug level (see `command-execution`).

#### Scenario: An unknown simple command
- **WHEN** the Remote sends the command id `MY_MENU` to the media player
- **THEN** it gets code 501 with the text `Unknown command: "MY_MENU"`

#### Scenario: A command without an Apple TV command
- **WHEN** the Remote sends the command id `info` to the media player
- **THEN** it gets code 200, and nothing is sent to the Apple TV
