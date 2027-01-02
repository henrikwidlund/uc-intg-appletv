# Spec Delta

## ADDED Requirements

### Requirement: A panic in the search handler
A panic in the search handler SHALL be answered with an error by the library, as a panic in the
browse handler is (see `A panic restarts only its device`), and SHALL NOT restart the device.

#### Scenario: A search panics
- **WHEN** the search handler panics
- **THEN** the Remote gets an error, and the device and its entities stay
