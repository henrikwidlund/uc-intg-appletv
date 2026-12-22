# Spec Delta

## MODIFIED Requirements

### Requirement: Press-and-hold is a switch that is off by default
Press-and-hold SHALL be on only when the environment variable `UC_PRESS_AND_HOLD` is exactly `1`
or `true` at the start of the driver, else off. With it on, a held button SHALL come as one hold and
one release, and the remote entity and the media player have the feature `press_and_hold`; with
it off, `stop_send` SHALL get code 501. The Remote firmware sends a tap first when a physical
button is pressed (unfoldedcircle/remote-ui#127), so a held key acts once before the hold.

#### Scenario: The switch is off
- **WHEN** the driver starts without `UC_PRESS_AND_HOLD` and a Remote sends `stop_send` to the
  remote entity or to the media player
- **THEN** it receives code 501

#### Scenario: A value that is not on
- **WHEN** the driver starts with `UC_PRESS_AND_HOLD` set to `TRUE`, `yes`, `0` or an empty value
- **THEN** the remote entity and the media player have no `press_and_hold` feature

### Requirement: stop_send without a held button
With press-and-hold on, a `stop_send` to the remote entity while it holds no button SHALL end the
long runs (see `command-execution`) of the device that run or wait, and SHALL be answered with code
200, also when nothing runs.

#### Scenario: Stop a sequence
- **WHEN** a `send_cmd_sequence` with 10 presses runs and a Remote sends `stop_send` to the remote
  entity
- **THEN** the sequence ends and the Remote receives code 200

## ADDED Requirements

### Requirement: A held media player command acts as the held remote command
With press-and-hold on, a held media player command SHALL act as the held command of the remote
entity with the same action. `cursor_up`, `cursor_down`, `cursor_left`, `cursor_right`,
`cursor_enter`, `back`, `home` and `PLAY_PAUSE_KEY` are keys. `fast_forward`, `rewind`,
`FAST_FORWARD_BEGIN` and `REWIND_BEGIN` are seeks. `volume_up`, `volume_down`, `SKIP_FORWARD` and
`SKIP_BACKWARD` repeat. Each other command, also `next` and `previous`, SHALL run once.

#### Scenario: A held cursor command
- **WHEN** a Remote holds `cursor_down` of the media player and then lets go
- **THEN** the Apple TV gets the Down key down at the hold and the key up at the release

#### Scenario: A held fast forward
- **WHEN** a Remote holds `fast_forward` of the media player and then lets go
- **THEN** the driver begins a fast forward at the hold and ends it at the release

#### Scenario: A held next
- **WHEN** a Remote holds `next` of the media player
- **THEN** the driver skips to the next track once

#### Scenario: A hold on the other entity
- **WHEN** a key of the remote entity is held and a Remote holds `volume_up` of the media player
  of the same Apple TV
- **THEN** the driver ends the held key before the volume steps

### Requirement: Held media player commands that are refused or not held
With press-and-hold on, a held simple command of the media player that the driver does not have
SHALL be answered with code 501. A held command that the Apple TV has no command for SHALL be
answered with code 200 and send nothing. `on`, `off`, `toggle`, and a request with a parameter
other than `press`, SHALL run as a tap.

#### Scenario: A held command without an Apple TV command
- **WHEN** a Remote holds `info` of the media player
- **THEN** it gets code 200, and nothing is sent to the Apple TV

#### Scenario: A request that is not held
- **WHEN** a Remote sends `on` with `press: true` to the media player
- **THEN** the driver runs `on` once, as a tap

### Requirement: stop_send of the media player without a held button
With press-and-hold on, a `stop_send` to the media player while the media player holds no button
SHALL be answered with code 200 and SHALL end nothing, also no hold and no long run of the remote
entity.

#### Scenario: A stop with nothing held
- **WHEN** a Remote sends `stop_send` to the media player while the media player holds no button
- **THEN** it receives code 200, and a `send_cmd_sequence` of the remote entity that runs goes on
