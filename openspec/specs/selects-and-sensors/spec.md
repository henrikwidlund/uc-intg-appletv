# selects-and-sensors Specification

## Purpose

Defines the options, the current option and the commands of the select entities, and the values
of the sensor entities, of each Apple TV.

## Requirements

### Requirement: Select and sensor state follows the availability
The entity SHALL be `UNAVAILABLE` while the device is not available (see `remote-presence`).
Otherwise each select and each sensor SHALL have the state `ON`. When the state changes, the
driver SHALL also send the options and the current option of each select and the value of each
sensor.

#### Scenario: The device is not available
- **WHEN** the device becomes not available (see `remote-presence`)
- **THEN** each of its selects and sensors gets the state `UNAVAILABLE`

#### Scenario: The device is available again
- **WHEN** the device is available again
- **THEN** each select gets the state `ON` with its options and current option, and each sensor gets `ON` with its value

### Requirement: A select without options or without a current option
A select with no options SHALL send an empty list of options and, except for the app select (see the
requirement `App select`), an empty current option. A select whose current option is not known SHALL
send an empty current option.

#### Scenario: Nothing plays
- **WHEN** nothing plays and the app gives no playback speeds
- **THEN** the playback speed select has the options `[]` and the current option `""`

### Requirement: Option names are unique
When two entries of a select have the same name, the driver SHALL add a number to the later
ones: the second gets ` (2)`, the third ` (3)`, and so on, skipping a name that is already in
the list.

#### Scenario: Two apps with the same name
- **WHEN** the Apple TV has two apps named `TV`
- **THEN** the app select has the options `TV` and `TV (2)`, and selecting `TV (2)` opens the second app

### Requirement: App select
The app select SHALL list the installed apps, sorted by name without regard to upper and lower case,
then by bundle id. Its current option SHALL be the app that the driver opened, until another app
plays media or a later screen change drops it, and else the app that plays media. When the Apple TV
reports the name of an app that is not in the app list, the current option SHALL be that name, which
is not one of the options. Selecting an option SHALL open that app.

#### Scenario: An app opened through the driver
- **WHEN** the Remote selects `Music` in the app select and nothing plays yet
- **THEN** the current option of the app select is `Music`

#### Scenario: An app that is not in the app list
- **WHEN** an app that is not in the app list plays media, and the Apple TV reports its name `Shows`
- **THEN** the current option of the app select is `Shows`, and the options do not change

### Requirement: App select after a screen change
After the driver opened an app, the driver SHALL check each screen change of the Apple TV, and each
connect that finds no player, when the screen settles (see `device-state-sync`). When more than 5 s
have passed since the launch at that time, the app select SHALL drop the opened app, and its current
option SHALL be the app that plays media, or empty. When 5 s or less have passed, the opened app
SHALL stay, because these screen changes come from the launch.

#### Scenario: Another screen opens after the launch
- **GIVEN** the Remote opened `Music` through the app select 10 s ago, and no app has played media since the driver started
- **WHEN** the screen of the Apple TV changes and then settles
- **THEN** the current option of the app select is empty

### Requirement: Audio output select lists groups of AirPlay outputs
The audio output select SHALL list output groups: the Apple TV alone, then the Apple TV with 1,
2, 3 and 4 other AirPlay devices. The other devices are those on the network that can join and
those in the current group, sorted by name. A name is the device name, then the names of the
other devices, separated by `, `. The current group is the current option. Selecting a group SHALL
set the AirPlay outputs of the Apple TV to that group.

#### Scenario: The Apple TV alone
- **WHEN** the Apple TV named `Den` plays on its own outputs
- **THEN** the current option of the audio output select is `Den`

#### Scenario: One speaker joins
- **WHEN** the Remote selects `Den, Kitchen`
- **THEN** the driver sets the AirPlay outputs of the Apple TV to the Apple TV and `Kitchen`

### Requirement: Audio output list limit
The audio output select SHALL add a whole group size only when all groups of that size fit in
64 entries, counting the entries before them. The first size that does not fit SHALL end the
list. When the current group is not in the list, the driver SHALL add it at the end, so the
list can have 65 entries.

