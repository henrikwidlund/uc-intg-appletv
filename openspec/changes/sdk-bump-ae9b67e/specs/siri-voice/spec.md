# Spec Delta

## MODIFIED Requirements

### Requirement: A close before the Siri start has its own text
When the connection closes while a session waits for the connect, the session SHALL end with
`The connection to the Apple TV closed before Siri started` and the log SHALL have
`[<name>] Siri session <id> not started: connection closed`. A close while Siri starts, or before
audio of the session was sent to Siri, SHALL end the session with the same text. While the Apple
TV is connected, a connect that comes in the wait of a requested disconnect keeps the connection:
the session SHALL go on.

#### Scenario: A disconnect before the start
- **WHEN** the Remote asks to disconnect, or a new configuration needs a reconnect, while a session
  waits for the connect, and no connect comes in the wait of the disconnect
- **THEN** the session ends with `The connection to the Apple TV closed before Siri started`
- **AND** the log has the info line `[<name>] Siri session <id> not started: connection closed`

#### Scenario: A connect in the wait of a disconnect
- **GIVEN** the Apple TV is connected and a session waits to start Siri
- **WHEN** the Remote asks to disconnect and then to connect, within the wait of the disconnect
- **THEN** the connection stays, and the session goes on to the start of Siri
