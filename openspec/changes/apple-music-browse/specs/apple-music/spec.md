# Spec Delta

## Purpose

Lets a user browse, search and play the Apple Music catalog and their own Apple Music library on
the Apple TV from the media browser of the Remote, with a MusicKit developer token and a sign-in
of the user.

## ADDED Requirements

### Requirement: Apple Music needs a developer token
The `Apple Music` folder, the search, and the play of Apple Music albums and playlists SHALL be
offered only while a developer token is stored. Without a token, browse SHALL work as without
Apple Music, a browse of an `am:` id SHALL give code 404 with `Unknown media_id: "<id>"`, and the
driver SHALL make no request to Apple.

#### Scenario: No developer token
- **WHEN** no developer token is stored and the Remote sends `browse_media` without a media id
- **THEN** the answer has the directories `Apps` and `Up Next` only, and the driver sends no
  request to Apple

#### Scenario: A developer token is stored
- **WHEN** a developer token is stored and the Remote sends `browse_media` without a media id
- **THEN** the answer has `Apps`, `Up Next` and `Apple Music`, and the total 3

#### Scenario: An Apple Music id without a developer token
- **WHEN** no developer token is stored and the Remote browses `am:`
- **THEN** it gets code 404 with `Unknown media_id: "am:"`

### Requirement: A song plays without a developer token
`play_media` with the id of a single catalog song SHALL play it also while no developer token is
stored, because it needs no request to Apple.

#### Scenario: A song id without a token
- **WHEN** no developer token is stored and the Remote sends `play_media` with `am:song:1440857781`
- **THEN** the Music app plays that song

### Requirement: The Apple Music folder
The directory `Apple Music` (id `am:`) SHALL list `Top playlists`, `Top albums` and `Top songs`.
While the Apple TV has a Music User Token, it SHALL list before them `Playlists`, `Albums`,
`Artists`, `Songs`, `Recently added` and `Recently played` of the library. Each item SHALL be a
folder that can be browsed and searched. A browse of a library folder or item without a Music
User Token SHALL give 404 with `Unknown media_id: "<id>"`.

#### Scenario: A library shortcut after a restore without a sign-in
- **WHEN** the Apple TV has no Music User Token and the Remote browses `am:lib/albums`
- **THEN** it gets 404 with `Unknown media_id: "am:lib/albums"`

#### Scenario: Without a sign-in
- **WHEN** the Remote browses `am:` and the Apple TV has no Music User Token
- **THEN** it gets the three chart folders and the total 3

#### Scenario: After a sign-in
- **WHEN** the Remote browses `am:` and the Apple TV has an accepted Music User Token
- **THEN** it gets the six library folders first, then the three chart folders, and the
  total 9

### Requirement: Apple Music items
An Apple Music item SHALL have the title of its name, the artist as subtitle when known, the
duration of a song in whole seconds, and an image URL of 480 by 480 pixels when Apple gives
artwork. Albums and playlists SHALL be browsable and playable, artists browsable only, songs
playable only. A song without a catalog id SHALL be left out, in browse, search and the songs of
a play. Other kinds, for example music videos and stations, SHALL be left out in the same way.

#### Scenario: A song that the user uploaded
- **WHEN** a library folder has 10 songs and one of them has no catalog id
- **THEN** the page lists 9 songs

#### Scenario: A music video in a playlist
- **WHEN** a playlist has 5 songs and 1 music video, and the Remote plays it
- **THEN** the queue has the 5 songs

#### Scenario: An album
- **WHEN** the Remote browses an album
- **THEN** it gets the album with its songs, each playable, and the total number of songs

### Requirement: Browse pages of Apple Music
A browse of an Apple Music directory SHALL fill the page and the limit of the request, with
several requests to Apple when Apple gives fewer items for each request, and SHALL give the total
when Apple gives it. An artist SHALL list its albums.

#### Scenario: The second page of the top albums
- **WHEN** the Remote browses `Top albums` with page 2 and limit 50
- **THEN** it gets top albums 51 to 100

#### Scenario: The second page of the library albums
- **WHEN** the Remote browses `Albums` with page 2 and limit 50
- **THEN** it gets albums 51 to 100 of the library, and the total of the library albums

### Requirement: An empty Apple Music list
When Apple answers a list or a search with "not found", for example an empty library or a page
after the last item, the driver SHALL give an empty page; for a list it SHALL have the total of
the items before it. A search after page 1 SHALL give no total, because the number of items on
the earlier pages is not known.

