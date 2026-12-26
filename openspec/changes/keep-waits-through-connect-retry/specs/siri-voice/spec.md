# Spec Delta

## ADDED Requirements

### Requirement: A session waits for the connect that follows at once
A connect that the driver retries at once is one that fails, not for the pairing or a network
that is not ready, after a Remote asked for the device during it. A voice session that waits for
it SHALL start Siri after the next connect. So SHALL a session when a press, or a Remote that
asks for the device, starts a new connect before the session has seen the failed connect. Only
the last connect counts; the failed connect SHALL NOT end the session. The wait SHALL take at most
10 s.

#### Scenario: The next connect works
- **GIVEN** a voice session waits for a connect that the driver retries at once, for example
  because the Remote left standby while it ran
- **WHEN** the next connect works within 10 s of the voice start
- **THEN** the session starts Siri when that connect has ended
- **AND** the audio that the Remote sends after `ready` reaches Siri, and the session does not end
  with `No audio from the Remote`

#### Scenario: The failed connect does not end the session
- **GIVEN** a voice session waits for a connect that the driver retries at once
- **WHEN** that connect fails
- **THEN** the session does not end with
  `The connection to the Apple TV closed before Siri started` and does not end with the text of a
  missing connection, but waits for the next connect

#### Scenario: The Apple TV sleeps
- **GIVEN** a voice session waits for a connect that the driver retries at once, and the Apple TV
  is asleep
- **WHEN** the next connect works within 10 s of the voice start
- **THEN** the driver wakes the Apple TV and starts Siri, as for a session that did not wait

#### Scenario: The next connect fails too
- **GIVEN** a voice session waits for a connect that the driver retries at once
- **WHEN** the next connect fails within 10 s of the voice start, not for the pairing and not
  because the network is not ready, no Remote asked for the device during it, and no press or
  Remote starts a new connect before the session has seen that failure
- **THEN** the session ends with `SERVICE_UNAVAILABLE` and the text of a missing connection

#### Scenario: An abort during the next connect
- **GIVEN** a voice session waits for a connect that the driver retries at once
- **WHEN** the Remote aborts the session while the next connect runs
- **THEN** the driver does not start Siri, and the session ends without an error
