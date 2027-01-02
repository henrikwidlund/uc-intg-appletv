# Spec Delta

## MODIFIED Requirements

### Requirement: The menu offers the own actions
A setup of a configured driver SHALL show a menu with `Add a new device`, `Remove a device`,
`Remove all devices and set up again` and `Configure a device`. With the advanced setup the menu
SHALL also offer the backup when a device is configured, the restore, `Pair a device again`, and
`Change the log level` as its last item. With one device, an own action SHALL use it without the
device page; `Remove a device` SHALL still show the page.

#### Scenario: The advanced menu
- **WHEN** a user starts the setup of a configured driver with the advanced setup
- **THEN** the menu offers add, remove, reset, backup, restore, configure a device, pair a device again, the Apple Music developer token and the log level

### Requirement: A first setup and a reset keep matching devices
A first setup and a reset SHALL replace all configured devices, but only when an Apple TV is
paired; an abort SHALL keep them. A paired Apple TV of a configured device SHALL keep the key,
name, volume option, Music User Token and unknown fields of that device, so its entity ids stay.

#### Scenario: An aborted reset
- **WHEN** the user starts a reset and aborts at the PIN page
- **THEN** all configured devices stay

#### Scenario: A reset that pairs a configured Apple TV
- **WHEN** a reset pairs the Apple TV of a configured device
- **THEN** that device keeps its key and its options, and the other devices are removed

#### Scenario: A reset keeps the sign-in
- **WHEN** a reset pairs the Apple TV of a configured device that has a Music User Token
- **THEN** that device keeps the Music User Token

## ADDED Requirements

### Requirement: The menu offers the Apple Music actions
The menu SHALL also offer `Sign in to Apple Music` while an Apple Music developer token is
stored, or while a configured Apple TV has a Music User Token. Without a developer token, the
action SHALL apply only to the Apple TVs with a Music User Token. With the advanced setup the menu
SHALL also offer `Apple Music developer token`, before `Change the log level`. When the sign-in
applies to one Apple TV, it SHALL use it without the device page.

#### Scenario: The advanced menu
- **WHEN** a user starts the setup of a configured driver with the advanced setup, no developer
  token is stored, and no Apple TV has a Music User Token
- **THEN** the menu offers `Apple Music developer token` and not `Sign in to Apple Music`

#### Scenario: The menu with a developer token
- **WHEN** a user starts the setup of a configured driver, and a developer token is stored
- **THEN** the menu also offers `Sign in to Apple Music`

#### Scenario: The menu with a sign-in and no developer token
- **WHEN** no developer token is stored, one Apple TV has a Music User Token and another has none
- **THEN** the menu offers `Sign in to Apple Music`, and it uses the Apple TV with the token
  without the device page

### Requirement: The developer token page
`Apple Music developer token` SHALL show a page with the note `A MusicKit developer token of an
Apple Developer account.`, the text `A token is stored.` while one is, an empty password field
`Developer token`, and while a token is stored the checkbox `Remove the token`. An entered token
SHALL be stored. A field that is empty after the trim SHALL keep the stored token. The checkbox
SHALL remove it. Each ends the setup.

#### Scenario: A token is entered
- **WHEN** the user enters a token and confirms the page
- **THEN** the driver stores the token, and the setup ends

#### Scenario: The field is empty
- **WHEN** the user confirms the page with an empty field, and a token is stored
- **THEN** the stored token does not change

#### Scenario: The token is removed
- **WHEN** the user checks `Remove the token` and confirms the page
- **THEN** the driver removes the token, and while no Apple TV has a Music User Token the menu no
  longer offers `Sign in to Apple Music`

#### Scenario: A token and the checkbox
- **WHEN** the user enters a token, checks `Remove the token` and confirms the page
- **THEN** the driver removes the token and does not store the entered one

### Requirement: The developer token is checked before it is stored
Before the driver stores a developer token, it SHALL read the storefront `us` with it. A token
that fails the character check (see `apple-music`) SHALL show the page again with the text of
its scenario below. For status 401 or 403, the page SHALL show again with the text `Apple Music
did not accept the developer token.` For a network error, the time limit or another status, the
page SHALL show again with `Apple Music could not be reached.`

