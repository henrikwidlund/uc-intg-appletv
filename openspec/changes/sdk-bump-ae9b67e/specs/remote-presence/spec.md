# Spec Delta

## ADDED Requirements

### Requirement: A standby that has ended by the time the driver looks counts as a standby
When the driver finds a standby of the last Remote together with its end, for example after it
was suspended with the Remote, it SHALL end a long remote run and a held button and SHALL NOT send
a command that waits behind another, as at any standby. While the Apple TV is connected, it SHALL
keep the connection, read the state again, and let a waiting voice session go on. A
standby before the driver connected the device for a Remote SHALL NOT disconnect that connection.

#### Scenario: The driver was suspended with the Remote
- **GIVEN** the driver connected the Apple TV for a Remote
- **WHEN** the driver finds `enter_standby` and `exit_standby` of the Remote at once
- **THEN** a long remote run and a held button end as at a standby
- **AND** the connection stays open, and the driver reads the state of the Apple TV again

#### Scenario: The voice button wakes the Remote
- **GIVEN** the driver connected the Apple TV for a Remote and was suspended with it
- **WHEN** the voice button wakes the Remote, and the driver finds `enter_standby`,
  `exit_standby` and `voice_start` at once
- **THEN** the voice session does not end with
  `The connection to the Apple TV closed before Siri started`

#### Scenario: A standby before the connect
- **GIVEN** the Remote went to standby before the driver connected the Apple TV for it
- **WHEN** the Remote leaves standby and the driver connects
- **THEN** the driver does not disconnect
