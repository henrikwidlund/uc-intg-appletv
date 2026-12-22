# Spec Delta

## ADDED Requirements

### Requirement: A found name is cleaned and identifiers are not changed
The setup SHALL remove each control character and each line separator (U+2028, U+2029) from the
name and the model of a found Apple TV, and SHALL cut each of them to 255 characters. It SHALL NOT
change an identifier. A found Apple TV whose main identifier is empty, or is not one line of at
most 255 characters, SHALL be left out of the setup. Such a further identifier SHALL NOT be
stored. The log SHALL write a found name and model in quotes, with escapes.

#### Scenario: A name with a line break
- **WHEN** a pairing gives a device whose found name has a line break
- **THEN** the device is stored with the name without the line break

#### Scenario: A name that is too long
- **WHEN** a pairing gives a device whose found name has 300 characters
- **THEN** the device is stored with the first 255 characters as its name

#### Scenario: An Apple TV with an empty identifier
- **WHEN** a search finds an Apple TV whose main identifier is empty
- **THEN** the choice page and the dropdown of the options page do not have it

### Requirement: A found Apple TV without a name gets one
When the name of a found Apple TV is empty after the cleaning, the setup SHALL take the cleaned
model as the name. When the model is empty too, the name SHALL be `Apple TV`. The pages of the
setup SHALL show this name, and a new device SHALL be stored with it.

#### Scenario: An empty name with a model
- **WHEN** a search finds an Apple TV with an empty name and the model `AppleTV14,1`
- **THEN** the choice page shows it as `AppleTV14,1`, and a pairing stores a new device with that
  name

#### Scenario: An empty name without a model
- **WHEN** a search finds an Apple TV with an empty name and no model
- **THEN** its name is `Apple TV`

#### Scenario: A name of only control characters
- **WHEN** a search finds an Apple TV whose name has only control characters
- **THEN** its name is the model, or `Apple TV` without a model

### Requirement: A device that fails the check ends the setup
A device of a setup that would fail the check of a stored device SHALL NOT be stored. The setup
SHALL end with `OTHER` and the library text for a configuration that cannot be stored, and the
log SHALL warn `["<name>"] cannot be stored: <reason>`, without other values. The reasons are
those of the check of a device (see `device-store`).

#### Scenario: A device that fails the check
- **WHEN** a setup gives a device that fails the check of a stored device
- **THEN** the setup ends with `OTHER` and nothing changes

### Requirement: Pair a device again shows the search page
While `Pair a device again` looks for the configured Apple TV, the setup SHALL show the page
`Searching for Apple TV devices`.

#### Scenario: A search that takes long
- **WHEN** the search of `Pair a device again` takes some seconds
- **THEN** the Remote shows `Searching for Apple TV devices` until the search ends

## MODIFIED Requirements

### Requirement: A failed search ends the setup with a text
When the scan of a setup search fails, the driver SHALL log `discovery failed: <error>`. A first
setup, a reset, an add and `Pair a device again` SHALL then end with the text
`The search for Apple TV devices failed. Try again.` The error kind SHALL be `TIMEOUT` for a scan
that fails with a timeout, `CONNECTION_REFUSED` for a network error, else `OTHER`.
`Configure a device` SHALL show its page without the dropdown.

#### Scenario: The network is down
- **WHEN** a first setup searches and the scan fails with a network error
- **THEN** the setup ends with `CONNECTION_REFUSED` and
  `The search for Apple TV devices failed. Try again.`

#### Scenario: A scan that fails with a timeout
- **WHEN** `Pair a device again` searches and the scan fails with a timeout
- **THEN** the setup ends with `TIMEOUT` and `The search for Apple TV devices failed. Try again.`

#### Scenario: Configure a device after a failed scan
- **WHEN** the scan of `Configure a device` fails
- **THEN** the options page has no dropdown, and the options of the page are stored

## REMOVED Requirements

### Requirement: A device that cannot be stored ends the setup
**Reason**: Its only scenario, a found name with a line break, does not end the setup: the name
is cleaned. `A device that fails the check ends the setup` has the same text and a scenario that
still holds.
**Migration**: None. The behavior for a device that fails the check stays.
