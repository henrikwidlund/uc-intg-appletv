# Spec Delta

## MODIFIED Requirements

### Requirement: Every exit ends a kept hold
A kept hold is a held key, fast forward, rewind or repeat that waits for its release. It SHALL end
at its release, at the next hold, at a disconnect that a Remote asks for, when the connection
closes, and when the device is stopped or removed. A new hold SHALL end the kept hold before the
check of the queue limit, also when the new hold is dropped. At such a disconnect while
connected, the hold SHALL end before the connection closes. For a standby found with its end, see
`command-execution`.

#### Scenario: Standby during a held fast forward
- **WHEN** the Remote goes to standby while the user holds the NEXT button
- **THEN** the driver sends the end of the fast forward before it closes the connection

#### Scenario: A new hold with a full queue
- **WHEN** a key is held and a new hold comes while 8 commands wait
- **THEN** the driver ends the held key, and the new hold is dropped and answered with code 200
