# media-player Specification

## Purpose

Defines the media player entity of an Apple TV: its features and simple commands, the attributes
it reports, how its commands map to the Apple TV, and media browsing and play media.

## Requirements

### Requirement: Media player features
The media player SHALL have 35 features, in this order: the playback and media features `on_off`,
`toggle`, `play_pause`, `stop`, `next`, `previous`, `fast_forward`, `rewind`, `seek`, `repeat`,
`shuffle`, `media_duration`, `media_position`, `media_title`, `media_artist`, `media_album`,
`media_image_url` and `media_type`, then the control features, then the volume features. `on`,
`off` and `toggle` SHALL work as for the remote entity (see `remote-entity`). Press-and-hold
can add one more.

#### Scenario: Definition of the media player
- **WHEN** a Remote reads the available entities, with press-and-hold off
- **THEN** the media player has the 35 features, starting with `on_off` and ending with `unmute`, and no `search_media` feature

### Requirement: Media player control features
After the playback and media features, the media player SHALL have the control features `home`,
`menu`, `context_menu`, `guide`, `dpad`, `channel_switcher`, `select_source`,
`select_sound_mode`, `audio_track`, `subtitle`, `play_media` and `browse_media`, and last the
volume features `volume`, `volume_up_down`, `mute_toggle`, `mute` and `unmute`.

#### Scenario: Browse is offered
- **WHEN** a Remote reads the definition of the media player
- **THEN** its features include `browse_media` and `play_media`

### Requirement: Volume features are always listed
The media player SHALL list its five volume features for every Apple TV, also one that reports that
it cannot change the volume. The feature list SHALL NOT change while the driver runs. Whether volume
control works shows in the volume control sensor (see `selects-and-sensors`). While volume control
does not work, `volume` and the mute commands SHALL give the error
`Volume control is not available on this Apple TV` after the answer, and `volume_up` and
`volume_down` SHALL send their keys.

#### Scenario: HDMI without volume control
- **WHEN** the Apple TV reports that it cannot change the volume of the TV or receiver
- **THEN** the media player keeps its volume features

#### Scenario: A volume command without volume control
- **WHEN** the Remote sends `volume` with `volume: 30` and the Apple TV cannot change the volume
- **THEN** the Remote gets `OK`, and the log has the error `Volume control is not available on this Apple TV`

### Requirement: Simple commands
The media player SHALL list, in this order, the simple commands `APP_SWITCHER`, `SCREENSAVER`,
`CONTROL_CENTER`, `SKIP_FORWARD`, `SKIP_BACKWARD`, `FAST_FORWARD_BEGIN`, `FAST_FORWARD_END`,
`REWIND_BEGIN`, `REWIND_END`, `SWIPE_LEFT`, `SWIPE_RIGHT`, `SWIPE_UP`, `SWIPE_DOWN`, `PLAY`,
`PAUSE`, `PLAY_PAUSE_KEY`, `PLAY_PAUSE_HOLD`, `LIKE`, `DISLIKE`, `NEXT_CHAPTER` and
`PREVIOUS_CHAPTER`. `PLAY_PAUSE_HOLD` SHALL hold the Play/Pause key for 1 s.

#### Scenario: Play/Pause hold
- **WHEN** the Remote sends the simple command `PLAY_PAUSE_HOLD`
- **THEN** the driver holds the Play/Pause key of the Apple TV for 1 s

### Requirement: Skip commands use the interval of the app
`SKIP_FORWARD` and `SKIP_BACKWARD` SHALL skip by the skip interval of the app, or by 10 s when the
app gives no usable interval.

#### Scenario: Skip
- **WHEN** the Remote sends `SKIP_FORWARD`
- **THEN** the driver skips forward by the skip interval of the app, or 10 s when the app gives no
  usable interval

### Requirement: Unknown and unsupported media player commands
A simple command that the driver does not have SHALL be answered with code 501 and the text
`Unknown command: "<command>"`. The commands `digit_0` to `digit_9`, the color keys, `info`,
`record`, `my_recordings`, `live`, `eject`, `open_close`, `settings` and `clear_playlist`, and a
repeat mode that the driver does not know, SHALL be answered with code 200, send nothing to the
Apple TV and be logged at debug level (see `command-execution`).

