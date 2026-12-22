# Spec Delta

## MODIFIED Requirements

### Requirement: A device that panics too often stays unreachable
A device SHALL be restarted at most 3 times in 10 minutes. At the next panic in that time, the
device is given up: the driver SHALL log a line that starts with
`[<name>] the <part> panicked after 3 restarts in 10 min:` and ends with
`the device stays unreachable until a setup of the device finishes or the driver restarts`, and
delete its cache file. A command for it gets the answer for a device that has stopped (see
`command-execution`).

#### Scenario: The fourth panic
- **GIVEN** the device was restarted 3 times in the last 10 minutes
- **WHEN** it panics again
- **THEN** it is not restarted (given up)

## ADDED Requirements

### Requirement: A finished setup starts a given-up device without a change
When a setup pairs a device that was given up after too many panics, pairs it again or saves its
options, the driver SHALL log `[<name>] starting the device again` and start the device with a new
count of restarts, also when the setup stores the same values. A setup of a device that was not
given up SHALL start nothing.

#### Scenario: The options are saved as they are
- **GIVEN** a device stays unreachable after too many panics
- **WHEN** a user opens "Configure a device" for it and saves the page without a change
- **THEN** the driver logs `[<name>] starting the device again` and starts it with a new count of
  restarts

#### Scenario: A device that runs
- **GIVEN** a device was not given up
- **WHEN** a user saves its options without a change
- **THEN** the device keeps its connection, and the log has no `starting the device again` line

### Requirement: A setup starts a given-up device once
One finished setup SHALL start a given-up device once: the log SHALL have one
`[<name>] starting the device again` line for it. The started device SHALL use the configuration
that the setup stored.

#### Scenario: A given-up device is paired again
- **GIVEN** a device stays unreachable after too many panics
- **WHEN** a user pairs it again
- **THEN** the log has one `[<name>] starting the device again` line
- **AND** the device connects with the new pairing
