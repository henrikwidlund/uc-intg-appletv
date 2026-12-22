# Spec Delta

## ADDED Requirements

### Requirement: A found name is cleaned before it is stored
Before the driver takes the values that a device finds on the network, it SHALL remove each
control character and each line separator (U+2028, U+2029) from the found name and cut it to 255
characters. A name that is then empty SHALL leave the stored name as it is. A found identifier
that is empty, or is not one line of at most 255 characters, SHALL be left out. The log SHALL
write the new name in quotes, with escapes.

#### Scenario: A name with a tab
- **WHEN** the device reports the name `Living<tab>Room`
- **THEN** the stored name is `LivingRoom`

#### Scenario: An identifier with a line break
- **WHEN** the device reports a new identifier with a line break and a new address
- **THEN** the identifier is not stored and the new address is

## MODIFIED Requirements

### Requirement: Values that a device finds on the network are stored
The name, the known identifiers and the address that a device finds on the network SHALL be
stored in `config.json`. Each value SHALL be stored only where the stored device still has the
value from before, so that a change that a setup stored meanwhile stays. When the device with
the found values fails the check of a device, no found value of that report SHALL be stored or
shown, with the warning `[<name>] found values not saved: <reason>`; the device still connects
with them.

#### Scenario: A new address
- **WHEN** an Apple TV without a manual address gets a new address and the driver finds it
- **THEN** `config.json` has the new address and the log says `[<name>] saving changed configuration`

#### Scenario: A setup changed the name meanwhile
- **WHEN** a setup stores a new name while the driver stores a found name for the same device
- **THEN** the name of the setup stays

#### Scenario: A name with a line break
- **WHEN** the device reports a name with a line break and a new address
- **THEN** `config.json` has the new address and the name without the line break
