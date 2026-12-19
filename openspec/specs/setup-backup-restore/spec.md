# setup-backup-restore Specification

## Purpose

Lets a user keep a copy of the configured Apple TVs with their pairing keys and put it back
later, without a new pairing, and without the keys ever reaching the log.

## Requirements

### Requirement: The backup is the device list with the pairing keys
The backup is an item of the advanced setup menu (see `setup-flow`). The backup page SHALL show the
configured devices in a text field as the JSON list of `config.json`, with the pairing keys and the
options of each device, and with the note
`To back up, copy the text in the field below and keep it safe: it holds the pairing keys.`
Confirming the page SHALL change nothing. The log level SHALL NOT be part of the backup.

#### Scenario: A backup
- **WHEN** the user chooses the backup in the menu and confirms the page
- **THEN** the page showed the devices with their `id`, `key`, `credentials` and `siri_mode`, and the configured devices are unchanged

### Requirement: A restore replaces all configured devices
The restore is an item of the advanced setup (see `setup-flow`). A pasted device list that
passes the checks SHALL replace all configured devices and end the setup. An empty list SHALL
remove all devices. A restore SHALL NOT keep values that the running driver found during the
setup.

#### Scenario: A restore of two devices
- **WHEN** the user pastes a backup of two devices on the restore page
- **THEN** the configured devices are exactly these two, and their entities are added or changed

#### Scenario: An empty list
- **WHEN** the user pastes `[]`
- **THEN** all configured devices and their entities are removed

### Requirement: Each device of a backup is checked as in config.json
Each device of a pasted list SHALL be read as a device of `config.json` (see `device-store`). A
device that would make `config.json` unreadable SHALL refuse the whole list.

#### Scenario: A key of another identifier
- **WHEN** the pasted list has a device whose key does not belong to its identifier
- **THEN** the restore page is shown again with an error and the configured devices are unchanged

### Requirement: Text that is not a device list is refused
A pasted text that is not a JSON list of devices SHALL show the restore page again with
`This is not a backup of this integration (line <line>, column <column>).` A list with a device
key twice or a device without an id SHALL also be refused on the same page. A refused text SHALL
change nothing.

#### Scenario: A wrong text
- **WHEN** the user pastes `x` on the restore page
- **THEN** the page is shown again with `This is not a backup of this integration (line 1, column 1).`

### Requirement: Backups of earlier versions are refused
A backup in the format of versions before the move to the UC Rust integration library
(`ucr-integration`), a JSON object with a `version` and a `devices` field, SHALL be refused as
text that is not a device list. The user SHALL make a new backup after the update.

#### Scenario: An old backup
- **WHEN** the user pastes a backup of the form `{"version":1,"devices":[...]}`
- **THEN** the restore page is shown again with the error that this is not a backup of this integration

### Requirement: The backup text is never logged
The driver SHALL NOT write the backup text or a pasted text to the log. Message tracing hides the
backup field (see `logging-and-diagnostics`).

#### Scenario: A pasted text that is refused
- **WHEN** the user pastes a device list with a pairing key that cannot be read
- **THEN** the restore page is shown again with an error, and no log line has a part of the pasted text
