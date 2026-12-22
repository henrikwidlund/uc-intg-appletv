# Spec Delta

## MODIFIED Requirements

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

## ADDED Requirements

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
