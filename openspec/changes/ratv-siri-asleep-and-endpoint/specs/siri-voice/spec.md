# Spec Delta

## MODIFIED Requirements

### Requirement: The Remote records only after the Siri start
The driver SHALL tell the Remote that it is ready (assistant event `ready`) only after the Siri
start was sent to the Apple TV. Over Companion the answer of the Apple TV to the start can come
after `ready`; over MRP the audio waits until the Apple TV records. Each audio chunk SHALL go to
Siri in its order. An empty audio chunk SHALL be skipped.

#### Scenario: A normal session
- **WHEN** a Remote starts a voice session, sends audio after `ready` and ends the audio
- **THEN** Siri gets the audio, and the Remote receives the assistant event `finished` when Siri has
  ended

#### Scenario: The Apple TV refuses the start after ready
- **WHEN** the Apple TV answers the Siri start over Companion with an error after the Remote
  received `ready`, or has not answered it after 5 s while the session still runs
- **THEN** the session ends with an assistant error event with the code `UNEXPECTED_ERROR` and
  the text of the error
- **AND** the log has the warning `[<name>] Siri failed: <error>`

### Requirement: No audio is dropped
The driver SHALL send all audio of a session to Siri until Siri ends, the Apple TV stops
listening, or the session is aborted. Up to 256 chunks SHALL wait to be sent to Siri. While these
are full, the driver SHALL wait and SHALL NOT drop a chunk; the audio queue of the library (64
chunks) then fills, and when it is full the library ends the session with an error.

#### Scenario: A slow Apple TV
- **WHEN** Siri takes the audio slower than the Remote sends it
- **THEN** each chunk reaches Siri in order, or the session ends with an error when both queues are
  full

### Requirement: When Siri ends
Siri SHALL end at the end of the audio, when no audio comes for 10 s, when the Apple TV stops
listening (over Companion), when a Back or Menu press that the driver sends over Companion ends
Siri, and when the session is aborted. The library SHALL end a session with `TIMEOUT` at the time
limit that `voice_start` gives, 30 s when it gives none.

#### Scenario: The Remote stops sending
- **WHEN** no audio chunk arrives for 10 s during a session
- **THEN** the driver ends Siri on the Apple TV

#### Scenario: Back during a session
- **WHEN** the driver sends a Back or Menu press over Companion while a session holds Siri over
  Companion
- **THEN** Siri closes on the Apple TV, and the audio that the Remote sends after it does not
  reach Siri
- **AND** the session ends with `finished` at its next audio chunk

### Requirement: Error texts of a session
A session SHALL end with `SERVICE_UNAVAILABLE` when Siri is off on the Apple TV, when the Apple TV
does not start to listen, when the connection closes while the session waits for the connect (also
for a requested disconnect or a new configuration) or before audio went to Siri, and when the
device has stopped. A session without audio SHALL end with `UNEXPECTED_ERROR` and
`No audio from the Remote`, unless it was replaced or aborted. Siri errors with no own text SHALL
give `UNEXPECTED_ERROR`.

#### Scenario: A stopped device
- **WHEN** the device of the voice entity stops during a session
- **THEN** the session ends with `SERVICE_UNAVAILABLE` and the text of a device that has
  stopped (see `command-execution`)

#### Scenario: A close during the start of Siri
- **WHEN** the connection closes while Siri starts, or after the start and before the first audio
  chunk of the session was sent to Siri, also in a session that ends without audio
- **THEN** the session ends with `SERVICE_UNAVAILABLE` and the text
  `The connection to the Apple TV closed before Siri started`
- **AND** the log has the warning `[<name>] Siri failed: <error>`

#### Scenario: A close after the start of Siri
- **WHEN** the connection closes after an audio chunk of the session was sent to Siri, while more
  audio is sent or Siri ends, also when the Apple TV had not answered the start yet
- **THEN** the session ends with `UNEXPECTED_ERROR` and the text of the error
- **AND** the log has the warning `[<name>] Siri failed: <error>`

### Requirement: A close before the Siri start has its own text
When the connection closes while a session waits for the connect, the session SHALL end with
`The connection to the Apple TV closed before Siri started` and the log SHALL have
`[<name>] Siri session <id> not started: connection closed`. A close while Siri starts, or before
audio of the session was sent to Siri, SHALL end the session with the same text.

