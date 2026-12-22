# remote-entity Specification

## Purpose

Defines the remote entity of an Apple TV: its features, buttons, UI page and state, the command
names it takes in `send_cmd` and `send_cmd_sequence`, and the limits of a button run.

## Requirements

### Requirement: Features and simple commands of the remote entity
The remote entity SHALL have the features `send_cmd`, `on_off` and `toggle`. Its simple commands
SHALL be 21 media player command names in upper case, followed by the 21 simple commands of the
media player (see `media-player`). With press-and-hold on, the entity SHALL also have the feature
`press_and_hold`.

#### Scenario: Press-and-hold on
- **WHEN** the driver starts with press-and-hold on
- **THEN** the remote entity has the features `send_cmd`, `on_off`, `toggle` and `press_and_hold`

### Requirement: The media player command names of the remote entity
The 21 media player command names of the remote entity SHALL be, in this order, `BACK`, `HOME`,
`VOLUME_UP`, `VOLUME_DOWN`, `MUTE`, `UNMUTE`, `MUTE_TOGGLE`, `CURSOR_UP`, `CURSOR_DOWN`,
`CURSOR_LEFT`, `CURSOR_RIGHT`, `CURSOR_ENTER`, `CHANNEL_UP`, `CHANNEL_DOWN`, `PREVIOUS`,
`PLAY_PAUSE`, `NEXT`, `MENU`, `STOP`, `GUIDE` and `CONTEXT_MENU`.

#### Scenario: The definition
- **WHEN** a Remote reads the entity definitions
- **THEN** the remote entity lists the simple commands `BACK`, `HOME`, `VOLUME_UP`,
  `VOLUME_DOWN`, `MUTE`, `UNMUTE`, `MUTE_TOGGLE`, `CURSOR_UP`, `CURSOR_DOWN`, `CURSOR_LEFT`,
  `CURSOR_RIGHT`, `CURSOR_ENTER`, `CHANNEL_UP`, `CHANNEL_DOWN`, `PREVIOUS`, `PLAY_PAUSE`, `NEXT`,
  `MENU`, `STOP`, `GUIDE`, `CONTEXT_MENU`
- **AND** then the 21 simple commands of the media player, in its order (see `media-player`)

### Requirement: Physical buttons of the Remote
The remote entity SHALL map 18 physical buttons to a short press command. The power button SHALL
send the `toggle` command of the entity, because a button can only send a simple command or a
command of the entity.

#### Scenario: The power button
- **WHEN** the user presses the power button of the Remote
- **THEN** the driver runs the `toggle` command of the remote entity

### Requirement: The button map
BACK, HOME, STOP, VOLUME_UP, VOLUME_DOWN, CHANNEL_UP and CHANNEL_DOWN SHALL send the command of
the same name, the d-pad `CURSOR_UP`, `CURSOR_DOWN`, `CURSOR_LEFT`, `CURSOR_RIGHT` and
`CURSOR_ENTER`, MUTE `MUTE_TOGGLE`, PLAY `PLAY_PAUSE`, PREV `REWIND_BEGIN`, NEXT
`FAST_FORWARD_BEGIN`, MENU `CONTEXT_MENU` and POWER `toggle`.

#### Scenario: The button map
- **WHEN** a Remote reads the button mapping of the remote entity
- **THEN** BACK sends `BACK`, the d-pad sends `CURSOR_UP`, `CURSOR_DOWN`, `CURSOR_LEFT`,
  `CURSOR_RIGHT` and `CURSOR_ENTER`, VOLUME_UP, VOLUME_DOWN and MUTE send `VOLUME_UP`,
  `VOLUME_DOWN` and `MUTE_TOGGLE`
- **AND** POWER sends `toggle`, PREV sends `REWIND_BEGIN`, PLAY sends `PLAY_PAUSE`, NEXT sends
  `FAST_FORWARD_BEGIN`, STOP sends `STOP`, MENU sends `CONTEXT_MENU`, CHANNEL_UP and
  CHANNEL_DOWN send `CHANNEL_UP` and `CHANNEL_DOWN`, HOME sends `HOME`

### Requirement: UI page of the remote entity
The remote entity SHALL have one UI page `Main` with a grid of 1 by 4 and one text button in each
row: App Switcher, Screensaver, Control Center and Guide, which send `APP_SWITCHER`,
`SCREENSAVER`, `CONTROL_CENTER` and `GUIDE`.

