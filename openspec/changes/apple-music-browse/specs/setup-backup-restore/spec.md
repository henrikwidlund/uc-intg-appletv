# Spec Delta

## MODIFIED Requirements

### Requirement: The backup is the device list with the pairing keys
The backup is an item of the advanced setup menu (see `setup-flow`). The backup page SHALL show the
configured devices in a text field as the JSON list of `config.json`, with the pairing keys, the
AirPlay passwords and the options of each device, and with the note
`To back up, copy the text in the field below and keep it safe: it holds the pairing keys, the AirPlay passwords and the Apple Music sign-ins.`
Confirming the page SHALL change nothing. The log level SHALL NOT be part of the backup.

#### Scenario: A backup
- **WHEN** the user chooses the backup in the menu and confirms the page
- **THEN** the page showed the devices with their `id`, `key` and `credentials`, and the configured devices are unchanged

#### Scenario: A device with an AirPlay password
- **WHEN** the user opens the backup page and a device has a stored AirPlay password
- **THEN** the device in the text field has `airplay_password`, and a restore of that text stores
  the password again

## ADDED Requirements

### Requirement: The backup has the Music User Tokens and not the developer token
The backup SHALL have the Music User Token of each device that has one, and SHALL NOT have the
Apple Music developer token. A restore SHALL store the Music User Tokens of the backup again. The
note of the backup page is one text for all setups, as the library shows it.

#### Scenario: A device with a Music User Token
- **WHEN** the user opens the backup page, a device has a Music User Token and a developer token
  is stored
- **THEN** the device in the text field has `apple_music_user_token`, and the text has no
  developer token

#### Scenario: A restore on a new Remote
- **WHEN** the user restores that backup on a driver without a developer token
- **THEN** the device has its Music User Token, and the Apple Music library folders show after
  the developer token is entered
