# Spec Delta

## MODIFIED Requirements

### Requirement: A device that no Remote uses is disconnected
When no Remote uses the device anymore after the driver connected it for a Remote, the driver SHALL
log `[<key>] not used by an awake Remote, disconnecting` at debug level and close the connection, as
for a requested disconnect (see `device-connection`). A standby that the driver finds together
with its end has its own rule (see "A standby that has ended by the time the driver looks counts
as a standby").

#### Scenario: The Remote goes to standby
- **WHEN** the only Remote that uses the device sends `enter_standby`
- **THEN** the driver closes the connection to the Apple TV

### Requirement: A standby that has ended by the time the driver looks counts as a standby
When the driver finds a standby of the last Remote together with its end, it SHALL end each long
remote run that sends and each kept hold whose run started, and SHALL keep the commands that wait
(see `command-execution`). It SHALL NOT close the connection or stop a running connect, SHALL
read the state again while connected, and SHALL let a waiting voice session go on. A standby
before the driver connected the device for a Remote SHALL NOT disconnect that connection.

#### Scenario: The driver was suspended with the Remote
- **GIVEN** the driver connected the Apple TV for a Remote
- **WHEN** the driver finds `enter_standby` and `exit_standby` of the Remote at once
- **THEN** each long remote run that sends and each kept hold whose run started end as at a
  standby
- **AND** the connection stays open, and the driver reads the state of the Apple TV again

#### Scenario: A connect runs at the wake
- **GIVEN** a connect runs for a Remote, for example after the connection was lost
- **WHEN** the driver finds `enter_standby` and `exit_standby` of the Remote at once
- **THEN** the connect goes on, and a command that waits for it is sent when it has ended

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
