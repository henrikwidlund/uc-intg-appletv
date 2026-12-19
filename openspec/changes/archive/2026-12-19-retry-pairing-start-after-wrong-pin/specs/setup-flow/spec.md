# Spec Delta

## MODIFIED Requirements

### Requirement: A wrong PIN asks for the new PIN
For the first two wrong PINs of a setup, the driver SHALL start a new pairing, show the PIN page
again with `The Apple TV did not accept the PIN. Enter the new PIN that it shows now.` and log
`wrong PIN <n> of 3, pairing again: <error>`. Some failed starts of the new pairing SHALL be tried
again (see the requirement `A start after a wrong PIN is tried again for a short time`). Another
error, or an abort, after a wrong PIN SHALL end the setup as it would without the wrong PIN.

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

## ADDED Requirements

### Requirement: A start after a wrong PIN is tried again for a short time
After a wrong PIN, a start of the new pairing that fails because the Apple TV is busy, cannot pair
now or asks to wait, the network is down or changes, a connection is refused or lost, or no answer
comes in time SHALL be tried again after 1 s with the log
`pairing start failed, again in 1s: <error>`. No try SHALL begin later than 10 s after the first.
The 30 s limit SHALL cover all tries of one new pairing. Other failures, and the first start of a
setup, SHALL NOT be tried again.

#### Scenario: A new start that the Apple TV refuses for a short time
- **GIVEN** the user entered one wrong PIN
- **WHEN** the Apple TV refuses the next start of a pairing, and accepts the start 1 s later
- **THEN** the log has `pairing start failed, again in 1s: <error>`, and the PIN page is shown
  again with `The Apple TV did not accept the PIN. Enter the new PIN that it shows now.`

#### Scenario: A new start that the Apple TV still refuses after 10 s
- **GIVEN** the user entered one wrong PIN
- **WHEN** the Apple TV refuses each start of the new pairing with a pairing error for over 10 s
- **THEN** the setup ends with `AUTHORIZATION_ERROR` and
  `The pairing with the Apple TV failed. Try again later.`, the log warns
  `pairing failed: <error>`, and nothing is stored

#### Scenario: Too many tries after a wrong PIN
- **GIVEN** the user entered one wrong PIN
- **WHEN** the Apple TV refuses the next start of a pairing because it allows no more tries
- **THEN** the start is not tried again, and the setup ends with `AUTHORIZATION_ERROR` and
  `The pairing with the Apple TV failed. Try again later.`

#### Scenario: A refused first start
- **WHEN** the Apple TV refuses the first start of a pairing in a setup with a pairing error, for
  example because it is busy
- **THEN** the start is not tried again, and the setup ends with `AUTHORIZATION_ERROR` and
  `The pairing with the Apple TV failed. Try again later.`
