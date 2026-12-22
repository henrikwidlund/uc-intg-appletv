# Spec Delta

## MODIFIED Requirements

### Requirement: Error texts of a session
A session SHALL end with `SERVICE_UNAVAILABLE` when Siri is off on the Apple TV, when the Apple TV
does not start to listen, when the connection closes while the session waits for the connect (also
for a requested disconnect or a new configuration) or while Siri starts, and when the device has
stopped. A session without audio SHALL end with `UNEXPECTED_ERROR` and `No audio from the Remote`,
unless it was replaced or aborted. Other errors of Siri SHALL give `UNEXPECTED_ERROR`.

#### Scenario: A stopped device
- **WHEN** the device of the voice entity stops during a session
- **THEN** the session ends with `SERVICE_UNAVAILABLE` and the text of a device that has
  stopped (see `command-execution`)

#### Scenario: A close during the start of Siri
- **WHEN** the connection closes while Siri starts
- **THEN** the session ends with `SERVICE_UNAVAILABLE` and the text
  `The connection to the Apple TV closed before Siri started`
- **AND** the log has the warning `[<name>] Siri failed: <error>`

#### Scenario: A close after the start of Siri
- **WHEN** the connection closes after Siri has started, while audio is sent or Siri ends
- **THEN** the session ends with `UNEXPECTED_ERROR` and the text of the error
- **AND** the log has the warning `[<name>] Siri failed: <error>`

### Requirement: Siri off and a Siri that does not listen have their own texts
When Siri is off on the Apple TV, the session SHALL end with
`Siri is off on the Apple TV: Settings > General > Siri` and the log SHALL warn
`[<name>] Siri failed: <error>`. When the Apple TV does not start to record, the text SHALL be
`Apple TV did not start listening, check that Siri is on: Settings > General > Siri` and the
warning `[<name>] Siri failed: <error>. Is Siri on in the Apple TV settings?`

#### Scenario: Siri is off
- **WHEN** a session starts while Siri is off in the settings of the Apple TV
- **THEN** it ends with `SERVICE_UNAVAILABLE` and the text
  `Siri is off on the Apple TV: Settings > General > Siri`
- **AND** the log has the warning `[<name>] Siri failed: <error>`

#### Scenario: The Apple TV does not listen
- **WHEN** Siri starts, but the Apple TV does not start to record
- **THEN** the session ends with `SERVICE_UNAVAILABLE` and the text
  `Apple TV did not start listening, check that Siri is on: Settings > General > Siri`
- **AND** the log has the warning
  `[<name>] Siri failed: <error>. Is Siri on in the Apple TV settings?`

### Requirement: Siri failures are logged
An error of Siri that has no text of its own SHALL be logged as `[<name>] Siri failed: <error>`,
and a session without audio as `[<name>] Siri session <id>: no audio from the Remote`.

#### Scenario: No audio
- **WHEN** the audio of a session ends before a chunk was sent to Siri
- **THEN** the session ends with `UNEXPECTED_ERROR` and the text `No audio from the Remote`
- **AND** the log has the warning `[<name>] Siri session <id>: no audio from the Remote`

#### Scenario: Another error of Siri
- **WHEN** Siri fails for a reason that has no text of its own, while the protocols are connected
- **THEN** the session ends with `UNEXPECTED_ERROR` and the text of the error
- **AND** the log has the warning `[<name>] Siri failed: <error>`

### Requirement: A close before the Siri start has its own text
When the connection closes while a session waits for the connect, the session SHALL end with
`The connection to the Apple TV closed before Siri started` and the log SHALL have
`[<name>] Siri session <id> not started: connection closed`. A close while Siri starts SHALL end
the session with the same text.

#### Scenario: A disconnect before the start
- **WHEN** the Remote asks to disconnect, or a new configuration needs a reconnect, while a session
  waits for the connect
- **THEN** the session ends with `The connection to the Apple TV closed before Siri started`
- **AND** the log has the info line `[<name>] Siri session <id> not started: connection closed`
