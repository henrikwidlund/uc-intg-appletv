# device-store Specification

## Purpose

Keeps the configured Apple TVs and their pairing keys across restarts, and keeps a file with
lists of each device. One bad optional value never costs the user the pairings, and a file that
cannot be read is kept aside, so that the pairing keys can be recovered.

## Requirements

### Requirement: The devices are kept in config.json
The driver SHALL keep the configured devices as a JSON list in `config.json` in the
configuration folder (see `driver-runtime`). The list SHALL keep the order in which the devices
were added. A missing file SHALL give an empty list. A write SHALL go to a temporary file that is
then renamed, and on Unix only the owner SHALL be able to read the file.

#### Scenario: First start
- **WHEN** the driver starts and the configuration folder has no `config.json`
- **THEN** it starts without devices

#### Scenario: A crash during a write
- **WHEN** the driver stops while it writes `config.json`
- **THEN** the file holds either the old or the new list, never a part of one

### Requirement: Each device has a stable key from its pairing identifier
Each device SHALL have a key of 12 upper-case hex digits that is derived from its pairing
identifier and never changes between versions: the 12 hex digits of an identifier of the form
`AA:BB:CC:DD:EE:FF`, else the first 12 hex digits of the 64-bit FNV-1a hash of the identifier.
The entity ids and the device id on the Remote use this key.

#### Scenario: An AirPlay device id
- **WHEN** a device is paired with the identifier `aa:bb:cc:dd:ee:ff`
- **THEN** its key is `AABBCCDDEEFF`

#### Scenario: Another identifier
- **WHEN** a device is paired with an MRP or Companion identifier
- **THEN** its key is the first 12 hex digits of the FNV-1a hash of that identifier, the same in every version

### Requirement: A device needs a valid identifier, key and pairing key
When the driver reads a device, the identifier (`id`), the key (`key`) and the pairing key
(`credentials`) SHALL be texts, the pairing key SHALL be readable, the identifier SHALL be one
line of at most 255 characters, and the key SHALL belong to the identifier. A device that fails
one of these checks SHALL make the whole file unreadable.

#### Scenario: A key of another identifier
- **WHEN** `config.json` has a device whose key does not belong to its identifier
- **THEN** the file is not used and is moved aside

### Requirement: Other bad values of a device are replaced
When the driver reads a device, a name that is missing, not a text, longer than 255 characters
or not on one line SHALL be replaced by the identifier, and such a known identifier SHALL be
dropped. Any other value that cannot be used SHALL take its default: no address, no manual
address, the volume option on, the Siri mode Auto. A manual address without an address SHALL be
turned off.

#### Scenario: A Siri mode of a newer version
- **WHEN** a device in `config.json` has the Siri mode `fast`, which this version does not know
- **THEN** the device loads with the Siri mode Auto and the log warns `[<name>] stored values that cannot be used were replaced or dropped: siri_mode`

### Requirement: Replaced values are logged by field name
The driver SHALL log
`[<name>] stored values that cannot be used were replaced or dropped: <fields>`, with the names of
the fields and never their values. A `null` value of a field other than the name
SHALL take its default without a warning.

#### Scenario: A null value
- **WHEN** a device has `"global_volume": null`
- **THEN** the volume option is on and no warning is logged

### Requirement: Unknown fields of a device are kept
Fields of a stored device that this version does not know SHALL be kept and written back with
the device, also when the driver stores values that it found on the network, so that a file or
backup of a newer version keeps them.

#### Scenario: A field of a newer version
- **WHEN** a device in `config.json` has a field `future_option` and the driver later stores a new name for it
- **THEN** the file still has `future_option` with its value

### Requirement: An unreadable config.json is moved aside
A `config.json` that cannot be read SHALL be moved to `config.json.bad-<time>` in the same
folder, with the UTC time as `YYYYMMDDTHHMMSSZ` and `-1`, `-2` and so on added when the name is
taken, and the driver SHALL start without devices. The error log SHALL name the position of the
error and the new path, never values from the file. Only the newest 3 moved files SHALL be kept.

#### Scenario: A file that is not JSON
- **WHEN** the driver starts with a `config.json` that is not valid JSON
- **THEN** it logs the error `<error>. The file was moved to <path>` and starts without devices

### Requirement: The move of config.json is logged
The driver SHALL log `<error>. The file was moved to <path>`, or
`<error>. Could not move the file to <path>: <error>` when the move fails; then the driver does not
start (see `driver-runtime`). A deleted old moved file SHALL be logged as
`Deleted the old moved file <path>`, and a failed delete as
`Cannot list <folder> to delete old moved files: <error>` or
`Cannot delete the old moved file <path>: <error>`.

