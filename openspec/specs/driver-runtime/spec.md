# driver-runtime Specification

## Purpose

Starts and stops the driver, reads its settings, runs one device actor and one link for each
configured Apple TV, and limits what a panic in the driver can break.

## Requirements

### Requirement: The driver starts in a fixed order and logs it
At the start the driver SHALL start the logger, set up the catch of Ctrl-C and SIGTERM, read its
settings and the configured devices, and then serve the Integration API. It SHALL log, in this
order, `Starting uc-intg-appletv <version>`, `Listening on: <address>` and
`<n> configured Apple TV devices`.

#### Scenario: A normal start
- **WHEN** the driver starts with two configured Apple TVs
- **THEN** the log has `Starting uc-intg-appletv <version>`, `Listening on: <address>` and
  `2 configured Apple TV devices`

### Requirement: A failed start ends the driver with an error
When the driver metadata, the configured devices or the setup texts cannot be read, the server
cannot start (for example because a library setting has a value that it cannot use), or the devices
cannot be added, the driver SHALL log the reason and end with an error. The log texts start with
`Cannot read the driver metadata`, `Cannot read the configured devices`,
`Cannot read the setup texts`, `Cannot start the driver` and `Cannot add the devices`.

#### Scenario: The port is in use
- **WHEN** the WebSocket port is in use by another program
- **THEN** the driver logs `Cannot start the driver: <reason>` and ends with an error

### Requirement: UC_CLIENT_NAME sets the name shown on the Apple TV
The driver SHALL show the value of `UC_CLIENT_NAME` on the Apple TV for the pairing and the
connections, without control characters and without white space at the ends. When the variable is
empty, not set, or nothing is left after cleaning, the driver SHALL use the host name in the same
way, and `Remote` when there is no usable host name. When control characters other than white
space at the ends were removed, the driver SHALL log a warning.

#### Scenario: A name with a tab
- **WHEN** `UC_CLIENT_NAME` is `a<TAB>b`
- **THEN** the Apple TV shows `ab`, and the log has the warning
  `UC_CLIENT_NAME is not usable as it is. Using the name "ab"`

#### Scenario: No name
- **WHEN** `UC_CLIENT_NAME` is not set and the host name is empty
- **THEN** the Apple TV shows `Remote`

### Requirement: UC_PRESS_AND_HOLD is read once at the start
The driver SHALL read `UC_PRESS_AND_HOLD` once at the start; a later change of the variable has no
effect until the driver starts again. The values that turn press-and-hold on have their own rule
(see `press-and-hold`). When it is on, the driver SHALL log
`Press-and-hold is on (UC_PRESS_AND_HOLD)`.

#### Scenario: Press-and-hold is on
- **WHEN** the driver starts with a value of `UC_PRESS_AND_HOLD` that turns press-and-hold on
- **THEN** the log has `Press-and-hold is on (UC_PRESS_AND_HOLD)`

### Requirement: The library reads its own settings and the folders
The driver SHALL leave the settings of the Integration API to `ucr-integration`: the address and
port to listen on, message tracing, mDNS, the setup timeout, the log level and the artwork settings.
The configuration folder SHALL be `UC_CONFIG_HOME`, or the working directory when it is not set or
empty. The data folder, for the cache files, SHALL be `UC_DATA_HOME`, or the configuration folder
when it is not set or empty.

#### Scenario: The Remote starts the driver
- **WHEN** the Remote sets `UC_CONFIG_HOME` and `UC_DATA_HOME`
- **THEN** `config.json` is read from `UC_CONFIG_HOME`, and the cache files are written to
  `UC_DATA_HOME`

### Requirement: Each Apple TV runs on its own
For each configured Apple TV the driver SHALL run one device actor, which holds the connection and
the state, and one link to the device in the library. A device SHALL have at most one running actor
and one link at a time, except an old actor that still stops after a panic of the link. A device
that cannot be reached SHALL NOT hold back the other devices.

#### Scenario: Two Apple TVs
- **GIVEN** two Apple TVs are configured
- **WHEN** one of them cannot be reached
- **THEN** the other connects, shows its state and runs its commands as usual

