# device-state-sync Specification

## Purpose

Brings the state of each Apple TV to the Remote: what changes are sent and when, when the driver
reads the state again, how the lists of apps, accounts and AirPlay devices are kept fresh, and how
an old item is cleared when the Apple TV shows the Home Screen.

## Requirements

### Requirement: The Apple TV pushes its changes
The driver SHALL take playback, volume, power and screen changes from what the Apple TV sends over
MRP and Companion, and SHALL NOT ask the Apple TV for now playing at a fixed interval. Each change
SHALL reach the Remote without a fixed poll interval; the only waits are those named in this
capability and in `remote-presence`.

#### Scenario: The user pauses on the Apple TV remote
- **WHEN** the user pauses the video with the Siri Remote of the Apple TV
- **THEN** the media player on the Remote shows paused as soon as the Apple TV reports it

### Requirement: Only changed attributes are sent
The driver SHALL send an update only for the entities whose attributes can have changed, and the
library SHALL send each Remote only the attributes that differ from the last ones it kept. The
updates of the entities of one change SHALL be sent together.

#### Scenario: A new track
- **WHEN** the next track starts
- **THEN** the Remote gets `entity_change` for the media player and the entities that show the item,
  and no event for the remote entity

### Requirement: A Remote in standby gets the changes when it leaves standby
The library SHALL NOT send `entity_change` to a Remote in standby. It SHALL keep which subscribed
entities changed and send their state when the Remote leaves standby.

#### Scenario: A track changes while the Remote is in standby
- **GIVEN** the Remote is in standby and the driver stays connected for another Remote
- **WHEN** the track changes and the Remote leaves standby
- **THEN** the Remote gets the state of the changed entities

### Requirement: Empty values after a connect are not shown
After a connect, the driver SHALL use now playing and the volume only when the Apple TV has sent
them, or 1 s after the connect. Until then, the channels hold empty values that would clear what
the Remote shows. Until the first now playing value over MRP comes (at most 1 s after the connect),
and while MRP joins, the driver SHALL use only the now playing values that Companion sends.

#### Scenario: A connect after the Remote leaves standby
- **GIVEN** the Remote shows the paused item from before its standby
- **WHEN** the driver connects and the first now playing value comes 300 ms later
- **THEN** the item is not cleared in between

### Requirement: The state is read again for a new Remote or when the Apple TV wakes
The driver SHALL read the state again when a Remote starts to use a device that is connected,
because the open connection can have missed changes while the Remote was in standby, and when the
Apple TV wakes after the same Companion connection reported it asleep. The read SHALL ask the Apple
TV again for its media control flags, and for now playing unless it did not answer that request at
the connect (MRP always asks). One such read SHALL run at a time.

#### Scenario: A second Remote starts to use the device
- **GIVEN** the device is connected
- **WHEN** a Remote starts to use it
- **THEN** the driver asks the Apple TV again for its media control flags and for now playing

#### Scenario: The Apple TV wakes
- **GIVEN** the Companion connection reported the Apple TV asleep
- **WHEN** it reports the Apple TV awake
- **THEN** the driver asks the Apple TV again for its media control flags and for now playing

### Requirement: The power state is read at each Companion connect
At each new Companion connection, the driver SHALL use the power state that ratv knows, and ask the
Apple TV only when it is not known. A failed request SHALL be asked again after 2, 5 and 10 s, then
logged as `[<name>] power state failed: <error>`. When Companion events were lost, the driver SHALL
read the power state again.

#### Scenario: The Apple TV is not ready right after a connect
- **WHEN** the power request fails right after a connect
- **THEN** the driver asks again after 2 s

### Requirement: The lists are read at a connect and every 5 minutes
After the power state at a Companion connect, and then every 5 minutes while connected, the driver
SHALL read the accounts, and the apps when the last app list is 4.5 minutes old or older, one
request at a time. A failed read SHALL be tried again after 2, 5 and 10 s, then logged as
`[<name>] app list failed: <error>` or `[<name>] account list failed: <error>`.

#### Scenario: A new app is installed
- **WHEN** an app is installed on the Apple TV
- **THEN** it shows in the app list of the Remote within about 5 minutes

### Requirement: The AirPlay scan runs only when the list is old
At a connect and every 5 minutes, the driver SHALL scan the network for AirPlay devices that can
join the audio group, only while MRP is open, no scan runs and the last scan is 4.5 minutes old or
older. The scan SHALL take 3 s and leave out the Apple TV itself. A failed scan SHALL be logged as
`[<name>] AirPlay scan failed: <error>`.

#### Scenario: Two connects in a minute
- **GIVEN** the AirPlay scan of a connect has ended with a list
- **WHEN** the device connects again within one minute
- **THEN** no new AirPlay scan runs

### Requirement: A lost connection keeps the attributes
When a lost connection makes the entities unavailable (see `remote-presence`), the driver SHALL keep
the other attributes of each entity, also the options and the current option of each select and the
value of each sensor, so the Remote shows the media info again at once when the device is back,
until the Apple TV sends new values.

#### Scenario: The connection drops for a short time
- **WHEN** the connection is lost and the next connect works
- **THEN** the media player shows its title and artwork from before, until the Apple TV sends new
  ones

### Requirement: An old paused item is cleared when the Apple TV wakes
tvOS wakes to the Home Screen, but the app that owns now playing keeps its paused item. When the
Apple TV wakes after the same Companion connection reported it asleep, and the item has a
playback state other than playing, the driver SHALL clear now playing. The same item SHALL keep the
clear until it plays or seeks, or until new media control flags show another player.

#### Scenario: Wake after a paused movie
- **GIVEN** a movie was paused and the Apple TV went to sleep
- **WHEN** the Apple TV wakes to the Home Screen
- **THEN** the media player shows no item, also when the Apple TV sends the paused movie again

#### Scenario: The movie plays again
- **WHEN** the user plays the movie after the wake
- **THEN** the media player shows the movie again

### Requirement: The Home Screen clears now playing
When the screen of the Apple TV changes, the driver SHALL wait until the screen settles, which is
when no screen event came for 1.5 s, and then clear now playing when nothing plays and no app has
media controls. The driver SHALL run the same check at each new connection when the Apple TV reports
no player. A now playing change in the first second after the clear SHALL be shown only if something
plays.

#### Scenario: Home after a paused video
- **GIVEN** a video is paused
- **WHEN** the user presses Home and the app closes its player
- **THEN** after about 1.5 s the media player shows no item
