# Spec Delta

## ADDED Requirements

### Requirement: A 503 answer names why the device cannot be used
A 503 answer for an entity of an Apple TV with a pairing error SHALL have the text code
`DEVICE_UNAUTHORIZED`. A 503 answer for an entity of an Apple TV that is shown as unavailable
because it cannot be reached, or because it was given up after too many panics, SHALL have the
text code `DEVICE_UNREACHABLE`. The status code and the text of the answer stay as they are.

#### Scenario: A command after a pairing error
- **GIVEN** the Apple TV rejected its pairing
- **WHEN** a Remote sends a command for its media player
- **THEN** it receives code 503 with the text code `DEVICE_UNAUTHORIZED` and a text that ends with
  `Pairing is not valid, pair the Apple TV again`

#### Scenario: A command for a given-up device
- **GIVEN** the driver gave up the Apple TV after too many panics
- **WHEN** a Remote sends a command for its media player
- **THEN** it receives code 503 with the text code `DEVICE_UNREACHABLE` and a text that ends with
  `The Apple TV is not available`