#### Scenario: A new user with an empty library
- **WHEN** the library has no songs and the Remote browses `Songs`
- **THEN** it gets no items and the total 0

### Requirement: Search in Apple Music
`search_media` SHALL search songs, albums, artists and playlists in the catalog. A search that
starts in a library folder, or whose filter has the class `directory`, SHALL search the library
while the Apple TV has a Music User Token, else the catalog. The kinds SHALL be those of the
filter classes other than `directory`, else the kind of the folder, else (also in `am:` and the
recent folders) all four. A query with fewer than 2 characters SHALL give no items and no request.

#### Scenario: A catalog search for albums
- **WHEN** the Remote sends `search_media` with the query `abbey road` and the class `album`
- **THEN** it gets catalog albums only

#### Scenario: A search in the library
- **WHEN** the Apple TV has a Music User Token and the Remote sends `search_media` with the media
  id of the library folder `Songs`
- **THEN** the driver searches the songs of the library

#### Scenario: A library search without a sign-in
- **WHEN** the Apple TV has no Music User Token and the filter has the class `directory`
- **THEN** the driver searches the catalog

#### Scenario: A search from a folder that is not Apple Music
- **WHEN** the Remote sends `search_media` with the media id `root`, `apps` or `up_next`
- **THEN** the driver searches the catalog of Apple Music

#### Scenario: A short query
- **WHEN** the Remote sends `search_media` with the query `a`
- **THEN** it gets no items, and the driver sends no request to Apple

### Requirement: The storefront of the catalog
The catalog SHALL use the storefront of the account of the Music User Token. Without a token, or
while Apple does not give it, the catalog SHALL use the country part of the language of the
Remote. A storefront that is not 2 ASCII letters SHALL be replaced by `us`.

#### Scenario: No sign-in and a Remote in Swiss German
- **WHEN** the Apple TV has no Music User Token and the Remote language is `de_CH`
- **THEN** the catalog requests use the storefront `ch`

#### Scenario: A language without a country
- **WHEN** the Apple TV has no Music User Token and the Remote language is `en`
- **THEN** the catalog requests use the storefront `us`

### Requirement: A Music User Token that Apple does not accept
When Apple answers a library request with status 403, the item `Sign in to Apple Music again`,
which cannot be browsed or played, SHALL take the place of the six library folders in the `Apple
Music` folder, and SHALL be the only item of a library folder, a library item and a library
search. The chart folders and the catalog search SHALL still work.

#### Scenario: An ended token
- **WHEN** the Music User Token has ended and the Remote browses `am:`
- **THEN** it gets `Sign in to Apple Music again` and the three chart folders, and the total 4

#### Scenario: An ended token in a library album
- **WHEN** the Music User Token has ended and the Remote browses a library album
- **THEN** it gets the one item `Sign in to Apple Music again`

### Requirement: A developer token that Apple does not accept
When Apple answers any request with status 401, a browse or a search of Apple Music SHALL be
answered with code 503, and the log SHALL say `Apple Music did not accept the developer token`.

#### Scenario: An ended developer token
- **WHEN** the developer token has ended and the Remote browses `Top albums`
- **THEN** it gets code 503, and the log has `Apple Music did not accept the developer token`

### Requirement: Other Apple Music errors
All requests of one browse or search SHALL end within 8 s. When the time ends, a request fails on
the network, Apple answers another error status, or the answer cannot be read, the browse or
the search SHALL get code 503, and the log a warning with the kind of request and the status. An
item that Apple does not find SHALL give code 404.

#### Scenario: No answer from Apple
- **WHEN** Apple does not answer a browse request within 8 s
- **THEN** the Remote gets code 503

### Requirement: Apple Music work of a device is bounded
Each Apple TV SHALL run at most 4 Apple Music browses and searches at a time. One more SHALL get
code 503 with `Apple Music is busy`.

#### Scenario: A fifth browse
- **WHEN** 4 Apple Music browses of one Apple TV wait for Apple and the Remote sends a fifth
- **THEN** the fifth gets code 503 with `Apple Music is busy`

### Requirement: Play an Apple Music item
`play_media` with an Apple Music song, album or playlist SHALL replace the queue of the Music
app on the Apple TV with its songs and start playback. It SHALL NOT change the app on the
screen. A song of an album or a playlist SHALL start at that song, with the songs before it in
the queue. The queue SHALL have at most 500 songs.

#### Scenario: A song of an album
- **WHEN** the Remote sends `play_media` with the third song of an album of 12 songs
- **THEN** the Music app plays song 3, `Previous` goes to song 2, and the screen keeps its app

