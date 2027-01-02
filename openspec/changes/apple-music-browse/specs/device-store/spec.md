# Spec Delta

## ADDED Requirements

### Requirement: A device can have a Music User Token
A device in `config.json` SHALL have the optional text field `apple_music_user_token`. A device
without a token SHALL have no such field. A token that is not a text or fails the check of
`Tokens have only visible ASCII characters` (see `apple-music`) SHALL be dropped, and the log
line of replaced values SHALL name the field and never its value. A `null` value SHALL give no
token, without a warning.

#### Scenario: A file of an earlier version
- **WHEN** a device in `config.json` has no `apple_music_user_token`
- **THEN** the device loads without a token, and a later write adds no such field

#### Scenario: A value that is not a text
- **WHEN** a device in `config.json` has `"apple_music_user_token": 12`
- **THEN** the device loads without a token and the log warns
  `[<name>] stored values that cannot be used were replaced or dropped: apple_music_user_token`

### Requirement: Values found on the network keep the Music User Token
When the driver stores values that it found on the network for a device, or a setup changes its
options or its pairing, the device SHALL keep its Music User Token.

#### Scenario: Pair a device again
- **WHEN** the user pairs a device with a Music User Token again
- **THEN** the device keeps the token
