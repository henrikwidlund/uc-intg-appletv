# Spec Delta

## ADDED Requirements

### Requirement: A restore starts a given-up device without a change
When a restore replaces the configured devices with a backup that differs from them, the driver
SHALL start each device of the backup that was given up after too many panics, once and with a
new count of restarts, and log `[<name>] starting the device again`, also when the backup does not
change that device. A device that was not given up SHALL keep its actor.

#### Scenario: The backup adds another device
- **GIVEN** a device stays unreachable after too many panics
- **WHEN** a user restores a backup that has this device unchanged and one more device
- **THEN** the log has one `[<name>] starting the device again` line for the given-up device
- **AND** both devices have an actor