#### Scenario: Many AirPlay devices
- **GIVEN** 8 AirPlay devices that can join, so the 56 groups with 3 devices do not fit after the 37 entries before them
- **WHEN** the current group has the Apple TV and 3 of these devices
- **THEN** the list has 38 entries: the Apple TV alone, the 8 groups with 1 device, the 28 groups with 2 devices, and the current group at the end

### Requirement: Audio language and subtitle selects
The audio language select SHALL list the audio tracks of the item: the display name, else the
language tag, else `Track <n>`. When the item has subtitle tracks, the subtitles select SHALL list
`Off` first, then the tracks named the same way, with the automatic track named `Auto`. Subtitles
that are off, or on with a track that is not known, SHALL show the current option `Off`.

#### Scenario: Subtitles are off
- **WHEN** the item has subtitles in English and French and the Apple TV shows none
- **THEN** the subtitles select has the options `Off`, `English`, `French` and the current option `Off`

### Requirement: Subtitles on Auto without an Auto track
When subtitles are on Auto and the list has no automatic track, the subtitles select SHALL show
the current option `Auto`, which is not one of its options. `select_next` and `select_previous`
SHALL then start from `Off`.

#### Scenario: Next subtitle from Auto
- **GIVEN** subtitles on Auto, and the options `Off`, `English`, `French`
- **WHEN** the Remote sends `select_next` to the subtitles select
- **THEN** the driver turns on `English`

### Requirement: Account select
The account select SHALL list the user accounts of the Apple TV. Its current option SHALL be the
account last chosen through the driver, because the Apple TV does not report the current
account. Selecting an option SHALL switch to that account.

#### Scenario: After a restart of the driver
- **WHEN** no account was chosen through the driver since it started
- **THEN** the account select has the accounts as options and an empty current option

### Requirement: Chapter select
The chapter select SHALL list the chapters of the item by title, or `Chapter <n>` for a chapter
without a title. Its current option SHALL be the chapter that contains the playback position.
Selecting an option SHALL seek to the start of that chapter.

#### Scenario: The position moves into the next chapter
- **WHEN** the playback position passes the start of chapter 2
- **THEN** the current option of the chapter select becomes the name of chapter 2

### Requirement: Up Next select
The Up Next select SHALL list the items of the Up Next queue as `<title> - <artist>`, or the
title, or the artist, or `Unknown` without both. It SHALL have no current option. Selecting an
option SHALL play that item.

#### Scenario: A queue item without artist
- **WHEN** the queue has an item with the title `Song` and no artist
- **THEN** the Up Next select has the option `Song`

### Requirement: Playback speed select
The playback speed select SHALL list the speeds that the app allows, up to 2x, with 1x, named
like `1x`, `1.25x` and `1.5x`. It SHALL be empty when the app lists no speed other than 1x or
does not allow a speed change. Its current option SHALL be the listed speed that equals the
playback rate, and empty when the rate is not listed or is 0.

#### Scenario: A paused video
- **WHEN** the app lists 1x and 1.5x and the video is paused
- **THEN** the options are `1x` and `1.5x` and the current option is empty

### Requirement: Shuffle and repeat selects
The shuffle select SHALL have the options `Off`, `Songs`, `Albums`, and the repeat select the
options `Off`, `All`, `One`, in this order. Their current option SHALL be the mode that the
Apple TV reports, `Off` for a mode that is not in the list, and empty when no mode is known.

#### Scenario: Repeat one
- **WHEN** the Apple TV reports that it repeats one item
- **THEN** the current option of the repeat select is `One`

### Requirement: Select commands
A select SHALL take `select_option`, `select_first`, `select_last`, `select_next` and
`select_previous`. `select_next` without a current option SHALL take the first option, and
`select_previous` the last. At the end of the list, they SHALL wrap around unless `cycle` is
`false`. A select command is answered as each entity command is, and shuffle and repeat selects
can be refused (see `command-execution`).

#### Scenario: Next without a current option
- **WHEN** a select has no current option and the Remote sends `select_next`
- **THEN** the driver selects the first option