#### Scenario: The page
- **WHEN** a user opens the remote entity on the Remote
- **THEN** the page `Main` shows the buttons App Switcher, Screensaver, Control Center and Guide,
  which send `APP_SWITCHER`, `SCREENSAVER`, `CONTROL_CENTER` and `GUIDE`

### Requirement: State of the remote entity
The entity SHALL be `UNAVAILABLE` while the device is not available (see `remote-presence`),
`OFF` while the Apple TV is asleep, and `ON` otherwise.

#### Scenario: The Apple TV goes to sleep
- **WHEN** a connected Apple TV goes to sleep
- **THEN** the remote entity changes to `OFF`

### Requirement: On, off and toggle
The commands `on` and `off` SHALL turn the Apple TV on and off. `toggle` SHALL turn it off when
it is awake, and on in each other case. The power state of a command that worked SHALL count until
the Apple TV reports its state.

#### Scenario: Toggle with an unknown power state
- **WHEN** a Remote sends `toggle` while the power state of the Apple TV is not known
- **THEN** the driver turns the Apple TV on

### Requirement: Command names in send_cmd
A command name in `send_cmd` or `send_cmd_sequence` SHALL be a simple command of the driver, written
exactly, or a media player command id without a parameter, in any case. A name with the prefix
`remote.`, and a media player command that needs a parameter, SHALL each be answered with code 400.
For the prefix the text SHALL be `Unsupported command: "<command>"`.

#### Scenario: A media player command id
- **WHEN** a Remote sends `send_cmd` with the command `Play_Pause`
- **THEN** the driver runs the media player command `play_pause`

#### Scenario: A command that needs a parameter
- **WHEN** a Remote sends `send_cmd` with the command `seek`
- **THEN** it receives code 400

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

### Requirement: Limits of a button run
The driver SHALL lower a `repeat` above 20 to 20 and a `delay` above 5 s to 5 s. A `hold` above
10 s SHALL be lowered to 10 s. A `send_cmd_sequence` SHALL have at most 200 presses, counted as
the number of entries times the repeat that is used; a longer one SHALL be refused with code 400
and `Sequence too long: <n> presses, the limit is 200`.

#### Scenario: A repeat above the limit
- **WHEN** a Remote sends `send_cmd` with `repeat: 50`
- **THEN** the command runs 20 times

#### Scenario: A sequence that is too long
- **WHEN** a Remote sends `send_cmd_sequence` with 11 entries and `repeat: 20`
- **THEN** it receives code 400 with `Sequence too long: 220 presses, the limit is 200`

### Requirement: A repeat of 4 runs once
A `repeat` of exactly 4 SHALL run once, because the Remote sends 4 for a held button. This rule
SHALL apply with and without press-and-hold.

#### Scenario: A held button without press-and-hold
- **WHEN** a Remote sends `send_cmd` with `CURSOR_DOWN` and `repeat: 4`
- **THEN** the driver sends one key press

### Requirement: Repeat and delay of a sequence
A `send_cmd_sequence` with a repeat SHALL send the whole sequence that many times. The `delay`
SHALL be the pause between two commands of the run, not before the first one.

#### Scenario: A sequence with a repeat
- **WHEN** a Remote sends `send_cmd_sequence` with `A`, `B` and `repeat: 2`
- **THEN** the driver runs `A B A B`

### Requirement: The hold parameter
A `hold` greater than 0 SHALL hold each key command of the run for that time. It SHALL NOT apply to
the volume keys, to `PLAY_PAUSE_KEY` or to a command that sends no key. A `hold` SHALL replace the
hold time of `PLAY_PAUSE_HOLD` (see `media-player`), and `PLAY_PAUSE_HOLD` SHALL always count as a
long run (see `command-execution`).

#### Scenario: A held Select key
- **WHEN** a Remote sends `send_cmd` with `CURSOR_ENTER` and `hold: 1500`
- **THEN** the driver keeps the Select key down for 1.5 s

#### Scenario: PLAY_PAUSE_HOLD with a hold
- **WHEN** a Remote sends `send_cmd` with `PLAY_PAUSE_HOLD` and `hold: 3000`
- **THEN** the driver keeps the Play/Pause key down for 3 s
- **AND** a new command for the Apple TV ends this hold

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
