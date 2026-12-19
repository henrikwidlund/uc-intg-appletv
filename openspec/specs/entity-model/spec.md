# entity-model Specification

## Purpose

Defines which entities the driver offers for each configured Apple TV, how their ids and names
are formed, and in which order a Remote gets them.

## Requirements

### Requirement: Each Apple TV has a fixed set of entities
The driver SHALL offer 26 entities for each configured Apple TV: one media player, one remote,
one voice assistant, 10 selects and 13 sensors. Every Apple TV has all of them, whatever its
model or the apps on it.

#### Scenario: One Apple TV is configured
- **WHEN** a Remote sends `get_available_entities` to a driver with one configured Apple TV
- **THEN** the answer lists 26 entities: 1 `media_player`, 1 `remote`, 1 `voice_assistant`, 10 `select` and 13 `sensor`

#### Scenario: Two Apple TVs are configured
- **WHEN** a Remote sends `get_available_entities` to a driver with two configured Apple TVs
- **THEN** the answer lists 52 entities, and no two entities have the same id

### Requirement: Entity ids are built from the device key
The id of an entity SHALL be `<type>.<key>` for the media player, the remote and the voice
assistant, and `<type>.<key>.<suffix>` for a select or a sensor. `<type>` is the entity type of
the Integration API, `<key>` is the 12-character key of the device, and `<suffix>` names the
select or sensor in snake case. An id has only ASCII letters, digits, `.`, `_` and `-`, and has
at most 34 characters.

#### Scenario: Ids of one device
- **GIVEN** a device with the key `AABBCCDDEEFF`
- **WHEN** a Remote reads the available entities
- **THEN** the ids include `media_player.AABBCCDDEEFF`, `remote.AABBCCDDEEFF`, `voice_assistant.AABBCCDDEEFF`, `select.AABBCCDDEEFF.audio_output` and `sensor.AABBCCDDEEFF.is_live`

#### Scenario: The longest id
- **WHEN** the id of the sensor `content_rating` or the select `audio_language` is built for a 12-character key
- **THEN** it has 34 characters

### Requirement: Select and sensor suffixes
The selects SHALL have the suffixes `app`, `audio_output`, `audio_language`, `subtitles`,
`account`, `chapter`, `up_next`, `playback_speed`, `shuffle` and `repeat`. The sensors SHALL have
the suffixes `app`, `audio_output`, `audio_language`, `subtitles`, `playback_speed`, `shuffle`,
`repeat`, `episode`, `genre`, `content_rating`, `audio_format`, `is_live` and `volume_control`.

#### Scenario: The live sensor
- **WHEN** a Remote reads the available entities of a device with the key `AABBCCDDEEFF`
- **THEN** the sensor that shows live content has the id `sensor.AABBCCDDEEFF.is_live`

### Requirement: Entity ids stay while the device key stays
The entity ids of a device SHALL depend only on its key. A restart of the driver, a new name, a
new address or a new pairing of the same device SHALL keep the ids, so that activities and pages
on the Remote keep working.

#### Scenario: The device gets a new name
- **WHEN** the name of a configured Apple TV changes
- **THEN** each of its entities keeps its id

### Requirement: Entity names follow the device name
The English name of an entity SHALL be the device name, followed by a space and the name of the
entity kind. The media player has the device name only. The kind names are `Remote`, `Siri`, and
for the selects and sensors `App`, `Audio output`, `Audio language`, `Subtitles`, `Account`,
`Chapter`, `Up Next`, `Playback speed`, `Shuffle`, `Repeat`, `Episode`, `Genre`,
`Content rating`, `Audio format`, `Live` and `Volume control`.

#### Scenario: Names of a device named Den
- **WHEN** a Remote reads the available entities of an Apple TV named `Den`
- **THEN** the media player is named `Den`, the remote `Den Remote`, the voice assistant `Den Siri` and the audio output select `Den Audio output`

### Requirement: A new device name renames the entities
When the name of a configured Apple TV changes, by a setup or because the driver found a new
name on the network, the driver SHALL give each of its entities the new name. The entities SHALL
keep their ids, their attributes and the subscriptions of the Remotes.

#### Scenario: The Apple TV is renamed on the network
- **GIVEN** a Remote subscribed to the media player of an Apple TV named `Den`
- **WHEN** the driver finds that the Apple TV is now named `Living room`
- **THEN** the media player is named `Living room`, keeps its id and attributes, and the Remote stays subscribed

### Requirement: Entities are listed in id order
A Remote SHALL get the lists of entities and of entity states in the order of the entity ids. So
the media players and the remotes come before the selects, the sensors and the voice assistants.

#### Scenario: Order of the available entities
- **WHEN** a Remote sends `get_available_entities` to a driver with one Apple TV
- **THEN** the media player is first and the remote second, followed by the selects, the sensors and the voice assistant

### Requirement: Device classes of the media player, selects and sensors
The media player SHALL have the device class `tv`. A select SHALL have no device class and no
options in its definition; its options are attributes. The sensors `is_live` and `volume_control`
SHALL have the device class `binary`; the other sensors SHALL have the device class `custom`.
Selects and sensors have no features.

#### Scenario: Definition of the volume control sensor
- **WHEN** a Remote reads the definition of `sensor.<key>.volume_control`
- **THEN** it has the device class `binary` and no features
