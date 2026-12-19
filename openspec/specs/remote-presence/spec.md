# remote-presence Specification

## Purpose

Connects an Apple TV while a Remote uses it, keeps a connection that a command started, and shows
the connection on the Remote as the availability of the entities, so that the entities keep their
state while the Remote goes to standby and leaves it.

## Requirements

### Requirement: A Remote that uses the device connects it
A Remote uses a device while it is subscribed to one of its entities, is not in standby and did not
send `disconnect`. When a Remote starts to use the device, the driver SHALL connect it. For a device
that is connected already, the state is read again (see `device-state-sync`). The driver SHALL check
the use when it handles the start: when no Remote uses the device by then, for example because the
Remote is in standby again, the driver SHALL NOT connect the device.

#### Scenario: The Remote leaves standby
- **GIVEN** the device is disconnected because the Remote was in standby
- **WHEN** the Remote sends `exit_standby`
- **THEN** the driver connects the Apple TV

#### Scenario: A short time out of standby
- **WHEN** a Remote leaves standby and goes to standby again before the driver handled the
  `exit_standby`
- **THEN** the driver does not connect

### Requirement: A device that no Remote uses is disconnected
When no Remote uses the device anymore after the driver connected it for a Remote, the driver SHALL
log `[<key>] not used by an awake Remote, disconnecting` at debug level and close the connection, as
for a requested disconnect (see `device-connection`).

#### Scenario: The Remote goes to standby
- **WHEN** the only Remote that uses the device sends `enter_standby`
- **THEN** the driver closes the connection to the Apple TV

### Requirement: A connection for a command stays without a Remote
A connection that a command started (see `command-execution`) SHALL NOT be closed because no
Remote uses the device. It stays until a Remote starts to use the device and stops again.

#### Scenario: A command from a macro while the Remote is in standby
- **GIVEN** no Remote uses the device
- **WHEN** a command comes
- **THEN** the driver keeps the connection after the command

### Requirement: A device added while a Remote uses it is connected
When the driver adds a device, or starts it again after a panic, while a Remote already uses one of
its entities, the driver SHALL connect the device at once. No Remote use that starts between the
add of the device and the add of its entities SHALL be missed.

#### Scenario: A device is added in the setup
- **GIVEN** a Remote is connected and subscribed to all entities
- **WHEN** the setup adds a new Apple TV
- **THEN** the driver connects the new Apple TV

### Requirement: The connection status sets the entity availability
While connected, the entities SHALL show their state. A connect changes nothing. A requested
disconnect keeps the state. The device is not available, and its entities SHALL be `UNAVAILABLE` at
once after: a lost connection or a failed connect while the connection is wanted, except while the
status stays connecting (see `device-connection`); a pairing error at a connect (see
`device-connection`); a restart after a panic; a device given up after too many panics (see
`driver-runtime`).

#### Scenario: A short network drop
- **GIVEN** the connection has been up for 5 minutes
- **WHEN** both protocols close and the next connect works
- **THEN** the entities never show as unavailable

#### Scenario: A connect after standby
- **GIVEN** the entities show their state from before the standby of the Remote
- **WHEN** the driver connects after the Remote left standby
- **THEN** the entities never show as unavailable during the connect

#### Scenario: The Apple TV is unplugged
- **WHEN** the connection is lost and the next connect fails
- **THEN** the entities show as unavailable

#### Scenario: The device is given up
- **WHEN** the device panics again after the last restart that `driver-runtime` allows
- **THEN** the entities show as unavailable while the device stays given up (see `driver-runtime`)

### Requirement: The entities are unavailable until the first connect
Each time the actor of a device starts, its entities SHALL be `UNAVAILABLE` until its first
connect, because the new actor has no state to show yet. The actor starts when the driver starts,
when a device is added, at a restart after a panic, and when a setup starts a device again that was
given up after too many panics (see `driver-runtime`). This SHALL also apply while no Remote uses
the device.

#### Scenario: The driver starts while the Remote is in standby
- **GIVEN** an Apple TV is configured and the Remote is in standby
- **WHEN** the driver starts
- **THEN** the entities show as unavailable until a Remote uses the device and the driver connects
  it

### Requirement: The driver state does not show a device error
The connection of one Apple TV SHALL NOT change the device state of the driver. A pairing error
SHALL show only as unavailable entities of that device, with the reason in the log. The setup marks
a device whose Apple TV rejected the pairing key (see `setup-flow`).

#### Scenario: One of two Apple TVs rejects the pairing
- **WHEN** one Apple TV rejects the credentials
- **THEN** the driver state stays connected, the other Apple TV works, and the entities of the first
  show as unavailable

### Requirement: A new connection shows after its first changes
After a connect, the driver SHALL show the device as connected only after it applied the next
changes of the Apple TV and the events queued with them, at most 500 ms after the connect. So the
entities show the state of the new connection, not the state from before it.

#### Scenario: Something else plays after a lost connection
- **GIVEN** the entities show as unavailable after a lost connection, and the last item was a paused
  movie
- **WHEN** the driver connects and the Apple TV now plays music
- **THEN** the entities show as available with the music, and the movie is not shown again first

#### Scenario: No changes come
- **WHEN** no change comes within 500 ms after the connect
- **THEN** the device shows as connected after 500 ms
