# Spec Delta

## MODIFIED Requirements

### Requirement: A hold begin is not sent after a close
When the connection closes while the begin of a held button waits to be sent, the begin SHALL NOT
be sent later, also not after a reconnect. The driver SHALL log
`[<name>] <command> not sent: the connection closed after the hold of the button`. A connect that
the driver retries at once is one that fails, not for the pairing or a network that is not ready,
after a Remote asked for the device during it. It is no such close: the begin SHALL be sent after
the next connect, within 10 s of the hold.

#### Scenario: The connection closes before the hold is sent
- **WHEN** the connection closes while the begin of a held button waits to be sent
- **THEN** the begin is not sent later, also not after a reconnect, and the log has the info line
  `[<name>] <command> not sent: the connection closed after the hold of the button`

#### Scenario: A held button wakes the Remote during a connect that fails
- **GIVEN** press-and-hold is on, and the begin of a held volume button waits for a connect that
  the driver retries at once, for example because the Remote left standby while it ran
- **WHEN** the next connect works within 10 s of the hold
- **THEN** the driver sends the volume steps on that connect until the release
- **AND** the log has no line `[<name>] <command> not sent: the connection closed after the hold
  of the button`

#### Scenario: A held fast forward
- **GIVEN** press-and-hold is on, and the begin of a held NEXT button waits for a connect that the
  driver retries at once
- **WHEN** the next connect works within 10 s of the hold, and the user then lets go
- **THEN** the driver begins the fast forward on that connect and ends it at the release

#### Scenario: The user lets go before the connect fails
- **GIVEN** press-and-hold is on, and the begin of a held NEXT button waits for a connect that the
  driver retries at once
- **WHEN** the user lets go before that connect fails, and the next connect works within 10 s of
  the hold
- **THEN** the driver begins the fast forward on the next connect and then ends it

#### Scenario: The next connect fails too
- **GIVEN** press-and-hold is on, and the begin of a held button waits for a connect that the
  driver retries at once
- **WHEN** the next connect fails within 10 s of the hold, not because the network is not ready,
  and no Remote asked for the device during it
- **THEN** the begin is not sent, and the log has the info line
  `[<name>] <command> not sent: the connection closed after the hold of the button`