#### Scenario: A token with characters that are not allowed
- **WHEN** the user enters a token with a character that is not allowed
- **THEN** the page shows again with `The token has characters that are not allowed.`, and no
  token is stored

#### Scenario: A token that is too long
- **WHEN** the user enters a token with more than 4096 characters, each one allowed
- **THEN** the page shows again with `The token is too long (4096 characters at most).`, and no
  token is stored

#### Scenario: A token that Apple refuses
- **WHEN** the user enters a token that Apple answers with status 401
- **THEN** the page shows again with `Apple Music did not accept the developer token.`, and no
  token is stored

### Requirement: The sign-in page of the setup
`Sign in to Apple Music` SHALL show, after the page of `A sign-in can be removed` when there is
one, the page `Sign in to Apple Music` with the text
`Open <address> on a computer or a phone in the same network, and sign in with the Apple ID of the Apple TV.`
while the driver waits for the sign-in. Below the text it SHALL show a QR code of the address,
when the image fits. When the sign-in ends, the driver SHALL store the Music User Token with the
Apple TV and end the setup.

#### Scenario: A sign-in
- **WHEN** the user chooses `Sign in to Apple Music` and signs in on the shown address
- **THEN** the Apple TV has the Music User Token, the setup ends, and the library folders show
  in the media browser

#### Scenario: The QR code of the address
- **WHEN** the sign-in page shows the address
- **THEN** the page also shows a QR code of the same address, and the text stays

#### Scenario: A sign-in is canceled
- **WHEN** the user cancels the setup while the page waits
- **THEN** the sign-in page closes, and the stored token of the Apple TV does not change

### Requirement: A sign-in can be removed
While the chosen Apple TV has a Music User Token, `Sign in to Apple Music` SHALL first show a page
with the text `This Apple TV is signed in to Apple Music.` and the checkbox `Remove the sign-in`.
When the user checks it and confirms the page, the driver SHALL remove the token of that Apple
TV and end the setup; the library folders then no longer show. Without the checkbox, the sign-in
page follows; without a developer token, the setup SHALL end instead, with no change.

#### Scenario: A sign-out
- **WHEN** the Apple TV has a Music User Token, and the user checks `Remove the sign-in` and
  confirms the page
- **THEN** the Apple TV has no Music User Token, and `am:` lists the three chart folders only

#### Scenario: A sign-out without a developer token
- **WHEN** no developer token is stored, the Apple TV has a Music User Token, and the user checks
  `Remove the sign-in` and confirms the page
- **THEN** the Apple TV has no Music User Token, and no sign-in page shows

#### Scenario: No sign-in without a developer token
- **WHEN** no developer token is stored, the Apple TV has a Music User Token, and the user
  confirms the page without the checkbox
- **THEN** the setup ends, no sign-in page shows, and the Apple TV keeps its token

#### Scenario: A new sign-in over an old one
- **WHEN** the Apple TV has a Music User Token, and the user confirms the page without the
  checkbox
- **THEN** the sign-in page shows the address, and a new token replaces the old one

### Requirement: The Music User Token is checked before it is stored
Before the driver stores a Music User Token from the sign-in page, it SHALL read the storefront
of the account with it. The setup SHALL end with `Apple Music did not accept the sign-in.` for
status 403, `Apple Music did not accept the developer token.` for status 401, and `Apple Music
could not be reached.` for a network error, the time limit or another status. Then the stored
token of the Apple TV SHALL not change.

#### Scenario: A token that Apple refuses
- **WHEN** the sign-in page sends a token that Apple answers with status 403
- **THEN** the setup ends with `Apple Music did not accept the sign-in.`, and the Apple TV keeps
  its old token

### Requirement: A sign-in port that cannot be opened
When the driver cannot open the port of the sign-in page, the setup SHALL end with the text `The
sign-in page could not be started on port <port>.`

#### Scenario: The port is in use
- **WHEN** another program uses the sign-in port
- **THEN** the setup ends with `The sign-in page could not be started on port <port>.`
