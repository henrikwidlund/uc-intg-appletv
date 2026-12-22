# press-and-hold Specification

## Purpose

Defines how a held button of the remote entity or the media player acts on the Apple TV when
press-and-hold is on, and how the driver makes sure that a held key or a fast forward or rewind
always ends, except in the limits below.

## Requirements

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

### Requirement: A held key is a long press
With press-and-hold on, a held `CURSOR_UP`, `CURSOR_DOWN`, `CURSOR_LEFT`, `CURSOR_RIGHT`,
`CURSOR_ENTER`, `BACK`, `HOME` or `PLAY_PAUSE_KEY` SHALL send the key down at the hold and the
key up at the release, as a long press on the Apple TV remote. The key up SHALL be sent before
the next command runs. A release that comes before the key down was sent SHALL send the key up
right after it.

#### Scenario: A held Select key
- **WHEN** a user holds the d-pad middle button of the Remote, which sends `CURSOR_ENTER`
- **THEN** the Apple TV gets the Select key down at the hold and the key up at the release

### Requirement: A held seek runs until the release
With press-and-hold on, a held fast forward or rewind (`FAST_FORWARD_BEGIN`, `REWIND_BEGIN`,
`FAST_FORWARD`, `REWIND`) SHALL begin at the hold and end at the release. The end SHALL be sent
after the begin, SHALL never be skipped, SHALL never be refused for a full queue and SHALL NOT
wake the Apple TV.

#### Scenario: The NEXT button held
- **WHEN** a user holds the NEXT button of the Remote and then lets go
- **THEN** the driver begins a fast forward at the hold and ends it at the release

### Requirement: A held volume or skip button repeats
With press-and-hold on, a held `VOLUME_UP` or `VOLUME_DOWN` SHALL run once and then again, with a
pause of 300 ms after each step. A held `SKIP_FORWARD` or `SKIP_BACKWARD` SHALL do the same with a
pause of 200 ms. The first step SHALL be sent also when the release or a new command comes before
it. The repeat SHALL end at the release, at a new command, at `stop_send`, at a failed call and when
the connection closes.

#### Scenario: Volume up held
- **WHEN** a user holds the VOLUME_UP button of the Remote
- **THEN** the driver sends one volume step at the hold, then one more step after each pause of
  300 ms, until the release

### Requirement: Other held commands run once
With press-and-hold on, a held command that is not a key, seek, volume or skip command SHALL run
once, as a tap, and its release SHALL do nothing.

#### Scenario: A held Control Center button
- **WHEN** a user holds a button that sends `CONTROL_CENTER`
- **THEN** Control Center opens once

### Requirement: stop_send without a held button
With press-and-hold on, a `stop_send` to the remote entity while it holds no button SHALL end the
long runs (see `command-execution`) of the device that run or wait, and SHALL be answered with code
200, also when nothing runs.

#### Scenario: Stop a sequence
- **WHEN** a `send_cmd_sequence` with 10 presses runs and a Remote sends `stop_send` to the remote
  entity
- **THEN** the sequence ends and the Remote receives code 200

### Requirement: Every exit ends a kept hold
A kept hold is a held key, fast forward, rewind or repeat that waits for its release. It SHALL end
at its release, at the next hold, at a disconnect that a Remote asks for, when the connection
closes, and when the device is stopped or removed. A new hold SHALL end the kept hold before the
check of the queue limit, also when the new hold is then dropped. At a disconnect that a Remote
asks for while connected, the hold SHALL end before the connection closes.

#### Scenario: Standby during a held fast forward
- **WHEN** the Remote goes to standby while the user holds the NEXT button
- **THEN** the driver sends the end of the fast forward before it closes the connection

#### Scenario: A new hold with a full queue
- **WHEN** a key is held and a new hold comes while 8 commands wait
- **THEN** the driver ends the held key, and the new hold is dropped and answered with code 200

### Requirement: A hold begin is not sent after a close
When the connection closes while the begin of a held button waits to be sent, the begin SHALL NOT
be sent later, also not after a reconnect. The driver SHALL log
`[<name>] <command> not sent: the connection closed after the hold of the button`.

#### Scenario: The connection closes before the hold is sent
- **WHEN** the connection closes while the begin of a held button waits to be sent
- **THEN** the begin is not sent later, also not after a reconnect, and the log has the info line
  `[<name>] <command> not sent: the connection closed after the hold of the button`

### Requirement: The library releases a hold that the Remote no longer sends
The library SHALL release a hold about 300 ms after the last repeat of the held button from the
Remote. It SHALL also release it when the Remote goes away, when another command comes for an
entity of the same device, when the entity is removed and when the driver stops. The driver SHALL
handle each of these releases as the release of the button.

#### Scenario: The release of the Remote is lost
- **WHEN** a key is held and no repeat and no `stop_send` comes from the Remote for 300 ms
- **THEN** the library releases the hold, and the driver sends the key up

### Requirement: Lost ends are sent later
A key up or a seek end that may not have reached the Apple TV SHALL be kept, because tvOS keeps a
key down and a seek running until the same pairing ends it. The driver SHALL send each kept end
before the calls of the next command, and at the next connect, in a fixed order. An end that the
Apple TV refused SHALL be dropped. A send SHALL stop after the first timeout and keep the ends
after it.

#### Scenario: The network breaks during a held key
- **WHEN** the connection is lost while a key is held, and the driver connects again
- **THEN** the driver sends the key up of that key on the new connection

### Requirement: Known limit without Companion
Over MRP, a key up counts as sent as soon as it is queued to be sent. So when Companion is not
open and the connection is lost without a close while a key is held, the key up SHALL NOT be
kept, and the key can stay down on the Apple TV after the reconnect. With Companion open, keys go
over Companion and this does not happen.

#### Scenario: A silent loss over MRP only
- **WHEN** only MRP is open, a key is held, and the connection is lost without a close before the
  key up reaches the Apple TV
- **THEN** the driver does not send that key up again after the reconnect

### Requirement: Back and Home ends wait while the Apple TV is asleep
A kept key up of `BACK` or `HOME` SHALL NOT be sent while the Apple TV is asleep, or while the
power state of the current Companion connection is still being read, because this key up wakes
the Apple TV. It SHALL be sent when the Apple TV is awake, or when the power state stays unknown
after the read. Other kept ends SHALL be sent as usual.

#### Scenario: A kept Home key up while the Apple TV is asleep
- **WHEN** a key up of `HOME` is kept and the driver connects to an Apple TV that is asleep
- **THEN** the driver does not send that key up until the Apple TV wakes

### Requirement: Kept ends at the stop of a device
When a device is stopped, removed or the driver stops, the driver SHALL send the kept ends once
on the open connection, except `BACK` and `HOME` ends while they wait, and only log the result.
The driver stop waits for this within its limit (see `driver-runtime`). Without a connection the
kept ends SHALL be lost.

#### Scenario: Driver stop during a held key
- **WHEN** the driver gets SIGTERM while a user holds `CURSOR_UP`
- **THEN** the driver sends the key up of Up before it ends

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
