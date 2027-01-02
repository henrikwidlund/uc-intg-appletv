# Spec Delta

## MODIFIED Requirements

### Requirement: Media player features
The media player SHALL have up to 35 features, in this order: the playback and media features
`on_off`, `toggle`, `play_pause`, `stop`, `next`, `previous`, `fast_forward`, `rewind`, `seek`,
`repeat`, `shuffle`, `media_duration`, `media_position`, `media_title`, `media_artist`,
`media_album`, `media_image_url` and `media_type`, then the control features, then the volume
features. `on`, `off` and `toggle` SHALL work as for the remote entity (see `remote-entity`).
Press-and-hold can add one more.

#### Scenario: Definition of the media player
- **WHEN** a Remote reads the available entities at the start of the driver, with press-and-hold
  off and no Apple Music developer token
- **THEN** the media player has the 35 features, starting with `on_off` and ending with `unmute`,
  and no `search_media` feature

### Requirement: Browse the apps and Up Next
`browse_media` without a media id SHALL return the directory `Apple TV` (id `root`) with the
directories `Apps` (id `apps`) and `Up Next` (id `up_next`), and `Apple Music` (id `am:`) while
an Apple Music developer token is stored (see `apple-music`). `apps` SHALL list the installed
apps in the order of the app select, each with the id `app:<bundle id>`, the class `app` and
playable.

#### Scenario: The top level
- **WHEN** the Remote sends `browse_media` without a media id, and no Apple Music developer token
  is stored
- **THEN** it gets `Apple TV` with the two browsable directories `Apps` and `Up Next`, and the total 2

### Requirement: Browse answers from the last known state
The driver SHALL answer `browse_media` from the last known state of the Apple TV, with no request
to it, also while it is not connected. A page uses the page and limit of the request (page 1 and
limit 10 by default, at most 100), and the answer has the total when known. Another media id
SHALL be answered with code 404 and the text `Unknown media_id: "<id>"`. A failed browse SHALL be
logged as `browse for <entity_id> not done: <error>`. An Apple Music id asks Apple (see
`apple-music`).

#### Scenario: An unknown media id
- **WHEN** the Remote sends `browse_media` with `media_id: "movies"`
- **THEN** it gets code 404 with the text `Unknown media_id: "movies"`
- **AND** the log has the line
  `browse for media_player.<key> not done: Not found: Unknown media_id: "movies"`

### Requirement: Stable media ids and no search
The media player SHALL tell the Remote that the ids of browse and of search are stable. It SHALL
NOT offer search while no Apple Music developer token is stored: `search_media` SHALL then be
answered with code 501.

#### Scenario: A search request
- **WHEN** no Apple Music developer token is stored and the Remote sends `search_media` to the
  media player
- **THEN** it gets code 501

### Requirement: Play media ids
`play_media` with `queue:<id>` SHALL play the Up Next item with that id. `play_media` with
`app:<bundle id>`, or with another id that has no `am:` prefix (see `apple-music`), SHALL open
that app, except an app that is not installed (see `An app that is not installed is not
opened`). An empty bundle id, or a queue id that is not in Up Next, gives the error `Empty
media_id` or `Item not in Up Next: "<id>"` after the answer (see `command-execution`).

#### Scenario: Open an app from browse
- **WHEN** the Remote sends `play_media` with `media_id: "app:com.apple.TVMusic"`
- **THEN** the Apple TV opens the Music app

#### Scenario: An Apple Music id is not a bundle id
- **WHEN** the Remote sends `play_media` with `media_id: "am:song:1440857781"`
- **THEN** the driver plays the song and does not open an app

### Requirement: Media player control features
After the playback and media features, the media player SHALL have the control features `home`,
`menu`, `context_menu`, `guide`, `dpad`, `channel_switcher`, `select_source`,
`select_sound_mode`, `audio_track`, `subtitle`, `play_media` and `browse_media`, then the search
features when it lists them (see `The search features follow the Apple Music developer token`),
and last the volume features that it lists, in the order `volume`, `volume_up_down`,
`mute_toggle`, `mute` and `unmute`.

#### Scenario: Browse is offered
- **WHEN** a Remote reads the definition of the media player
- **THEN** its features include `browse_media` and `play_media`

