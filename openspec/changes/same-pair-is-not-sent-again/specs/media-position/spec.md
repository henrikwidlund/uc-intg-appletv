# Spec Delta

## MODIFIED Requirements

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