### Requirement: Store changes add, change and remove devices
When the stored devices change, the driver SHALL follow them. An added device SHALL get its
entities and a new actor with empty lists, logged as `[<name>] added`. A changed device SHALL keep
its actor and its lists and get the new configuration, logged as `[<name>] configuration changed`.
A removed device SHALL stop its actor and lose its entities, logged as `[<name>] removed`. Its
cache file and images are deleted too (see `device-store`, `media-artwork`).

#### Scenario: A device is removed in the setup
- **WHEN** the setup removes an Apple TV
- **THEN** its connection closes and its entities are removed from the Remote

#### Scenario: Options of a device change
- **WHEN** a setup changes the volume option of a device
- **THEN** the device keeps its actor and its lists, and gets the new option

### Requirement: A failed device change is logged
When a call to the library fails while the driver adds, changes, restarts or removes a device, the
driver SHALL log `changing the devices failed: <error>` and handle the next change.

#### Scenario: The library refuses a change
- **WHEN** a call to the library fails while the driver adds, changes, restarts or removes a device
- **THEN** the driver logs `changing the devices failed: <error>` and handles the next change

### Requirement: The driver stops cleanly at SIGINT or SIGTERM
At Ctrl-C or SIGTERM the library SHALL close each Remote connection with the WebSocket close code
1001 and wait up to 5 s. Then each device actor SHALL stop and end what a held button left running
on the Apple TV (see `press-and-hold`). The driver SHALL wait for the actors up to 1 s in all, else
log `the devices did not stop within 1000 ms`. Then it SHALL write the queued cache files, log
`Stopped` and end with exit code 0.

#### Scenario: The Remote stops the driver
- **WHEN** the driver gets SIGTERM
- **THEN** it closes the Remote connections, stops the devices, writes the caches, logs `Stopped`
  and ends with exit code 0

#### Scenario: An actor does not stop in time
- **WHEN** the actors have not stopped 1 s after the stop began
- **THEN** the driver logs `the devices did not stop within 1000 ms` and goes on with the stop

#### Scenario: Stop after a list change
- **WHEN** the app list of a device changes and the driver is stopped right after
- **THEN** the cache file has the new app list

### Requirement: A signal during the start or the stop is handled
On Unix, the driver SHALL catch Ctrl-C and SIGTERM from its start on; elsewhere Ctrl-C is caught
once the driver waits for it. A signal that is caught while the driver starts SHALL stop the driver
as soon as the start is done. A second Ctrl-C or SIGTERM during the stop SHALL end
the process at once.

#### Scenario: Two signals
- **GIVEN** the driver is stopping
- **WHEN** a second SIGTERM comes
- **THEN** the process ends at once, without waiting for the devices

### Requirement: An internal failure of the library ends the driver with an error
When a task of `ucr-integration` ends by itself because of an internal failure, the driver SHALL
log `Server error: <reason>`, stop the devices, write the queued cache files, log `Stopped` and end
with an error. A device change that comes after the library stopped SHALL log
`device manager stopped: the driver stops` and end the device changes.

#### Scenario: The server task of the library fails
- **WHEN** the WebSocket server task of the library ends without a stop signal
- **THEN** the log has `Server error: <reason>` and `Stopped`, and the process ends with an error

#### Scenario: A device change after the library stopped
- **GIVEN** the library has stopped, and the driver has not stopped the devices yet
- **WHEN** a device change comes, for example a store change
- **THEN** the driver logs `device manager stopped: the driver stops` and makes no more device
  changes

### Requirement: A panic restarts only its device
A panic in a command, setup, browse or voice handler SHALL be answered with an error by the library.
A panic in the actor or the link of a device SHALL restart only that device, from the configuration
in memory and the cache file, logged as
`[<name>] the device actor panicked: restarting the device, restart <n> of 3 in 10 min` (or
`device link`). A panic in another task (the send of lost ends at a stop, a ratv connection) SHALL
end only that task; the actor connects a closed connection again.

#### Scenario: The actor panics once
- **GIVEN** a Remote uses the Apple TV
- **WHEN** the actor of one Apple TV panics
- **THEN** that device starts again, its entities stay on the Remote, and the other Apple TVs are
  not affected