### Requirement: The press-and-hold feature of the media player
With press-and-hold on (see `press-and-hold`), the media player SHALL have the feature
`press_and_hold` as the last feature, after all the features that it lists. With it off, the
media player SHALL NOT have this feature.

#### Scenario: Press-and-hold on
- **WHEN** the driver starts with press-and-hold on and no Apple Music developer token is stored
- **THEN** the media player has its 35 features and then, as the last feature, `press_and_hold`

#### Scenario: Press-and-hold on without volume control
- **GIVEN** press-and-hold is on
- **WHEN** the Apple TV reports that it cannot change the volume
- **THEN** the media player has no volume features, and `press_and_hold` is its last feature

#### Scenario: Press-and-hold off
- **WHEN** the driver starts without `UC_PRESS_AND_HOLD`
- **THEN** the media player has no `press_and_hold` feature

### Requirement: The features keep their last value while the Apple TV does not report them
The media player SHALL keep the features it has while the Apple TV is not connected, while MRP is
not connected, and while the Apple TV has not reported the value that a feature depends on. When
the driver adds the Apple TV, the media player SHALL have all features, the search features only
while an Apple Music developer token is stored. The search features follow the token, not the
Apple TV (see `The search features follow the Apple Music developer token`).

#### Scenario: A connect without MRP
- **GIVEN** the media player has no `volume` feature
- **WHEN** the Apple TV connects with Companion only
- **THEN** the media player keeps its features, and the Remote gets no new definition

#### Scenario: The Apple TV goes away
- **GIVEN** the media player has no `shuffle` feature
- **WHEN** the Apple TV disconnects
- **THEN** the media player keeps its features while it is `UNAVAILABLE`

#### Scenario: The driver adds the Apple TV without a token
- **WHEN** no developer token is stored and the driver adds the Apple TV
- **THEN** the media player has all other features and no search features

### Requirement: A change of the features keeps the entity
When the features change, the driver SHALL give the media player the new definition with the same
id and the current name. The media player SHALL keep its attributes and the subscriptions of the
Remotes, and Remotes that support it SHALL get the new definition. A rename, by a setup or by a
name found on the network, and a restart of the device after a panic SHALL keep the features that
the Apple TV reported last, and the search features of the stored developer token.

#### Scenario: A rename after a feature change
- **GIVEN** the media player has no `volume` feature
- **WHEN** the driver finds a new name of the Apple TV on the network
- **THEN** the media player has the new name and still has no `volume` feature

#### Scenario: A change while a Remote is subscribed
- **GIVEN** a Remote subscribed to the media player
- **WHEN** the Apple TV reports that it cannot change the volume
- **THEN** the Remote stays subscribed, and the media player keeps its id and attributes

#### Scenario: A restart after a panic
- **WHEN** a device restarts after a panic while a token is stored
- **THEN** the media player keeps the search features

## ADDED Requirements

### Requirement: The search features follow the Apple Music developer token
While an Apple Music developer token is stored, the media player SHALL list `search_media` and
`search_media_classes` right after `browse_media`, two more than `Media player features` counts,
and the attribute `search_media_classes` SHALL be `album`, `playlist`, `artist`, `track` and
`directory`. A stored or removed token SHALL change them at once, also while the Apple TV is not
connected. A failed search SHALL be logged as a failed browse is, with `search` in place of
`browse`.

#### Scenario: A token is stored
- **WHEN** the setup stores an Apple Music developer token
- **THEN** the media player gets a new definition with `search_media` and `search_media_classes`,
  and keeps its id, attributes and subscriptions

#### Scenario: The token is removed while the Apple TV is away
- **WHEN** the Apple TV is not connected and the setup removes the developer token
- **THEN** the media player has no `search_media` and no `search_media_classes` feature

#### Scenario: A device that was given up
- **WHEN** the setup stores a developer token while a device is given up after too many panics
  (see `driver-runtime`)
- **THEN** that media player gets the search features only at the next start of the device

#### Scenario: A failed search in the log
- **WHEN** a search of Apple Music fails
- **THEN** the log has `search for media_player.<key> not done: <error>`