#### Scenario: A single song
- **WHEN** the Remote sends `play_media` with a song from a search
- **THEN** the Music app plays that song

### Requirement: A play waits in the command order
`play_media` with an Apple Music id SHALL run in the order of the other commands of the Apple TV,
and SHALL wait for a connect as they do. Reading the songs of an album or a playlist SHALL take at
most 8 s; when the time ends, the driver SHALL play the songs it has read, or give `Service
unavailable: Apple Music could not be reached` when it has none. An Apple error SHALL NOT count
as a command timeout of the Apple TV (see `device-connection`).

#### Scenario: Slow Apple reads do not reconnect
- **WHEN** three plays in 60 s end their song read after 8 s
- **THEN** the driver keeps the connection to the Apple TV

#### Scenario: Play, then pause
- **WHEN** the Remote sends `play_media` with an album and then `pause`
- **THEN** the Apple TV gets the play of the album first and then the pause

#### Scenario: A slow play
- **WHEN** the play of an album takes 11 s and a `pause` came right after it
- **THEN** the pause is dropped as a command that waited too long (see `command-execution`)

### Requirement: A start song after the first 500 songs
A song of an album or a playlist SHALL be named by its catalog id, also in a library album or
playlist. When the start song of a play is not in the first 500 songs that were read, the driver
SHALL play that song alone.

#### Scenario: Song 600 of a playlist
- **WHEN** the Remote sends `play_media` with song 600 of a playlist
- **THEN** the Music app plays that song alone

### Requirement: Apple Music items that cannot be played
`play_media` with an artist SHALL give `Not supported: An artist cannot be played`. An album or
a playlist without songs that have a catalog id SHALL give `Not found: No song can be played`.
An Apple TV without an MRP connection SHALL give `Service unavailable: MRP not connected`, with
no request to Apple. The
errors come after the answer and are logged as other command errors (see `command-execution`).

#### Scenario: Play an artist
- **WHEN** the Remote sends `play_media` with an artist id
- **THEN** the log has `play_media not run: Not supported: An artist cannot be played` at info,
  and the Apple TV does not change

### Requirement: Errors while the songs of a play are read
A play of an album or a playlist SHALL give `Service unavailable: Apple Music needs a developer
token` while no developer token is stored, and of a library item `Service unavailable: Apple
Music needs a sign-in` without a Music User Token. A 404 on any page of its songs SHALL end the
list. Another failed song request SHALL give one of the `Service unavailable` texts of the
scenario `Texts of a failed song read`, and nothing plays.

#### Scenario: An album without a developer token
- **WHEN** no developer token is stored and the Remote sends `play_media` with an album id
- **THEN** the log warns `play_media failed: Service unavailable: Apple Music needs a developer
  token`, and the Apple TV does not change

#### Scenario: A playlist that Apple does not find
- **WHEN** Apple answers the first song request of a playlist with status 404
- **THEN** the log has `play_media not run: Not found: No song can be played`

#### Scenario: Apple refuses the song read
- **WHEN** Apple answers the song request of a playlist with status 401
- **THEN** the log warns `play_media failed: Service unavailable: Apple Music answered 401`, and
  the Apple TV does not change

#### Scenario: Texts of a failed song read
- **WHEN** a song request of a playlist gets another status than 404, no answer, an answer that
  cannot be read, or an answer that is too large
- **THEN** the log warns `play_media failed:` with `Service unavailable: Apple Music answered
  <status>`, `Service unavailable: Apple Music could not be reached`, `Service unavailable: The
  answer of Apple Music cannot be read` or `Service unavailable: The answer of Apple Music is too
  large`, and the Apple TV does not change

### Requirement: The queue that the Apple TV refuses
When the Apple TV does not run the queue, the play SHALL give `Not supported: The app did not run
the command`, with handler status 104 `Not supported: The Apple TV did not play the songs. Does
its user have Apple Music?`, and for another refusal `Not supported: The Apple TV refused the
command: <error>` (see `command-execution`). The Music app can then have no queue and stop; the
driver SHALL NOT try to bring the old queue back.

#### Scenario: A song id that Apple does not know
- **WHEN** the Remote sends `play_media` with `am:song:1`
- **THEN** the log has `play_media not run: Not supported: The app did not run the command`, and
  the Music app stops

#### Scenario: An Apple TV user without Apple Music
- **WHEN** the Apple TV answers the queue of a play with handler status 104
- **THEN** the log has `play_media not run: Not supported: The Apple TV did not play the songs.
  Does its user have Apple Music?`

