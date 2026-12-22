# device-connection Specification

## Purpose

Keeps the connection of the driver to each Apple TV: how it connects with Companion and MRP, how
it connects again after a loss, and which status it keeps for each Apple TV. The entity
availability is in `remote-presence`.

## Requirements

### Requirement: Each Apple TV has one connection status
The driver SHALL keep one connection status for each Apple TV: disconnected, connecting, connected,
or a pairing error. A new device SHALL start disconnected. A connect starts only while the device
is wanted: while a Remote uses the device (see `remote-presence`) or a command needs it (see
`command-execution`). The status sets the availability of the entities (see `remote-presence`).

#### Scenario: A new device starts disconnected
- **WHEN** the driver adds a configured Apple TV
- **THEN** its status is disconnected and no connect runs until a Remote uses the device or a
  command comes

### Requirement: A connect tries the last address first, then searches
A connect SHALL first use the endpoints of the last connect that worked. When there are none, or
they fail while the network of the driver is up, the driver SHALL search the network for the device
by its identifiers and connect at the found endpoints. The log line of a connect names the time it
took and how the address was found: `[<name>] connected in <ms> ms (last address)` or `(scan)`.
When only Companion connects, the line is
`[<name>] Companion connected in <ms> ms (<how>), MRP next`.

#### Scenario: The Apple TV has a new IP address
- **GIVEN** the Apple TV got a new IP address since the last connect
- **WHEN** the connect at the last endpoints fails
- **THEN** the driver searches the network, finds the Apple TV by its identifiers and connects at
  the new address

### Requirement: A pairing error at the last address searches for the device
When the last endpoints answer with a pairing error, the driver SHALL search for the device. When
the search finds it at another IP address, the driver SHALL log
`[<name>] another device is at <old address>, using the new address` and connect there. When the
search does not find it, the connect SHALL count as a failed try, not as a pairing error, and the
driver SHALL forget the last endpoints.

#### Scenario: Another device has the old address
- **GIVEN** the last endpoints answer with a pairing error
- **WHEN** the search finds the Apple TV at another IP address
- **THEN** the driver logs `[<name>] another device is at <old address>, using the new address`
  and connects at the new address

#### Scenario: Another device has the old address and the Apple TV is gone
- **GIVEN** the last endpoints answer with a pairing error
- **WHEN** the search does not find the Apple TV
- **THEN** the connect counts as a failed try, not as a pairing error, and the next connect starts
  with the search

### Requirement: Values found by a connect are used at once
When the search of a connect or of a missing-protocol try finds a new name, new identifiers or a new
address of the Apple TV, the driver SHALL use them at once and give them to the device store (see
`device-store`).

#### Scenario: A new address is found
- **WHEN** a connect finds the Apple TV at a new address
- **THEN** the driver uses the new address for later connects and the device store gets it

### Requirement: Companion connects first and MRP joins after it
The driver SHALL connect Companion first. When Companion connects alone, the status SHALL become
connected at once, and MRP SHALL connect next in the background (the MRP join). When Companion
fails for a reason other than a network that is not ready, the driver SHALL then try MRP alone.
When Companion takes longer than 0.5 s, it SHALL also start MRP alone at the same time. So a device
with only MRP still connects. When both connect during that race, both are used and there is no
join.

#### Scenario: Companion is fast
- **WHEN** Companion connects in about 30 ms
- **THEN** the status is connected, and MRP connects after it

#### Scenario: Companion is slow
- **WHEN** Companion has not connected after 0.5 s
- **THEN** the driver also starts an MRP connect at the same time

#### Scenario: Companion fails
- **WHEN** the Companion connect fails for a reason other than a network that is not ready
- **THEN** the driver tries MRP alone, and the device is connected with MRP only if that works

### Requirement: Commands and Siri in Auto wait at most 0.5 s for the MRP join
While MRP joins after a connect with Companion only, a command, and a Siri start in the Siri mode
Auto, SHALL wait for MRP at most 0.5 s from the start of the join, and then run with the protocols
that are open. A failed join SHALL log a line that starts with
`[<name>] MRP did not connect: <error>.` and ends with
`MRP: volume, outputs, languages, chapters and Up Next are not available`, and clear the MRP state,
as a connect without MRP does.

#### Scenario: MRP is slow
- **GIVEN** Companion connected and MRP joins
- **WHEN** a command comes and MRP is still not open after 0.5 s
- **THEN** the command runs over Companion

### Requirement: A connect step that stalls is started again once
When a required connect step of a protocol gets no answer in 0.5 s, the connect of that protocol
SHALL start again once. After the Remote leaves standby, its Wi-Fi can drop packets for a short
time, and a lost packet would otherwise wait for the TCP resend.

#### Scenario: A lost packet during the connect
- **WHEN** a connect step of a protocol gets no answer in 0.5 s
- **THEN** the connect of that protocol starts again once, and does not wait for the TCP resend