### Requirement: Errors of a select command
After the answer, an option that is not in the list, and `select_next` or `select_previous` at the
end of the list with `cycle` set to `false`, SHALL give the error `Invalid option`. A command for a
select without options SHALL give `No options available`, and a chapter for which the Apple TV
reports no start time `Chapter has no start`. The repeat and shuffle selects and the audio output
select SHALL give the errors of the matching media player commands (see `media-player`).

#### Scenario: Next at the end with cycle false
- **WHEN** the current option is the last and the Remote sends `select_next` with `cycle: false`
- **THEN** the Remote gets `OK`, nothing changes, and the log has the error `Invalid option`

#### Scenario: An option that is not in the list
- **WHEN** the Remote sends `select_option` with an option that the select does not have
- **THEN** the Remote gets `OK`, nothing changes, and the log has the error `Invalid option`

#### Scenario: A select without options
- **WHEN** the Remote sends `select_first` to a select with no options
- **THEN** the Remote gets `OK`, nothing changes, and the log has the error `No options available`

#### Scenario: Repeat while nothing plays
- **WHEN** nothing plays and the Remote sends `select_option` with `All` to the repeat select
- **THEN** the Remote gets `OK`, nothing changes, and the log has the error `Nothing is playing: repeat is not available`

#### Scenario: An output group before the output id is known
- **WHEN** the Apple TV has not reported its own output id yet, and the Remote selects an entry of the audio output select
- **THEN** the Remote gets `OK`, nothing changes, and the log has the error `Output id of the Apple TV is not known`

#### Scenario: A chapter without a start
- **WHEN** the Remote selects a chapter for which the Apple TV reports no start time
- **THEN** the Remote gets `OK`, nothing changes, and the log has the error `Chapter has no start`

### Requirement: Sensors that show the current option of a select
The sensors `app`, `audio_output`, `audio_language`, `subtitles`, `playback_speed`, `shuffle` and
`repeat` SHALL show the current option of the select with the same suffix, or an empty text
without one. When the playback speed select has no matching option, the playback speed sensor
SHALL show the playback rate, named the same way, while the rate is above 0.

#### Scenario: A speed that the app does not list
- **WHEN** the app plays at 1x and lists no speeds
- **THEN** the playback speed select is empty and the playback speed sensor shows `1x`

### Requirement: Episode, genre, content rating and audio format sensors
The episode sensor SHALL show the series name and the episode as `<series> - S<season>E<episode>`,
with the parts that are known; the season shows only with an episode. The genre and content
rating sensors SHALL show the values of the item. All four SHALL be empty while the Apple TV is
asleep or the item has no value.

#### Scenario: A TV episode
- **WHEN** an episode plays with the series `Show`, season 2 and episode 5
- **THEN** the episode sensor shows `Show - S2E5`

### Requirement: Audio format names
The audio format sensor SHALL show `Stereo`, `High quality stereo`, `Lossless`,
`Hi-Res Lossless` or `Spatial` for the audio tier of the item. A spatial stream with another tier
SHALL add `, spatial`. A spatial stream with no known tier SHALL show `Spatial`. Without either,
the sensor SHALL be empty.

#### Scenario: Spatial lossless
- **WHEN** the item has the tier lossless and is spatial
- **THEN** the audio format sensor shows `Lossless, spatial`

### Requirement: Live sensor
The live sensor SHALL be `on` when the app says that the item is live. When the app does not say,
it SHALL be `on` when an item plays or is paused without a duration. It SHALL be `off` otherwise
and while the Apple TV is asleep.

#### Scenario: A stream without a duration
- **WHEN** an app plays an item without a duration and does not say whether it is live
- **THEN** the live sensor shows `on`

### Requirement: Volume control sensor
The volume control sensor SHALL be `on` when the Apple TV reports that it can change the volume,
`off` when it reports that it cannot, and have no value while this is not known.

#### Scenario: An Apple TV without volume control
- **WHEN** the Apple TV reports that it cannot change the volume of the TV or receiver
- **THEN** the volume control sensor shows `off`