### Requirement: Apple Music media ids
Apple Music media ids SHALL start with `am:` and SHALL be at most 255 characters. A media id with
`am:` that the driver cannot read SHALL give code 404 with `Unknown media_id: "<id>"` to browse,
and the error `Not found: Unknown media_id: "<id>"` to `play_media`. A folder id SHALL give the
same error to `play_media`. A song id SHALL be a catalog id of digits only.

#### Scenario: A broken id
- **WHEN** the Remote sends `browse_media` with `am:album`
- **THEN** it gets code 404 with `Unknown media_id: "am:album"`

### Requirement: The developer token is kept outside the backup
The developer token SHALL be stored in the file `apple_music.json` in the config folder, not in
`config.json`. A file that cannot be read, or whose token fails the check, SHALL give no token,
with a warning that names the file.

#### Scenario: A token is stored
- **WHEN** the setup stores a developer token
- **THEN** `apple_music.json` has the token, and `config.json` does not

### Requirement: Tokens have only visible ASCII characters
A developer token and a Music User Token SHALL have 1 to 4096 characters, each a visible ASCII
character other than `"`, `'`, `<`, `>` and `\`. White space at the start or the end, and a
`Bearer ` in any case at the start, SHALL be removed. A token with another character SHALL be
refused.

#### Scenario: A pasted token with a line break at the end
- **WHEN** the user enters a developer token with a line break at the end
- **THEN** the driver stores the token without the line break

### Requirement: The sign-in page
The sign-in page SHALL run only while the setup waits for the sign-in: at most 5 minutes to wait
for a token, and a check with Apple that has started SHALL still end and be answered. Its
address SHALL have a random part that the setup shows. The page SHALL send the Music User Token
back once, and SHALL say whether Apple accepted it. A second token, or a request to another
address, SHALL be refused.

#### Scenario: The sign-in ends
- **WHEN** the user signs in on the page and Apple accepts the token
- **THEN** the driver stores the Music User Token with the Apple TV, the page says that the user
  can close it, and the port closes

#### Scenario: No sign-in in time
- **WHEN** 5 minutes pass without a sign-in
- **THEN** the port closes, and the setup ends with the text `The sign-in to Apple Music did not end in time.`

### Requirement: The token that the sign-in page sends
A token that fails the character check SHALL be answered with an error text, and the wait SHALL
go on. The first token that passes the check SHALL be the one token of the sign-in; a later post
SHALL be refused. The driver SHALL then ask Apple, answer the post with the result, and end the
setup with it (see `setup-flow`).

#### Scenario: A post with a broken token
- **WHEN** the page posts a token with a `<` in it
- **THEN** the post gets an error text, and the page can still send a token

#### Scenario: A second post
- **WHEN** a token passed the character check and the page posts again
- **THEN** the second post is refused, and the first token is checked with Apple

### Requirement: The sign-in page is bounded
The sign-in page SHALL serve at most 4 connections at a time, SHALL close a connection that sends
no complete request within 10 s, and SHALL not keep connections open after an answer.

#### Scenario: A fifth connection
- **WHEN** 4 connections are open to the sign-in page
- **THEN** a fifth connection is closed at once

### Requirement: The address of the sign-in page
The sign-in page SHALL listen on `UC_APPLE_MUSIC_SIGN_IN_INTERFACE`, all IPv4 addresses by
default, also when the driver listens only on 127.0.0.1, and on the port
`UC_APPLE_MUSIC_SIGN_IN_PORT`, 9091 by default. The setup SHALL show the address in
`UC_APPLE_MUSIC_SIGN_IN_URL` when it is set, else the interface when it is one IPv4 address other
than 0.0.0.0, else the IPv4 address of the driver in the network of the Apple TV.

#### Scenario: A driver on the Remote
- **WHEN** the driver listens on 127.0.0.1 and the setup starts a sign-in
- **THEN** the page listens on all IPv4 addresses, and the setup shows the IPv4 address of the
  driver in the network of the Apple TV

#### Scenario: No address is known
- **WHEN** `UC_APPLE_MUSIC_SIGN_IN_URL` is not set and the driver finds no IPv4 address for the
  network of the Apple TV
- **THEN** the setup ends with `The address of the sign-in page is not known. Set UC_APPLE_MUSIC_SIGN_IN_URL.`

#### Scenario: Docker without the host network
- **WHEN** the driver runs with `UC_APPLE_MUSIC_SIGN_IN_URL=http://192.0.2.5:9091`
- **THEN** the setup shows `http://192.0.2.5:9091/<random part>`
