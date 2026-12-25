# Spec Delta

## MODIFIED Requirements

### Requirement: A Remote use, a command or a standby ends the wait
When a Remote starts to use the device or a command comes while the next connect waits, the driver
SHALL connect at once, and the waits SHALL start again from 0.5 s. A disconnect that a Remote asks
for (standby) SHALL stop a running or waiting connect and plan no further connect. A standby that
the driver finds together with its end has its own rule (see `remote-presence`).

#### Scenario: A Remote or a command ends the wait
- **GIVEN** a connect failed and the next connect waits
- **WHEN** a Remote leaves standby or a command comes
- **THEN** the driver connects at once, and the waits start again from 0.5 s

#### Scenario: The Remote goes to standby
- **WHEN** the Remote goes to standby while a connect runs or the next connect waits
- **THEN** the connect stops and no further connect is planned