#### Scenario: An unknown simple command
- **WHEN** the Remote sends the command id `MY_MENU` to the media player
- **THEN** it gets code 501 with the text `Unknown command: "MY_MENU"`

#### Scenario: A command without an Apple TV command
- **WHEN** the Remote sends the command id `info` to the media player
- **THEN** it gets code 200, and nothing is sent to the Apple TV

### Requirement: Navigation commands of the media player
The cursor commands SHALL press the arrow keys, `cursor_enter` the Select key, `back` the Back
(Menu) key, `home` the Home key, `guide` the Guide key, and `channel_up` and `channel_down` the
channel keys. `menu` SHALL open Control Center and `context_menu` the context menu.

#### Scenario: The menu command
- **WHEN** the Remote sends `menu` to the media player
- **THEN** the Apple TV opens Control Center

### Requirement: Playback commands of the media player
`play_pause`, `stop`, `next`, `previous` and `seek` SHALL go to the Apple TV as they are, with
`seek` at the position in seconds. `fast_forward` and `rewind` SHALL start a fast forward or a
rewind that runs until the matching end command, or until a playback command ends it (see
`command-execution`). `repeat` SHALL set `OFF`, `ALL` or `ONE`, and `shuffle` SHALL set shuffle by
songs or off. `repeat` and `shuffle` can be refused (see `command-execution`).

#### Scenario: Shuffle on
- **WHEN** the Remote sends `shuffle` with `shuffle: true`
- **THEN** the driver sets shuffle by songs on the Apple TV

### Requirement: Repeat and shuffle need something that plays
When nothing plays, `repeat` and `shuffle` SHALL give the error
`Nothing is playing: repeat is not available` or `Nothing is playing: shuffle is not available`
after the answer (see `command-execution`).

#### Scenario: Repeat while nothing plays
- **WHEN** nothing plays and the Remote sends `repeat` with `repeat: ALL`
- **THEN** the Remote gets `OK`, and the log has the error `Nothing is playing: repeat is not available`

#### Scenario: Shuffle while nothing plays
- **WHEN** nothing plays and the Remote sends `shuffle` with `shuffle: true`
- **THEN** the Remote gets `OK`, and the log has the error `Nothing is playing: shuffle is not available`

### Requirement: Volume commands of the media player
`volume` SHALL set the volume of the Apple TV in percent. With the device option to change the
volume on all connected devices, it SHALL also set each other AirPlay output of the group to the
same level. `volume_up` and `volume_down` SHALL press the volume keys. `mute` and `unmute` SHALL
set mute. `mute_toggle` SHALL unmute when the last known mute state is on, and mute otherwise.

#### Scenario: Volume with a speaker group
- **GIVEN** the option to change the volume on all connected devices is on, and a speaker plays with the Apple TV
- **WHEN** the Remote sends `volume` with `volume: 40`
- **THEN** the Apple TV and the speaker are set to 40 percent

### Requirement: Source and sound mode commands
`select_source` SHALL open the app with that name in the source list, and `select_sound_mode`
SHALL set the output group with that name in the sound mode list. A name that is not in the
list gives the error `Unknown source: "<name>"` or `Unknown sound mode: "<name>"` after the answer
(see `command-execution`). Before the Apple TV reports its own output id, `select_sound_mode` SHALL
give the error `Output id of the Apple TV is not known`.

#### Scenario: A second app with the same name
- **WHEN** the Remote sends `select_source` with `source: "TV (2)"`
- **THEN** the driver opens the second app named `TV`

#### Scenario: A sound mode before the output id is known
- **WHEN** the Apple TV has not reported its own output id yet, and the Remote sends `select_sound_mode`
- **THEN** the Remote gets `OK`, and the log has the error `Output id of the Apple TV is not known`

### Requirement: Audio track and subtitle commands
`audio_track` SHALL turn on the next audio track of the item, after the last the first. `subtitle`
SHALL step from off to the first subtitle track, then to each next track, and from the last
track to off. Without tracks, the command gives the error `No audio tracks` or `No subtitles`
after the answer (see `command-execution`).

