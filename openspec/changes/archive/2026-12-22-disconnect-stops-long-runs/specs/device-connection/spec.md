# Spec Delta

## MODIFIED Requirements

### Requirement: A requested disconnect waits for a running command
When the driver closes a connection because it is not wanted anymore, for example at Remote standby,
it SHALL first wait up to 2 s for a single command that is running, and then close. A long remote
run is ended and not waited for (see `command-execution`). Commands that wait behind it are dropped
(see `command-execution`). A connect or command that comes during the wait SHALL keep the
connection.

#### Scenario: Power off before standby
- **GIVEN** a power off command runs
- **WHEN** the Remote goes to standby
- **THEN** the power off is sent first, then the connection closes
