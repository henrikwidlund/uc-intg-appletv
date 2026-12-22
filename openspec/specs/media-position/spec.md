# media-position Specification

## Purpose

Defines how the driver reports the playback position and the length of the media player, so
that the progress bar of the Remote keeps counting smoothly and shows the right position after the
Remote leaves standby.

## Requirements

### Requirement: The position is a whole second with the time of that second
The driver SHALL send `media_position` in whole seconds, rounded down, with
`media_position_updated_at` set to the time at which the Apple TV was at that second. While the
item plays at a rate above 0, that time comes from the position and its time stamp from the Apple
TV, and is never later than now. Two sends in the same second SHALL have the same pair.

#### Scenario: A song plays
- **GIVEN** the Apple TV reported position 10.0 at time T, with rate 1
- **WHEN** the driver builds the position at T + 5.4 s
- **THEN** it sends `media_position` 15 with the time T + 5 s

### Requirement: The time of a position that does not move
When the rate is 0 or below or not known, the time SHALL be the time stamp of the Apple TV, at
most now. Without a time stamp, the driver SHALL use the time of the send. Without a position,
the position SHALL be 0.

#### Scenario: A paused video
- **WHEN** the Apple TV reports a paused video at position 61.7 with a time stamp
- **THEN** the driver sends `media_position` 61 with the time stamp of the Apple TV

### Requirement: The length of the item
The driver SHALL send `media_duration` in whole seconds, rounded, and 0 when the item has no
length, for example live content. It SHALL send the length with a change of the length, the
state, the power or the connection, and not with a change of the position only.

#### Scenario: A live stream
- **WHEN** a live stream plays that reports a length of 0
- **THEN** the driver sends `media_duration` 0

### Requirement: Time format
`media_position_updated_at` SHALL be the time in UTC with milliseconds, cut off, such as
`2026-12-11T10:00:00.250Z`.

#### Scenario: A time with microseconds
- **WHEN** the time of a position is 10:00:00.250999 UTC
- **THEN** `media_position_updated_at` is `...T10:00:00.250Z`

### Requirement: A new item sends the position
A new item SHALL make the driver build the position again, also when no position value changed,
so that the Remote does not keep counting from the item before. The rules below that leave out a
pair still apply.

#### Scenario: The next song at the same position
- **WHEN** the next song starts and the Apple TV reports position 0 as before, with a new time stamp
- **THEN** the Remote gets a new pair with `media_position` 0 and the new time

#### Scenario: The next song with the same position values and a new length
- **WHEN** the next song starts, and the Apple TV reports the same position and time stamp as for
  the song before, and a new length
- **THEN** the Remote gets the new length and no position pair, because it has that pair

### Requirement: A resume sends a new time
A change of the playback state SHALL send the position pair again, so that the Remote keeps
counting from a current time, unless the pair is equal to the sent pair.

#### Scenario: Play after pause
- **WHEN** a paused song at position 42 plays again
- **THEN** the Remote gets the state `PLAYING` with `media_position` 42 and the time at which the song was at 42

### Requirement: A pair that gives the Remote nothing new is left out
The driver SHALL leave out a position pair that is equal to the sent pair (same position and same
time), also with a new state or length. With the same state and length as sent before, while
playing with a length above 0, it SHALL also leave out a pair with the same start (time minus
position, at most 1 ms apart) as the sent pair. A new state or length SHALL send each pair that
is not equal to the sent pair.

#### Scenario: Steady playback
- **WHEN** the Apple TV sends a new value for a song that plays on at the same speed
- **THEN** the driver sends no position, because the Remote keeps counting to the same values

#### Scenario: A seek
- **WHEN** the user seeks to another place in the song
- **THEN** the driver sends the new position pair

#### Scenario: The state changes and the pair is the sent one
- **WHEN** the state changes from `PLAYING` to `PAUSED`, and the position and its time are those of
  the sent pair
- **THEN** the driver sends the state `PAUSED` and no position pair

### Requirement: Positions that the Remote does not keep counting
While the item does not play, or plays with a length of 0 or no length, the driver SHALL leave
out a pair with the same position as the sent pair, with or without a time. While it plays
without a length, it SHALL also leave out a pair with the same start as the sent pair.

#### Scenario: A paused video gets a new time stamp
- **WHEN** the Apple TV reports the same position of a paused video with a new time stamp
- **THEN** the driver sends no position

### Requirement: No position while the Apple TV is asleep
While the Apple TV is asleep, the driver SHALL send no position and no length. The clear of the
media attributes SHALL make the driver forget the sent pair and length, so the next pair is
sent.

#### Scenario: The Apple TV wakes and plays the same item
- **WHEN** the Apple TV wakes and reports the item at the position that was sent before it slept
- **THEN** the driver sends the position pair and the length again

### Requirement: The sent pair is forgotten when a Remote leaves standby or the device connects
The driver SHALL forget the sent position pair when a Remote starts to use the device, for
example after its standby, and when the device is connected. The next pair SHALL reach the
Remotes, because a Remote can show an old pair as the current position after it leaves standby.

#### Scenario: The Remote leaves standby during playback
- **WHEN** a Remote leaves standby while a song plays
- **THEN** the next position pair of the Apple TV is sent, also when it has the same start as the pair sent before the standby