### Requirement: The wait between failed connects grows
After a failed connect, the driver SHALL connect again after a wait of 0.5 s, doubled for each
further failed try, at most 5 s, shortened at random by up to a fifth. The wait SHALL count from
the start of the failed connect, or from the end of a connection that was not stable, and SHALL be
at least 50 ms. The wait SHALL run only while the device is wanted.

#### Scenario: Three failed connects in a row
- **WHEN** three connects in a row fail at once
- **THEN** the waits before the next connects are at most 0.5 s, 1 s and 2 s

#### Scenario: Many failed connects in a row
- **WHEN** ten connects in a row fail at once
- **THEN** the wait before the next connect is at most 5 s

### Requirement: A Remote use, a command or a standby ends the wait
When a Remote starts to use the device or a command comes while the next connect waits, the driver
SHALL connect at once, and the waits SHALL start again from 0.5 s. A disconnect that a Remote asks
for (standby) SHALL stop a running or waiting connect and plan no further connect.

#### Scenario: A Remote or a command ends the wait
- **GIVEN** a connect failed and the next connect waits
- **WHEN** a Remote leaves standby or a command comes
- **THEN** the driver connects at once, and the waits start again from 0.5 s

#### Scenario: The Remote goes to standby
- **WHEN** the Remote goes to standby while a connect runs or the next connect waits
- **THEN** the connect stops and no further connect is planned

### Requirement: A failed connect plans the next connect
When a connect fails, or a connection that was up for less than 30 s is lost, the driver SHALL plan
the next connect after the wait, except as the requirements on a network that is not ready, a Remote
that asks during a connect and a pairing that is not valid say. The driver SHALL log
`[<name>] connect failed: <error>`, or `[<name>] not found on the network` when the search does not
find the device.

#### Scenario: A short connection is lost
- **WHEN** a connection that was up for 10 s closes on both protocols while the device is wanted
- **THEN** the next connect waits

#### Scenario: The device is not found
- **WHEN** the search does not find the Apple TV
- **THEN** the driver logs `[<name>] not found on the network` and the connect counts as a failed
  try

### Requirement: A lost connection is logged
When both protocols close while the driver did not ask for it, the driver SHALL log
`[<name>] connection closed: <error>`, or `[<name>] connection closed` when the close has no reason.
What follows depends on how long the connection was up, as the requirements on a lost connection
say.

#### Scenario: The Apple TV loses power
- **WHEN** both protocols close with an error
- **THEN** the log has `[<name>] connection closed: <error>`

### Requirement: A stable connection that is lost connects again at once
When both protocols of a connection that was up for 30 s or more close while the device is wanted,
the driver SHALL log `[<name>] connection was stable, reconnecting at once` and connect again at
once, with the status connecting. When that connect fails, the next connect SHALL wait as after a
failed connect.

#### Scenario: The connect at once fails
- **WHEN** the connect at once after a stable loss fails
- **THEN** the next connect waits

### Requirement: Three timeouts in 60 s connect again or close
When 3 commands or state reads time out within 60 s while the device is wanted, the driver SHALL log
`[<name>] 3 timeouts in 60 s, reconnecting` and connect again at once, as after a stable loss.
During the wait of a requested disconnect, it SHALL log `[<name>] 3 timeouts in 60 s, closing` and
close at once. Commands that work in between do not reset the count, because they can use the other
protocol.

#### Scenario: One protocol stops answering
- **WHEN** the third command in 40 s times out
- **THEN** the driver closes the connection and connects again at once

#### Scenario: Timeouts during the wait of a requested disconnect
- **GIVEN** the Remote went to standby, and the driver waits for a running command before it closes
- **WHEN** the third timeout in 60 s comes
- **THEN** the driver logs `[<name>] 3 timeouts in 60 s, closing` and closes the connection at once

### Requirement: A new pairing, address or identifiers connect again
When the configuration of a wanted device gets another pairing, credentials, address or set of
identifiers, the driver SHALL log `[<name>] configuration changed, reconnecting` and connect again
at once with the new values. Commands and Siri starts that wait from before the change are dropped
(see `command-execution`, `siri-voice`). For a device that is not wanted, the next connect uses the
new values.

#### Scenario: The device is paired again
- **GIVEN** the device is connected and a Remote uses it
- **WHEN** a setup stores new credentials for it
- **THEN** the driver closes the connection and connects with the new credentials at once

### Requirement: A network that is not ready is tried again every 50 ms
When a connect fails because the network is not ready or has no route to the Apple TV, for example
right after the Remote left standby, the driver SHALL try again every 50 ms, for up to 3 s from the
first such failure, and keep the status connecting during these tries. After the 3 s the driver
SHALL log the warning `[<name>] connect failed: <error>` once, log `[<name>] network not ready` at
debug level, and use the normal wait.

#### Scenario: Wi-Fi comes up after 400 ms
- **WHEN** the network of the Remote is ready 400 ms after it left standby
- **THEN** a connect within about 50 ms after that works, and the status stayed connecting

