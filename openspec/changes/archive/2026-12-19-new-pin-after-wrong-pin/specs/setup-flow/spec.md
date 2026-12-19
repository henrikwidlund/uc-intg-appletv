# Spec Delta

## MODIFIED Requirements

### Requirement: A failed pairing ends the setup with a kind and a text
A failed pairing SHALL end the setup with an error kind and an English text: the third wrong PIN of
a setup with `AUTHORIZATION_ERROR` and `The Apple TV did not accept the PIN.`, and a socket error
(for example a refused connect, a reset connection or a network that is down) with
`CONNECTION_REFUSED` and
`The Apple TV could not be reached. Make sure it is on and on the same network.` Nothing SHALL be
stored. The log SHALL warn `pairing failed: <error>`.

#### Scenario: A wrong PIN
- **GIVEN** the user entered two wrong PINs in this setup
- **WHEN** the user enters a third PIN that the Apple TV does not accept
- **THEN** the setup ends with `AUTHORIZATION_ERROR` and `The Apple TV did not accept the PIN.`,
  the log warns `pairing failed: <error>`, and nothing is stored

#### Scenario: An Apple TV that cannot be reached
- **WHEN** the Apple TV refuses the connect, or resets the connection during the pairing
- **THEN** the setup ends with `CONNECTION_REFUSED` and `The Apple TV could not be reached. Make sure it is on and on the same network.`

## ADDED Requirements

### Requirement: A wrong PIN asks for the new PIN
Another error, or an abort, after a wrong PIN SHALL end the setup as it would without the wrong PIN.
For the first and the second wrong PIN of a setup, the driver SHALL start a new pairing, with the
page `Connecting to <name>` and its 30 s limit, and show the PIN page again with the error
`The Apple TV did not accept the PIN. Enter the new PIN that it shows now.` The log SHALL have
`wrong PIN <n> of 3, pairing again: <error>`.

#### Scenario: A wrong PIN, then the new PIN
- **WHEN** the user enters a wrong PIN, and then the new PIN that the Apple TV shows
- **THEN** the PIN page is shown again with
  `The Apple TV did not accept the PIN. Enter the new PIN that it shows now.`, the log has
  `wrong PIN 1 of 3, pairing again: <error>`, and the setup goes on with the new PIN

#### Scenario: Another error after a wrong PIN
- **GIVEN** the user entered one wrong PIN
- **WHEN** the Apple TV resets the connection when the next PIN is sent
- **THEN** the setup ends with `CONNECTION_REFUSED` and nothing is stored

#### Scenario: An abort after a wrong PIN
- **GIVEN** the PIN page is shown again after a wrong PIN
- **WHEN** the Remote aborts the setup
- **THEN** the pairing ends and nothing is stored