#### Scenario: A fourth moved file
- **WHEN** the folder has 3 moved files and the driver moves `config.json` again
- **THEN** the oldest moved file is deleted, the log says `Deleted the old moved file <path>`, and 3 moved files are left

#### Scenario: An old moved file cannot be deleted
- **WHEN** the driver moves `config.json` and cannot list the folder or delete an old moved file
- **THEN** the log warns `Cannot list <folder> to delete old moved files: <error>` or `Cannot delete the old moved file <path>: <error>`, and the driver starts without devices

#### Scenario: The file cannot be moved
- **WHEN** `config.json` cannot be read and cannot be moved
- **THEN** the driver logs the error `<error>. Could not move the file to <path>: <error>` and does not start (see `driver-runtime`)

### Requirement: A second device with the same key is skipped
When a stored list has two devices with the same key, the driver SHALL keep the first one and
log a warning that names the key.

#### Scenario: A file edited by hand
- **WHEN** `config.json` has two devices with the same key
- **THEN** the driver loads the first of them and logs a warning with the key

### Requirement: Each device has a cache file in the data folder
The driver SHALL keep the app list and the AirPlay list of each device in `cache_<key>.json` in
the data folder (see `driver-runtime`), and write the file when a list changes. The account list
SHALL NOT be kept. At the driver start, each device SHALL show the lists of its file before it
connects. A missing or broken cache file SHALL give empty lists. The cache file of a device SHALL
be deleted when the device is removed.

#### Scenario: A restart
- **GIVEN** the app list was read before the restart
- **WHEN** the driver starts and no Remote uses the device yet
- **THEN** the app select already has the apps of the cache file

#### Scenario: A removed device
- **WHEN** a setup removes a device
- **THEN** its cache file is deleted after its last save, and it does not come back at the next start

### Requirement: Cache writes do not wait for the disk
Cache files SHALL be written by one background writer in the order the saves were made, so that
a device never waits for the disk. A write error SHALL be logged and SHALL NOT stop the device.
The driver stop writes the saves made until then (see `driver-runtime`).

#### Scenario: A cache write fails
- **WHEN** the data folder cannot be written and the app list of a device changes
- **THEN** the driver logs the error and the device keeps working

### Requirement: Cache files of earlier versions move to the data folder
At the start, the driver SHALL move each `cache_<key>.json` file from the configuration folder
to the data folder, when the two folders differ. A file that the data folder has already SHALL
stay where it is. Each move SHALL be logged as `Moved <path> to <path>`. A data folder that
cannot be made SHALL be logged as `Cannot make the cache folder <path>: <error>` and stop the
moves, and a failed move as `Cannot move <path> to <path>: <error>`. After a failed move the
device fills its lists again.

#### Scenario: An update that sets a data folder
- **WHEN** the driver starts with cache files in the configuration folder and a different data folder
- **THEN** the files are in the data folder and the log has a `Moved <path> to <path>` line for each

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

### Requirement: The store of found values is logged
A store of found values SHALL be logged as `[<name>] saving changed configuration`. A failed write
of `config.json` SHALL be logged as `Saving the configuration failed: <error>`, and the device
SHALL keep working.

#### Scenario: The file cannot be written
- **WHEN** the driver stores a found value and the write of `config.json` fails
- **THEN** the log warns `Saving the configuration failed: <error>` and the device keeps working

### Requirement: The check of a device names the reason
Before the driver stores a device that a setup or the network gave, it SHALL check that the key
belongs to the identifier, and that the name and each identifier are one line of at most 255
characters. A failed check SHALL give the reason `the key does not belong to the identifier` or
`a name or an identifier is not one line of at most 255 characters`, never the values.

#### Scenario: A name with a line break
- **WHEN** a setup gives a device whose name has a line break
- **THEN** the check fails with `a name or an identifier is not one line of at most 255 characters`

### Requirement: An entered address stays in the file
For a device with a manual address, the store SHALL keep the address that the user entered. An
address that the driver finds for such a device SHALL be used only in memory, until a setup
changes the address or the manual address setting, or until the driver stops.

#### Scenario: An Apple TV with an entered address moves
- **WHEN** the Apple TV of a device with an entered address is found at another address
- **THEN** the driver connects to the found address and `config.json` keeps the entered address

#### Scenario: A setup that changes nothing about the address
- **WHEN** a setup stores the device with the same address and manual address setting
- **THEN** the driver keeps using the found address and does not connect again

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