#### Scenario: Subtitles from the last track
- **WHEN** the last subtitle track is on and the Remote sends `subtitle`
- **THEN** the driver turns subtitles off

### Requirement: Media player state
The entity SHALL be `UNAVAILABLE` while the device is not available (see `remote-presence`).
Otherwise the media player state SHALL be `OFF` while the Apple TV is asleep, `PLAYING` while it
plays, `PAUSED` while it is paused or interrupted, `BUFFERING` while it seeks, and `STANDBY`
while it is awake and nothing plays.

#### Scenario: The Apple TV goes to sleep
- **WHEN** the Apple TV reports that it is asleep
- **THEN** the media player state is `OFF`

### Requirement: Volume and mute attributes
The `volume` attribute SHALL be the volume of the Apple TV in percent, rounded. With the option to
change the volume on all connected devices, it SHALL be the average of the outputs of the group that
report a volume, or the Apple TV volume when no output reports one. While the volume or the mute
state is not known, the driver SHALL leave the attribute out, so the Remote keeps its last value.

#### Scenario: The volume is not known
- **WHEN** the Apple TV is connected and has not reported a volume yet
- **THEN** the media player update has no `volume` and no `muted` attribute

### Requirement: Media text attributes while the Apple TV is awake
While the Apple TV is awake, the driver SHALL send `media_title`, `media_artist`, `media_album` and
`media_type`, with an empty text for a value that the Apple TV does not report. For a TV episode,
`media_title` SHALL be the episode title and `media_artist` the series name, when the app gives
no artist.

#### Scenario: A TV episode
- **WHEN** an episode with the episode title `Pilot` of the series `Show` plays
- **THEN** `media_title` is `Pilot`, `media_artist` is `Show` and `media_type` is `tv_show`

### Requirement: Media type values
`media_type` SHALL be `music` for audio, `podcast` for an audio podcast, `tv_show` for a video with
a series name or an episode number, `video` for another video, and empty when the Apple TV does not
know the type.

#### Scenario: A song
- **WHEN** a song plays in the Music app
- **THEN** `media_type` is `music`

### Requirement: The app name is the title when nothing plays
When the item has no title, `media_title` SHALL be the name of the current app, the same text as
`source`, and empty without an app. A change of the app SHALL send the new title while there is
no media title. While the Apple TV is asleep, the title SHALL be `null`.

#### Scenario: An app is current and nothing plays
- **WHEN** the app `Music` is current and nothing plays
- **THEN** `media_title` is `Music`

### Requirement: Media attributes are cleared while the Apple TV is asleep
While the Apple TV is asleep, the driver SHALL send `null` for `media_title`, `media_artist`,
`media_album`, `media_type`, `media_image_url`, `media_duration`, `media_position` and
`media_position_updated_at`, in the same update as the state `OFF`.

#### Scenario: The Apple TV goes to sleep while a song plays
- **WHEN** the Apple TV reports that it is asleep
- **THEN** the Remote gets the state `OFF` and `null` for the title, artist, album, type, image, duration and position

### Requirement: Source and sound mode attributes
`source_list` and `source` SHALL be the options and the current option of the app select, and
`sound_mode_list` and `sound_mode` those of the audio output select, with an empty current option
sent as empty (see `selects-and-sensors`). These SHALL also be sent while the Apple TV is asleep.

#### Scenario: The output group changes
- **WHEN** a speaker joins the AirPlay group of the Apple TV named `Den`
- **THEN** `sound_mode` becomes `Den, <speaker name>`

### Requirement: Repeat and shuffle attributes
`repeat` SHALL be `ALL` or `ONE` when the Apple TV reports this mode, and `OFF` otherwise.
`shuffle` SHALL be true when the Apple TV shuffles by songs or by albums, and false otherwise.

#### Scenario: Shuffle by albums
- **WHEN** the Apple TV reports shuffle by albums
- **THEN** `shuffle` is true

### Requirement: Browse the apps and Up Next
`browse_media` without a media id SHALL return the directory `Apple TV` (id `root`) with the
directories `Apps` (id `apps`) and `Up Next` (id `up_next`). `apps` SHALL list the installed apps
in the order of the app select, each with the id `app:<bundle id>`, the class `app` and playable.