#### Scenario: The network stays down
- **WHEN** a connect still fails because the network is not ready 3 s after the first such failure
- **THEN** the log has one warning for that connect, `[<name>] connect failed: <error>`

### Requirement: A Remote that asks during a connect gets a connect at once
When a Remote asks for the device while a connect runs, the driver SHALL start the count of failed
tries again, and open the 3 s window for a network that is not ready again when it has ended. If
that connect fails for a reason other than a pairing error or a network that is not ready, the
driver SHALL log `[<name>] connect asked during the failed connect, connecting again`, set the
status disconnected, and start the next connect at once. A command SHALL NOT do this.

#### Scenario: The Remote leaves standby during a slow connect
- **GIVEN** a connect runs
- **WHEN** a Remote leaves standby and the running connect then fails
- **THEN** the next connect starts at once and not after the wait

### Requirement: A pairing that is not valid stops the connects
When the Apple TV rejects the credentials or another device answers, at found endpoints or at last
endpoints that a search confirms, the driver SHALL log
`[<name>] pairing is not valid anymore, pair again: <error>`, set the pairing error status, and not
connect again until a Remote asks to connect or a new pairing, address or identifiers come. The
status SHALL stay after a disconnect. A command in this status SHALL start no connect and gets an
error (see `command-execution`).

#### Scenario: The Apple TV was reset
- **WHEN** the Apple TV rejects the stored credentials
- **THEN** the log tells to pair again, and no connect is tried until a Remote asks for the device
  again or the device is paired again

### Requirement: A connection can have only one protocol
A connection SHALL count as connected with only Companion or only MRP open. The driver SHALL log
what is missing, as `[<name>] not connected: <features>` at a connect, or as
`[<name>] Mrp closed. <features>` or `[<name>] Companion closed. <features>` when one protocol
closes, with `: <error>` after `closed` when the close has a reason. It SHALL clear the state that
came from the closed protocol, and connect the missing protocol again while the other stays open.

#### Scenario: MRP closes
- **GIVEN** both protocols are open
- **WHEN** MRP closes and Companion stays open
- **THEN** the status stays connected, the volume and the outputs are cleared, the log line ends
  with `MRP: volume, outputs, languages, chapters and Up Next are not available`, and the driver
  connects MRP again

#### Scenario: Companion closes
- **WHEN** Companion closes and MRP stays open
- **THEN** the power state becomes unknown, the log line ends with
  `Companion: power state, apps, accounts and swipes are not available`, and the driver connects
  Companion again

### Requirement: Missing protocols are tried again with growing waits
The driver SHALL try a missing protocol at once, then after 1, 2, 5, 10 and 30 s, and then every
30 s. A try SHALL use the known endpoints first, and search the network when the device refuses
the connect or an endpoint is not known. A try that connects SHALL keep the open protocol and its
requests, log `[<name>] <protocols> connected in <ms> ms`, and start the waits again from 1 s.

#### Scenario: MRP comes back after an app change
- **WHEN** MRP closes and its port refuses connects for a few seconds
- **THEN** the tries go on with growing waits, and the first try that works opens MRP while
  Companion stays connected

### Requirement: Missing-protocol tries pause while the device is busy
No missing-protocol try SHALL start while a Siri session runs or a fast forward or rewind is active,
because a new handle starts the connection tasks again. The MRP join is not skipped. While the
network is not ready, a try SHALL run every 50 ms for up to 3 s.

#### Scenario: Siri runs
- **WHEN** the wait for a missing-protocol try ends while Siri listens
- **THEN** the try is skipped, and the next wait starts

### Requirement: A pairing error stops the missing-protocol tries
A pairing error of a missing-protocol try SHALL stop the tries until the next connect. Outside the
MRP join, the driver SHALL log a line that starts with
`[<name>] missing protocols not connected, pairing not accepted: <error>.` and ends with
`No more tries until the next connect`. In the MRP join, it SHALL log the line of a failed join and
then `[<name>] no more tries until the next connect`.

#### Scenario: A pairing error during the MRP join
- **GIVEN** Companion connected and MRP joins
- **WHEN** the MRP connect of the join fails with a pairing error
- **THEN** the driver logs the line that starts with `[<name>] MRP did not connect: <error>.`,
  then `[<name>] no more tries until the next connect`, and tries no missing protocol until the
  next connect

### Requirement: A requested disconnect waits for a running command
When the driver closes a connection because it is not wanted anymore, for example at Remote standby,
it SHALL first wait up to 2 s for a single command that is running, and then close. A long remote
run is ended and not waited for (see `command-execution`). Commands that wait behind it are dropped
(see `command-execution`). A connect or command that comes during the wait SHALL keep the
connection.

#### Scenario: Power off before standby
- **GIVEN** a power off command runs
- **WHEN** the Remote goes to standby
- **THEN** the power off is sent first, then the connection closes
