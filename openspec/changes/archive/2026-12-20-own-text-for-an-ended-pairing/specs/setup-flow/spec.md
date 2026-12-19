# Spec Delta

## MODIFIED Requirements

### Requirement: Other pairing failures have their own texts
Other pairing errors that the Apple TV reports SHALL end the setup with `AUTHORIZATION_ERROR` and
`The pairing with the Apple TV failed. Try again later.` A pairing that gets no answer SHALL give
`TIMEOUT` with the timeout text. Any other error, for which no other requirement of this spec
gives a text, SHALL give `OTHER` and the text of the UC Rust integration library
(`ucr-integration`) for an unexpected failure.

#### Scenario: Too many tries
- **WHEN** the Apple TV refuses the pairing because it allows no more tries
- **THEN** the setup ends with `AUTHORIZATION_ERROR` and `The pairing with the Apple TV failed. Try again later.`

## ADDED Requirements

### Requirement: A pairing that the Apple TV ends has its own text
When the connection to the Apple TV closes while a pairing starts or after the PIN was sent, the
setup SHALL end with the error kind `OTHER` and the text
`The Apple TV ended the pairing. Try again.` Nothing SHALL be stored. The log SHALL warn
`pairing failed: <error>`.

#### Scenario: The Apple TV closes the connection after the PIN
- **WHEN** the Apple TV closes the connection after the user entered the PIN
- **THEN** the setup ends with `OTHER` and `The Apple TV ended the pairing. Try again.`, the log
  warns `pairing failed: <error>`, and nothing is stored