#### Scenario: The top level
- **WHEN** the Remote sends `browse_media` without a media id
- **THEN** it gets `Apple TV` with the two browsable directories `Apps` and `Up Next`, and the total 2

### Requirement: Browse Up Next
`up_next` SHALL list the items of the Up Next queue that have an id, each with the id
`queue:<id>`, the class `track`, playable, the title or `Unknown`, and the artist and the
duration in whole seconds when known. Queue items without an id SHALL be left out.

#### Scenario: A queue item without an id
- **WHEN** the queue has three items and one has no id
- **THEN** `up_next` lists two items and the total 2

### Requirement: Browse answers from the last known state
The driver SHALL answer `browse_media` from the last known state of the Apple TV, with no request
to it, also while it is not connected. A page uses the page and limit of the request (page 1 and
limit 10 by default, at most 100), and the answer has the total. Another media id SHALL be
answered with code 404 and the text `Unknown media_id: "<id>"`. A failed browse SHALL be logged
as `browse for <entity_id> not done: <error>`.

#### Scenario: An unknown media id
- **WHEN** the Remote sends `browse_media` with `media_id: "movies"`
- **THEN** it gets code 404 with the text `Unknown media_id: "movies"`
- **AND** the log has the line
  `browse for media_player.<key> not done: Not found: Unknown media_id: "movies"`

### Requirement: Play media ids
`play_media` with `queue:<id>` SHALL play the Up Next item with that id. `play_media` with
`app:<bundle id>`, or with a bundle id without the prefix, SHALL open that app. An empty bundle
id, or a queue id that is not in Up Next, gives the error `Empty media_id` or
`Item not in Up Next: "<id>"` after the answer (see `command-execution`).

#### Scenario: Open an app from browse
- **WHEN** the Remote sends `play_media` with `media_id: "app:com.apple.TVMusic"`
- **THEN** the Apple TV opens the Music app

### Requirement: Stable media ids and no search
The media player SHALL tell the Remote that the ids of browse are stable. It SHALL NOT offer
search: `search_media` SHALL be answered with code 501.

#### Scenario: A search request
- **WHEN** the Remote sends `search_media` to the media player
- **THEN** it gets code 501

### Requirement: A skip while paused moves the position
While the item is paused, its position is known, MRP is open and the app lists the seek
command, `SKIP_FORWARD` and `SKIP_BACKWARD` SHALL move the position by the skip interval of the
app with a seek, at least to 0 and at most to a known length, unless ratv keeps the app on the
skip. A skip shortly after the last seek SHALL build on its target while the reported position
has not moved away. Otherwise the skip SHALL be sent as a skip. The app can start playback.

#### Scenario: Skip while paused
- **GIVEN** a paused video at 30 s with a skip interval of 10 s
- **WHEN** the Remote sends `SKIP_FORWARD`
- **THEN** the position moves to 40 s

#### Scenario: Held skip while paused
- **GIVEN** a paused video at 30 s with a skip interval of 10 s
- **WHEN** the Remote sends `SKIP_FORWARD` three times, each before the position of the last one
  shows
- **THEN** the position moves to 60 s

#### Scenario: Skip back near the start
- **GIVEN** a paused video at 5 s with a skip interval of 10 s
- **WHEN** the Remote sends `SKIP_BACKWARD`
- **THEN** the position moves to 0 s

#### Scenario: Skip while playing
- **GIVEN** a video that plays
- **WHEN** the Remote sends `SKIP_FORWARD`
- **THEN** the driver sends a skip, as the requirement "Skip commands use the interval of the
  app" says

### Requirement: The press-and-hold feature of the media player
With press-and-hold on (see `press-and-hold`), the media player SHALL have the feature
`press_and_hold` as the last feature, after its 35 features, of which `unmute` is the last. With
it off, the media player SHALL NOT have this feature.

#### Scenario: Press-and-hold on
- **WHEN** the driver starts with press-and-hold on
- **THEN** the media player has its 35 features and then, as the last feature, `press_and_hold`

#### Scenario: Press-and-hold off
- **WHEN** the driver starts without `UC_PRESS_AND_HOLD`
- **THEN** the media player has no `press_and_hold` feature