#### Scenario: A disconnect before the start
- **WHEN** the Remote asks to disconnect, or a new configuration needs a reconnect, while a session
  waits for the connect
- **THEN** the session ends with `The connection to the Apple TV closed before Siri started`
- **AND** the log has the info line `[<name>] Siri session <id> not started: connection closed`

## ADDED Requirements

### Requirement: Siri wakes a sleeping Apple TV
When the Apple TV is asleep at the Siri start over Companion, the driver SHALL wake it and start
Siri one more time in the same session when it is awake. The wake and the wait for the awake state
SHALL take at most 15 s together. The Remote SHALL get `ready` only after that start. When the
Apple TV is not awake in time, or is asleep again at that start, the session SHALL end with
`SERVICE_UNAVAILABLE` and the text `Apple TV did not wake up in time for Siri`.

#### Scenario: The voice button while the Apple TV sleeps
- **GIVEN** the Apple TV is asleep and connected over Companion
- **WHEN** a Remote starts a voice session
- **THEN** the Apple TV wakes, and the Remote receives `ready` after the Apple TV is awake
- **AND** the audio that the Remote sends after `ready` reaches Siri
- **AND** the log has the info lines `[<name>] Siri session <id>: Apple TV is asleep, waking it`
  and `[<name>] Siri session <id>: Apple TV is awake after <ms> ms`

#### Scenario: The Apple TV does not wake
- **GIVEN** the Apple TV is asleep and connected over Companion
- **WHEN** a Remote starts a voice session and the Apple TV is not awake 15 s after the driver
  started to wake it
- **THEN** the session ends with `SERVICE_UNAVAILABLE` and the text
  `Apple TV did not wake up in time for Siri`, with no `ready` event
- **AND** the log has the warning `[<name>] Siri failed: <error>`

### Requirement: A session that ends during the wake does not start Siri
While the driver wakes a sleeping Apple TV for a session, an abort and a new session of the same
Remote SHALL end the wait at once, and a disconnect or a lost connection SHALL end it when the
connection or its Companion part closes. The session SHALL NOT start Siri then. After an abort or
a new session it SHALL end without an error. After a close it SHALL end with `SERVICE_UNAVAILABLE`
and `The connection to the Apple TV closed before Siri started`.

#### Scenario: An abort during the wake
- **GIVEN** a session waits for a sleeping Apple TV to wake
- **WHEN** the Remote aborts the session
- **THEN** the driver does not start Siri
- **AND** the log has the info line `[<name>] Siri session <id> aborted`

#### Scenario: A disconnect during the wake
- **GIVEN** a session waits for a sleeping Apple TV to wake
- **WHEN** the Remote asks to disconnect and the driver closes the connection
- **THEN** the session ends with `SERVICE_UNAVAILABLE` and the text
  `The connection to the Apple TV closed before Siri started`
- **AND** the log has the info line `[<name>] Siri session <id> not started: connection closed`

#### Scenario: Companion closes during the wake
- **GIVEN** a session waits for a sleeping Apple TV to wake
- **WHEN** the Companion connection closes and the MRP connection stays open
- **THEN** the driver does not start Siri over MRP
- **AND** the session ends with `SERVICE_UNAVAILABLE` and the text
  `The connection to the Apple TV closed before Siri started`

### Requirement: A session ends when the Apple TV stops listening
Over Companion, when the Apple TV tells that it stopped listening after the first audio chunk of
the session was sent to Siri, the driver SHALL send no more audio of the session, end Siri on the
Apple TV and end the session with the assistant event `finished`. Audio of the session that still
waits SHALL be dropped. A signal that comes before the first audio chunk SHALL be ignored. A Siri
session over MRP SHALL NOT end on this signal.

#### Scenario: The user holds the voice button after the question
- **WHEN** the Remote still sends audio after the Apple TV stopped listening
- **THEN** the driver ends Siri on the Apple TV at once and does not wait for the end of the audio
- **AND** the Remote receives the assistant event `finished`

#### Scenario: A late signal of the session before
- **WHEN** the Apple TV tells that it stopped listening before the first audio chunk of a new
  session was sent to Siri
- **THEN** the session goes on, and its audio reaches Siri