### Requirement: A device that panics too often stays unreachable
A device SHALL be restarted at most 3 times in 10 minutes. At the next panic in that time, the
device is given up: the driver SHALL log a line that starts with
`[<name>] the <part> panicked after 3 restarts in 10 min:` and ends with
`the device stays unreachable until a setup of the device finishes or the driver restarts`, and
delete its cache file. A command for it gets the answer for a device that has stopped (see
`command-execution`).

#### Scenario: The fourth panic
- **GIVEN** the device was restarted 3 times in the last 10 minutes
- **WHEN** it panics again
- **THEN** it is not restarted (given up)

### Requirement: A setup starts a given-up device again
When a setup changes the configuration of a device that was given up after too many panics, the
driver SHALL log `[<name>] starting the device again` and start the device with a new count of
restarts.

#### Scenario: A setup starts it again
- **GIVEN** a device stays unreachable after too many panics
- **WHEN** a setup changes its configuration
- **THEN** the driver logs `[<name>] starting the device again` and starts it with a new count of
  restarts

### Requirement: A panic of a shared task stops the driver
A panic of the device manager or of the cache file writer SHALL stop the driver, because all
devices need them. The driver SHALL log `the <task> panicked: the driver stops` and abort; the
Remote then starts the driver again.

#### Scenario: The device manager panics
- **WHEN** the device manager panics
- **THEN** the log has `the device manager panicked: the driver stops` and the process ends with
  SIGABRT

### Requirement: A value of UC_PRESS_AND_HOLD that is not known is logged
At the start, for a value of `UC_PRESS_AND_HOLD` other than `1`, `true`, `0`, `false` or an empty
value, the driver SHALL log a warning with the variable, the value and the values to use.
Press-and-hold SHALL stay off for it. A variable that is not set, or that has one of these values,
SHALL give no warning.

#### Scenario: A value that is not known
- **WHEN** the driver starts with `UC_PRESS_AND_HOLD` set to `yes`
- **THEN** the log has the warning
  `UC_PRESS_AND_HOLD="yes" is not known: it stays off. Use 1 or true for on, 0 or false for off`
- **AND** press-and-hold is off

#### Scenario: A value that is off
- **WHEN** the driver starts with `UC_PRESS_AND_HOLD` not set, empty, `0` or `false`
- **THEN** the log has no warning for the variable

### Requirement: A finished setup starts a given-up device without a change
When a setup pairs a device that was given up after too many panics, pairs it again or saves its
options, the driver SHALL log `[<name>] starting the device again` and start the device with a new
count of restarts, also when the setup stores the same values. A setup of a device that was not
given up SHALL start nothing.

#### Scenario: The options are saved as they are
- **GIVEN** a device stays unreachable after too many panics
- **WHEN** a user opens "Configure a device" for it and saves the page without a change
- **THEN** the driver logs `[<name>] starting the device again` and starts it with a new count of
  restarts

#### Scenario: A device that runs
- **GIVEN** a device was not given up
- **WHEN** a user saves its options without a change
- **THEN** the device keeps its connection, and the log has no `starting the device again` line

### Requirement: A setup starts a given-up device once
One finished setup SHALL start a given-up device once: the log SHALL have one
`[<name>] starting the device again` line for it. The started device SHALL use the configuration
that the setup stored.

#### Scenario: A given-up device is paired again
- **GIVEN** a device stays unreachable after too many panics
- **WHEN** a user pairs it again
- **THEN** the log has one `[<name>] starting the device again` line
- **AND** the device connects with the new pairing

### Requirement: A restore starts a given-up device without a change
When a restore replaces the configured devices with a backup that differs from them, the driver
SHALL start each device of the backup that was given up after too many panics, once and with a
new count of restarts, and log `[<name>] starting the device again`, also when the backup does not
change that device. A device that was not given up SHALL keep its actor.

#### Scenario: The backup adds another device
- **GIVEN** a device stays unreachable after too many panics
- **WHEN** a user restores a backup that has this device unchanged and one more device
- **THEN** the log has one `[<name>] starting the device again` line for the given-up device
- **AND** both devices have an actor
