# Architecture

How the driver works. The diagrams show the main paths only. The code is the reference.

File paths in this document are relative to `src/`, unless they start with another folder of the
repository (`resources/`, `locales/`, `tools/`) or name a file in its root (`Cargo.toml`,
`build.rs`). Each top-level section names the file and the main type or function of its rule.
The doc comments there have the details.

Contents:

- [Terms](#terms): the words that this document uses
- [Components](#components): the parts of the driver and who talks to whom
  - [Device actor](#device-actor)
  - [Device manager](#device-manager)
  - [Stop](#stop)
  - [Panics](#panics)
- [Source layout](#source-layout): which file has which part
  - [Build features](#build-features)
  - [Files on disk](#files-on-disk)
- [Setup pages](#setup-pages): how a user adds, pairs and changes an Apple TV
  - [Pages and texts](#pages-and-texts)
  - [Pairing](#pairing)
  - [AirPlay password](#airplay-password)
  - [Marks](#marks)
  - [Device page and options page](#device-page-and-options-page)
  - [Address rule](#address-rule)
  - [Discovery](#discovery)
  - [What a setup stores](#what-a-setup-stores)
  - [Backup and restore](#backup-and-restore)
  - [Apple Music pages](#apple-music-pages)
- [Device connection](#device-connection): when a device connects, reconnects and disconnects
  - [Reconnect](#reconnect)
  - [Two protocols](#two-protocols)
  - [Disconnect and pairing errors](#disconnect-and-pairing-errors)
  - [Own connect loop](#own-connect-loop)
  - [Connection in the library](#connection-in-the-library)
  - [Release gate](#release-gate)
- [Missing protocol](#missing-protocol): what happens while only Companion or only MRP is open
  - [Refused AirPlay password](#refused-airplay-password)
  - [Home-only access](#home-only-access)
- [Entities](#entities): what the Remote gets for one Apple TV
- [Entity command](#entity-command): the path of a command from the Remote to the Apple TV
  - [Answers](#answers)
  - [Queue and command lock](#queue-and-command-lock)
  - [Long runs](#long-runs)
  - [Planned calls](#planned-calls)
  - [Skip while paused](#skip-while-paused)
  - [Press-and-hold](#press-and-hold)
  - [Lost ends](#lost-ends)
  - [Send again](#send-again)
  - [Shuffle and repeat](#shuffle-and-repeat)
- [Siri voice](#siri-voice): the path of a voice session from the Remote to Siri
  - [Start](#start)
  - [Wake](#wake)
  - [Audio](#audio)
  - [End and errors](#end-and-errors)
- [Browse](#browse): what the media browser shows and plays
  - [Apple Music](#apple-music)
- [State changes](#state-changes): the path of a change from the Apple TV to the Remote
  - [Media player features](#media-player-features)
  - [Reads and polls](#reads-and-polls)
  - [Home Screen clear](#home-screen-clear)
  - [Artwork and chapters](#artwork-and-chapters)
  - [Position](#position)
- [Limits](#limits): the size and count limits of the driver

## Terms

- **The library**: `ucr-integration`, which talks to the Remote. The other library, ratv, talks
  to the Apple TV and is always named ratv.
- **Apple TV**, **device**: a device is one configured Apple TV with its entities
  (`DeviceConfig` in `config_store.rs`). "Apple TV" is the box itself, also one that is only
  found on the network.
- **Actor**, **device actor**: the task that owns the connection and the state of one device
  (`AppleTvActor` in `device/actor/mod.rs`). See [Device actor](#device-actor).
- **Device manager**, **manager**: the task that adds, changes and removes the devices
  (`driver/manager.rs`). See [Device manager](#device-manager).
- **Link**: the task that connects one actor to its device in the library (`DeviceLink` in
  `driver/link.rs`). The word has no other meaning in this document. The setup step that sets
  the Apple TV of a device is named "choose", not "link".
- **Companion**, **MRP**: the two protocols of an Apple TV that ratv uses. "A protocol" alone
  is one of these two. See [Two protocols](#two-protocols).
- **MRP join**: an MRP connect that follows a Companion connect that is already in use.
- **Missing protocol**: a protocol that is not open while the status of the device is
  `Connected`. See [Missing protocol](#missing-protocol).
- **`Wanted`**, **wanted**: `Wanted` is a value of the library: a Remote uses an entity of the
  device. "Wanted" in lower case is the `wanted` field of `DeviceEvent::Status`: the actor wants
  a connection. See [Connection in the library](#connection-in-the-library).
- **Device release**: no Remote uses the device anymore, so `Wanted` turns false
  (`Wanted::released`).
- **Release gate**: what the link and the command handlers of a device share, so that only one
  of them tells the actor that a standby ended before it was seen (`ReleaseGate` in
  `driver/release_gate.rs`). See [Release gate](#release-gate).
- **Hold**, **release**: a hold is a held button of the Remote, and the release is its end
  (`PressAndHold` in `entities/remote.rs`). "Release" alone, for a button or a hold, is always
  this button release. A key hold keeps a key down, a repeat hold repeats a command, and a seek
  hold is a fast forward or rewind (`HoldKind`). See [Press-and-hold](#press-and-hold).
- **`hold` value**: the `hold` parameter of a command of the remote entity, a time. It is not a
  hold as above.
- **`CONNECTED_HOLD`**: the longest time for which the link delays `Connected`
  (`driver/link.rs`). The text names it a delay.
- **Command lock**: the lock of a device that lets one command run at a time (`cmd_lock`). See
  [Queue and command lock](#queue-and-command-lock).
- **Long run**: a `send_cmd` or a `send_cmd_sequence` with more than one press or a `hold`
  value. See [Long runs](#long-runs).
- **Lost end**: an end that a hold owes the Apple TV and that may not have arrived: the key up
  of a held key, or the end of a fast forward or rewind. The actor keeps the lost ends in a set
  (in `HoldBook` in `device/actor/holds.rs`). See [Lost ends](#lost-ends).
- **Mark**: a sign in the setup that a device needs a step that only the user can do
  (`LostPairings`, `PasswordMarks` and `AccessMarks` in `driver/lost_pairing.rs`). See
  [Marks](#marks).
- **Position pre-filter**: the part of the link that leaves out a position that gives the
  Remote nothing new (`PositionFilter` in `driver/position.rs`). See [Position](#position).
- **`Snapshot`**, **`Dirty`**: the last known state of one Apple TV, and the flags that say what
  changed in it (`device/state.rs`).
- **Own** page, action or field: one that the driver adds to the setup. The other ones are of
  the library.
- **Remote**, **entity**, **standby**: see [Terms](../README.md#terms) in `README.md`.

## Components

The driver stands between two libraries: `ucr-integration` talks to the Remote, and ratv talks
to the Apple TV
([ADR 0002](adr/0002-the-driver-builds-on-the-uc-rust-integration-library.md),
[ADR 0004](adr/0004-ratv-stays-a-generic-apple-tv-library.md)). Each Apple TV has one actor,
and the other parts talk to it with messages.

```mermaid
flowchart LR
    remote["Remote Two/3<br/>(core)"]
    subgraph driver["uc-intg-appletv"]
        lib["ucr-integration<br/>WebSocket, mDNS, sessions,<br/>entity states, setup and voice runs,<br/>artwork store"]
        cmd["Command handlers<br/>driver/handlers.rs"]
        vh["Voice handler<br/>driver/voice.rs"]
        flow["Setup flow<br/>setup/"]
        mgr["Device manager<br/>driver/manager.rs"]
        lnk["DeviceLink<br/>one per actor<br/>driver/link.rs"]
        store[("config.json, cache_*.json<br/>config_store.rs")]
        dev["AppleTvActor<br/>one per Apple TV<br/>device/actor/"]
        disc["Discovery<br/>device/discovery.rs"]
    end
    ratv["ratv library<br/>Companion + MRP"]
    atv["Apple TV"]

    lib -. "driver found" .-> remote
    remote <-- "WebSocket: requests, responses, events" --> lib
    remote -- "GET /artwork/{name}/normal" --> lib
    lib -- "entity commands, browse" --> cmd
    lib -- "voice sessions" --> vh
    lib -- "setup pages" --> flow
    flow <--> store
    flow -- "start a device without an actor,<br/>stored password entered again" --> mgr
    flow -- "scan" --> disc
    flow -- "pairing" --> ratv
    store -- "device changes" --> mgr
    mgr -- "found values" --> store
    mgr -- "add devices and entities" --> lib
    mgr -- "start" --> lnk
    mgr -- "start, Stop, UpdateConfig,<br/>PasswordStored" --> dev
    dev -- "ConfigChanged, Panicked" --> mgr
    lnk -- "Panicked" --> mgr
    cmd -- "Command, Hold, Browse,<br/>StandbyEnded" --> dev
    vh -- "VoiceStart, VoiceAbort,<br/>audio (queue of the session)" --> dev
    dev -- "DeviceEvent:<br/>Change, Status, MediaPlayer,<br/>PasswordNeeded, AccessDenied" --> lnk
    lnk -- "Connect, Disconnect,<br/>StandbyEnded" --> dev
    lnk -- "updates, connection" --> lib
    dev -- "save cache" --> store
    dev -- "find address" --> disc
    dev -- "images" --> lib
    dev <--> ratv
    ratv <--> atv
```

- `ucr-integration` serves the Integration API: the WebSocket connections, the mDNS announcement,
  the Remote sessions with standby and subscriptions, the last attributes of each entity, the setup
  runs and the voice sessions.
- The device manager (`driver/manager.rs`) owns the list of the devices, see
  [Device manager](#device-manager).
- The link (`driver/link.rs`) connects one actor to its device in the library. It turns the
  `Wanted` value of the library into `Connect`, `Disconnect` and `StandbyEnded`, the status of
  the actor into the connection of the device, the changes of the actor into entity updates, and a
  new media player definition of the actor into a new definition in the library.
  See [Connection in the library](#connection-in-the-library) and [State changes](#state-changes).
  It also sets the marks of the device for the setup flow, see [Marks](#marks).
- The command handlers (`driver/handlers.rs`) parse each command of the library and send it to
  the actor, see [Entity command](#entity-command). The command handlers of a device and its
  link share a release gate, see [Release gate](#release-gate).
  The voice handler (`driver/voice.rs`) relays a voice session to Siri in the actor.
  Both hold the address of the actor of their device (`DeviceAddr`). A device has at most one
  running actor and one link at a time, from when it is added until it is removed. After a
  panic of the link, the old actor can still be stopping. See [Panics](#panics).
- The tasks of the driver run on one thread (Tokio `current_thread` and a `LocalSet`), see
  [Device actor](#device-actor).
- Each actor sends its `DeviceEvent`s on the channel of its link, and its `ConfigChanged` on the
  channel of the manager.
- `config.json` holds the devices, and a cache file per device holds its lists, see
  [Files on disk](#files-on-disk).
- The library writes the log (`ucr_integration::logging`). `main` starts it and names the log
  targets of the driver: the driver itself, ratv and ucr-integration. The log level page of the
  library setup flow sets the level, and the library keeps it in `log_level.json`.
  `UC_LOG_LEVEL` and `RUST_LOG` set the level when the page has not set one. `logging.rs` has
  only helpers that keep texts from the Remote short and on one line.
- The artwork store of the library (`ucr_integration::artwork`) takes the images that have no
  URL: it scales them, keeps them in the folder `artwork` of the data folder (16 MB by
  default) and serves them on the WebSocket port as `GET /artwork/{name}/normal`. Each Remote
  gets the URL with the address that it is connected to. Each device actor has its own scope
  of the store (`device/actor/artwork.rs`). The artwork id of the Apple TV names an image, so
  the same image keeps its URL. The manager removes the images of a removed device
  ([ADR 0015](adr/0015-artwork-bytes-go-to-the-library-store-urls-pass-through.md)).
- App icons (`device/actor/app_icons.rs`): after an app list read, the actor reads the icon of
  each app over Companion, one request at a time, when the list changed or the store lacks an
  icon. The icons are kept images of the artwork store (folder `artwork/kept`, at most 10 MB,
  apart from the 16 MB), named by bundle id. An item without an image shows the icon of its
  app (`Snapshot::image`). The icon is never an image of the item
  ([ADR 0031](adr/0031-an-item-without-an-image-shows-the-icon-of-its-app.md)).
- Apple Music (`apple_music/`): with a developer token, the media browser lists the Apple Music
  catalog, and after a sign-in the library of the user, with HTTPS requests to the Apple Music
  API. The actor of each device runs them. A play replaces the queue of the Music app through
  MRP. See [Apple Music](#apple-music).
- `tools/remote-sim` runs the driver against a simulated Remote for tests.

### Device actor

Each Apple TV is one actor: a Tokio task on the one thread of the driver. It owns the connection
and the state of its device. Other parts talk to it only with messages
([ADR 0003](adr/0003-each-apple-tv-is-one-actor-task-on-one-thread.md)).

- The actor loop is `AppleTvActor::run` in `device/actor/mod.rs`. The context of the actor, with
  its futures, timers and streams, is in `device/actor/ctx.rs`.
- The actor handles one message, or the callback of one ended future or timer or of one stream
  item, at a time.
- The scheduling follows actix 0.13: up to 256 queued messages, then one pass over its futures
  and streams, which runs the callbacks of the ended futures and of each ready stream item. The
  table in `ctx.rs` lists the rules and where they differ from actix. A canceled timer never
  runs its callback.
- The manager, the link and the handlers send to the actor with `DeviceAddr`.

### Device manager

The device manager (`driver/manager.rs`) is a local task. It keeps the library and the actors
in step with the `DeviceStore` (`config.json`): the setup flow writes the devices to the store,
and the manager adds, changes or removes them
([ADR 0009](adr/0009-setup-runs-on-the-library-device-setup-flow.md)).

- At the start, the manager adds each stored device, with the lists of its cache file. A device
  that a setup adds later starts with empty lists. Each added device gets one entity of each
  kind (`EntityKind`) in the library, a new actor and a link.
- A changed device keeps its actor, if it has one (see [Panics](#panics)), and its lists, and
  gets the new configuration (`UpdateConfig`). A changed device without an actor starts again
  with the new configuration.
- While a connection is wanted, the actor connects again when the pairing id, the credentials,
  the address, the device ids or the play/pause option changed (`update_config` in
  `device/actor/mod.rs`). After a pairing error, the play/pause option alone starts no connect:
  the option does not make a pairing valid. Another AirPlay password alone does not close the
  connection, see [Refused AirPlay password](#refused-airplay-password).
- A removed device and its entities are removed from the library first. Then its actor, if it
  has one, stops and deletes its cache file. The manager removes the marks and the images of
  the device. Entities that stay keep their state and their subscriptions.
- The manager saves the values that an actor finds on the network (`ConfigChanged`): name, ids
  and address. It waits for the write, so the store has them before it reads the next change.
  It stores a value only where the stored device still has the value from before, so a setup
  change stays. A setup write that has the stored values from before keeps the found values in
  memory, for example after a failed write.
- A setup keeps the values that an actor found and stored while the setup ran, see
  [What a setup stores](#what-a-setup-stores). A restore undoes them until the device finds
  them again.
- With a manual address, the store keeps the entered address. An address that the actor finds
  for such a device stays only in memory, until a setup changes the address or the manual
  address setting, or until the driver stops. A setup write that changes neither keeps the
  found address in memory, so the actor does not connect again. A setup that ends the manual
  address and keeps the address stores the found address.
- When the device gets a new name, the manager gives it to all entities but the media player.
  The actor gives it to the media player, see [State changes](#state-changes).

### Stop

The stop must end what a held button left running on the Apple TV. Without the steps below, the
runtime would drop the actors without their stop.

At Ctrl-C (SIGINT) or, on Unix, SIGTERM, the library closes each Remote connection with the
WebSocket close code 1001, ends the mDNS announcement and waits up to 5 s for the connections. On
Unix, the driver catches the signals from its start on (`ShutdownSignal`); elsewhere Ctrl-C is
caught once the driver waits for it. A signal that is caught while the driver starts stops it when
the start is done. After the library has released the held buttons and closed the
connections, the device manager sends `Stop` to each device actor and waits up to 1 s for them
(`STOP_WAIT` in `driver/manager.rs`): each actor ends what a held button left running on the
Apple TV, see [Press-and-hold](#press-and-hold). Then the queued caches are written. A second
Ctrl-C or SIGTERM during the stop ends the driver at once.

### Panics

A panic restarts only its device, so the other devices go on
([ADR 0008](adr/0008-a-panic-restarts-only-its-device.md)).

The library catches a panic of a command, setup, browse, search or voice handler. A panic of the
actor or the link of a device restarts the device, at most 3 times in 10 minutes; then the
device stays unreachable, without an actor, until a setup of the device finishes or the driver
restarts. A setup that pairs the device, pairs it again, saves its options or runs its Apple
Music sign-in asks the device manager to start it (`ManagerHost::start_again` in
`driver/host.rs`), so it also starts when the setup stores the same values. A restore of a
backup that differs from the configured devices asks for each device of the backup, so a device
that the backup does not change starts too. The request and the store change of one setup can
reach the manager in either order: the first one starts the device, the second one finds an
actor, and a changed configuration then goes to that actor. A device with an actor ignores the
request. A panic of the device manager or of the cache file writer stops the driver, and the
Remote starts it again. The details are in the module docs of `panics.rs`.

## Source layout

Use this table to find the code of a part of the driver.

| Module                    | What it owns                                                         |
|---------------------------|----------------------------------------------------------------------|
| `main.rs`                 | The start and the stop of the driver                                 |
| `startup.rs`              | The version and the release date of the build, from `build.rs`       |
| `configuration.rs`        | `Settings` from the environment, the driver metadata, the builder    |
| `config_store.rs`         | `DeviceConfig`, `config.json` and the cache files (`FileStore`)      |
| `errors.rs`               | `ServiceError`, from ratv errors and to the library `CommandError`   |
| `logging.rs`              | Helpers that keep texts from the Remote short and on one line        |
| `panics.rs`               | What follows a panic in a task of the driver                         |
| `util/`                   | A name compare that does not allocate; allocation counts for tests   |
| `setup/`                  | The Apple TV steps of the setup flow, and its own pages              |
| `setup/music.rs`          | The Apple Music actions of the setup menu and their pages            |
| `driver/manager.rs`       | The device manager                                                   |
| `driver/link.rs`          | The link of one device actor to its device in the library            |
| `driver/release_gate.rs`  | Who tells the actor that a standby ended before it was seen          |
| `driver/handlers.rs`      | The command handlers and the media browser of the entities           |
| `driver/voice.rs`         | The voice handler                                                    |
| `driver/position.rs`      | The position pre-filter of the media player                          |
| `driver/host.rs`          | The requests of the setup flow to the device manager (`ManagerHost`) |
| `driver/lost_pairing.rs`  | The marks of the devices that need a step of the user                |
| `device/mod.rs`           | `DeviceMsg`, `DeviceAddr`, `DeviceStatus`, `DeviceEvent`             |
| `device/actor/`           | `AppleTvActor`, see below                                            |
| `device/state.rs`         | `Snapshot`, the last known state of one Apple TV, and `Dirty`        |
| `device/commands.rs`      | `Planner` and `Call`: entity actions as Apple TV calls               |
| `device/browse.rs`        | Media browsing: the apps and the Up Next queue                       |
| `apple_music/`            | Apple Music: the API client, browse, search and play, ids, tokens    |
| `apple_music/qr.rs`       | The QR code of the sign-in address as a PNG image                    |
| `apple_music/sign_in.rs`  | The sign-in page of Apple Music on its own port                      |
| `device/discovery.rs`     | The search for Apple TVs and AirPlay outputs on the network          |
| `entities/`               | The entities: ids, definitions, attributes and command mapping       |
| `test_support.rs`         | Tests only: the wait helpers (`WAIT_LIMIT`) and `TestDriver`         |
| `wait_limit_tests.rs`     | Tests only: checks that the waits of the tests use `WAIT_LIMIT`      |

The files of `device/actor/`:

| File           | What it owns                                                              |
|----------------|---------------------------------------------------------------------------|
| `mod.rs`       | The actor loop (`AppleTvActor::run`), the messages and the configuration   |
| `ctx.rs`       | The context of the actor: its futures, timers and streams                  |
| `connect.rs`   | Connect, loss, reconnect and the tries of a missing protocol               |
| `reconnect.rs` | The reconnect policy (`Reconnect`), without IO                             |
| `run.rs`       | The command queue, the run of a command, holds and lost ends               |
| `holds.rs`     | The state of the holds (`HoldBook`), without IO                            |
| `playing.rs`   | Power, now playing, Home Screen, volume, chapters and polls                |
| `artwork.rs`   | The image of the current item                                              |
| `app_icons.rs` | The icons of the installed apps                                            |
| `siri.rs`      | Siri voice sessions                                                        |
| `music.rs`     | The Apple Music browses, searches and play tokens, and the sign-in state   |

### Build features

- `mdns` (default) turns on the mDNS announcement of the library (`ucr-integration/mdns`). The
  Remote needs it to find a driver that runs on another computer.
- `sensitive-logs` turns on `ratv/sensitive-logs`: trace logs with the full Apple TV messages,
  and debug logs with the fields of MRP messages during Siri. They can hold text input and
  account names. It is only for tests and never part of a release.
- `Cargo.toml` turns on the feature `opus` of ratv. It uses `ucr-integration` without its
  default features, with `artwork` and `logging`.
- Apple Music has no feature. Its HTTPS client is `reqwest` with `rustls-no-provider`
  (`apple_music::api::client`). It trusts only the root certificates of `webpki-roots`, which
  are built into the binary, so it needs no certificate files (the Docker image has none). When
  the client cannot be built, the driver logs an error and runs without Apple Music.
- `main` installs the `ring` crypto provider of rustls before the library starts
  (`apple_music::install_crypto_provider`), so a library feature that needs a provider finds it.
  rustls marks this provider as deprecated since 0.23.48, because it has no post-quantum key
  exchange. Which provider to use is open.

### Files on disk

- `config.json` is in the config folder: `UC_CONFIG_HOME`, or the working directory when the
  variable is not set or empty. It holds the devices, their pairing keys, their AirPlay
  passwords and their Music User Tokens.
- The cache files are in the data folder: `UC_DATA_HOME`, or the config folder when the variable
  is not set or empty (`Settings` in `configuration.rs`). A `cache_<device>.json` file per device
  holds the app list and the audio outputs.
- At the start, cache files in the config folder move to the data folder
  (`config_store::move_caches`). A file that the data folder already has stays where it is.
- A `config.json` that cannot be read, or that has a device that the driver refuses, is moved
  aside to `config.json.bad-<UTC time>` (`open_devices` in `config_store.rs`). So the next save
  does not overwrite it. The device list then starts empty. Only the newest 3 moved files are
  kept (`BAD_KEEP`).
- The AirPlay password is the optional field `airplay_password` of a device
  (`DeviceConfig::airplay_password`, type `AirplayPassword`): a text of 1 to 255 characters,
  stored unchanged as plain text
  ([ADR 0036](adr/0036-the-airplay-password-is-stored-with-the-device.md)). A device without a
  password has no such field. The `Debug` text of `AirplayPassword` is `***`, so a log of a
  device config does not show the password.
- The Music User Token of the Apple Music sign-in is the optional field `apple_music_user_token`
  of a device (`DeviceConfig::apple_music_user_token`, type `MusicUserToken`). A device without
  a sign-in has no such field. A value that fails the check of the tokens is dropped, and the
  warning names the field, not the value. The `Debug` text of the type is `***`.
- `apple_music.json` in the config folder holds the Apple Music developer token
  (`apple_music/token.rs`), as `{"developer_token": "<token>"}`. It is not part of the backup
  ([ADR 0027](adr/0027-how-the-musickit-developer-token-reaches-the-driver.md), proposed). The
  driver reads it at the start, and the setup writes or deletes it. A file that cannot be read,
  or whose token fails the check, gives no token and a warning that names the file.
- Both tokens have 1 to 4096 visible ASCII characters, without `"`, `'`, `<`, `>` and `\`, after
  the white space at both ends and a `Bearer ` in any case at the start are removed. So a token
  is safe in a header value and in the sign-in page.
- The library writes each file (`ConfigStore`). `FileStore` in `config_store.rs` writes the cache
  files on one task, so the actors do not wait for the disk.

## Setup pages

The setup adds, pairs and changes the Apple TVs. It runs on `DeviceSetupFlow` of the library, so
the driver has only the Apple TV steps
([ADR 0009](adr/0009-setup-runs-on-the-library-device-setup-flow.md)).

`AppleTvSetup` in `setup/mod.rs` gives the flow the Apple TV steps: the search, the pairing with
the PIN page or the AirPlay password page, the page with the device options,
and the own actions of the menu. The library shows the common pages: the advanced setup page,
the address page, the `No device found` and `No new device found` pages, the choice of the found
Apple TV, the menu, the choice of a configured device, and the backup, restore and log level
pages. It removes a device, and it stores the devices in the `DeviceStore`. The Remote shows the
intro page, from `resources/driver.json`.

The normal setup searches the network and has no address field. The checkbox _Advanced setup_
(`uc.expert`) on the intro page chooses the advanced setup: in a first setup, a reset or an add, a
page to search, to enter the IP address, or to restore a backup (restore not for add); in the
menu, backup, restore, the log level (`log_level`, a library page) and the own actions `pair`
and `apple_music_token`. The own action `apple_music_sign_in` is also in the normal menu. See
[Apple Music pages](#apple-music-pages).
The device page and the options page show the IP address and the play/pause option only in the
advanced setup.

```mermaid
stateDiagram-v2
    state "Setup ends: Ok or error" as Done

    [*] --> Scan: first setup
    [*] --> Advanced: first setup, advanced
    [*] --> Menu: reconfigure

    Advanced --> Scan: search
    Advanced --> Address: address
    Advanced --> Restore: restore
    Menu --> Scan: add, reset
    Menu --> Advanced: add, reset (advanced)
    Menu --> Options: configure_device
    Menu --> Pin: pair (advanced)
    Menu --> Done: pair (advanced) not found, failed or timed out
    Menu --> LogLevel: log_level (advanced)
    Menu --> Backup: backup (advanced)
    Menu --> Restore: restore (advanced)
    Menu --> Remove: remove
    Menu --> MusicToken: apple_music_token (advanced)
    Menu --> SignIn: apple_music_sign_in

    Scan --> NotFound: none found, or only configured ones (add)
    NotFound --> Scan: next
    Scan --> Choice: Apple TVs found
    Scan --> Done: scan failed
    Address --> Address: empty or invalid address, none found, or only configured ones (add)
    Address --> Pin: one Apple TV at the address
    Address --> Done: pairing failed or timed out
    Address --> Choice: Apple TVs found
    Address --> Done: scan failed
    Choice --> Pin: pairing started
    Choice --> Done: pairing failed or timed out
    Pin --> Pin: wrong PIN, new pairing (at most 2 times)
    Pin --> Device: PIN checked
    Device --> Done: stored
    Pin --> Done: pair, stored
    Pin --> Done: third wrong PIN, pairing failed or timed out
    Options --> Done: stored
    LogLevel --> Done: saved
    Restore --> Done: stored
    Backup --> Done
    Remove --> Done: removed
    MusicToken --> MusicToken: token not usable or refused, or Apple not reached
    MusicToken --> Done: stored, kept or removed
    SignIn --> Done: signed in, sign-in removed, failed or timed out
    Done --> [*]
```

For an Apple TV that announces `Require Password`, the page `AirPlay password` takes the place of
`Pin` in the diagram, with the same transitions.

### Pages and texts

- The intro page is in `resources/driver.json`, with the checkbox `uc.expert`. Its label is in
  English, like the rest of the page. The ids of the library fields start with `uc.`; the ids of
  the own fields (`info` on the intro page, the PIN page and `Configure <name>`, `pin`,
  `airplay_password`, `device`, `address`, `global_volume`, `play_pause_key`, and on the Apple
  Music pages `info`, `stored`, `developer_token`, `remove_token` and `remove_sign_in`) do not.
- `locales/en_US.json` gives own English texts for some library pages, with the keys of the
  library. Other languages keep the library texts.
- The library runs one setup at a time, and aborts the setup when its Remote sends
  `abort_driver_setup` or disconnects, and when the setup takes longer than `UC_SETUP_TIMEOUT`
  (no limit by default, `0` turns it off). An abort drops a running scan or pairing. Nothing is
  stored before the last page.

### Pairing

A pairing gives the driver the keys that each later connect needs. The Apple TV shows a PIN, and
the user enters it on the Remote.

- While pairing starts, the page `Connecting to <name>` is shown. A start that takes longer than
  `Network::pair_time_limit` (30 s) ends the setup with a timeout error.
- The PIN page is shown only when pairing could start. After a wrong PIN, the Apple TV shows a new
  PIN for the next pairing. So a wrong PIN starts a new pairing and shows the PIN page again with an
  error. Right after a wrong PIN, the Apple TV refuses a new pairing for a short time: the driver
  tries the start again each second, for up to 10 s. Only an error for which
  `ratv::Error::is_transient` is true is tried again, and never at the first start of a setup. The
  30 s limit covers all tries. The third wrong PIN, or another pairing error or timeout, ends the
  setup with an error. The driver refuses an empty PIN or one with a non-digit and shows the page
  again.
- The PIN page has a text line that says what to do when the Apple TV shows no PIN. It is for an
  Apple TV with `Require Password` on that does not announce it yet.
- The own action `pair` first searches for the configured device (`Network::find`) and shows
  the page `Searching for Apple TV devices` during the search. If it is not found, the setup
  ends with an error.
- A pairing does not start with a found Apple TV whose search value says that `Allow Access` is
  `Only People Sharing This Home` (`Found::home_only`, from `Device::pairing_disabled` of ratv):
  `pair_with` ends the setup with `AUTHORIZATION_ERROR` and a text that names the setting,
  before the page `Connecting to <name>`. A value that is not known counts as off. A pairing
  start that the Apple TV refuses for the setting (`ratv::Error::is_access_denied`) ends with
  the same kind and text, and is not tried again
  ([ADR 0037](adr/0037-home-only-access-is-not-an-error-state.md)).

### AirPlay password

An Apple TV with `Require Password` on in its AirPlay settings shows no PIN: its pairing ends
with the AirPlay password in place of the PIN. The driver connects with no user present, so it
stores the password with the device
([ADR 0036](adr/0036-the-airplay-password-is-stored-with-the-device.md)).

- The Apple TV announces the setting in mDNS. ratv reads it, and `Found::password_required`
  holds it; a value that ratv cannot read counts as not required. When it is set, a pairing
  shows the page `AirPlay password` in place of the PIN page, with the password field
  `airplay_password`, also for `pair` and for a configured device with a stored password. A
  stored password is never used for a pairing: it can be an old one.
- The password is used as entered and is not trimmed. An empty password, and one of more than
  255 characters, shows the page again with an error. Nothing is sent for them, and the pairing
  stays as it is. The driver sends no pattern and no value for the field.
- `Network::finish_with_password` ends the pairing with the password. A pairing that ends shows
  that the Apple TV accepted the password, so the setup makes no other connect to check it. The
  password is stored with the device. A pairing with the PIN page keeps the stored password of a
  configured device.
- A password that the Apple TV does not accept follows the rules of a wrong PIN: a new pairing
  starts, and the password page shows again with an error. The third one ends the setup with
  that error, and nothing is stored. So one setup sends at most 3 wrong passwords.
- The options page can also take the password, see
  [Device page and options page](#device-page-and-options-page).

### Marks

A mark tells the user in the setup that a device needs a step that only the user can do. The
marks are three sets of device keys in `driver/lost_pairing.rs`. The link of the device sets and
clears them, and `AppleTvSetup::attention` reads them without a wait.

| Set             | Shown as                               | Set by the link from              |
|-----------------|----------------------------------------|-----------------------------------|
| `LostPairings`  | `Pair again`                           | the status `AuthError`, see below |
| `PasswordMarks` | `AirPlay password needed`              | `DeviceEvent::PasswordNeeded`     |
| `AccessMarks`   | `Change Allow Access on the Apple TV`  | `DeviceEvent::AccessDenied`       |

- The choice of a configured device shows a marked device as `! <name> (<key>): ` and the text
  of the mark. An own action (`configure_device`, `pair`) has the first marked device selected.
  With one device, the library shows no choice, so the mark is seen only for `remove`.
- A device with more than one mark shows one: `attention` returns `Pair again` first and
  `Change Allow Access on the Apple TV` last.
- The manager removes the three marks of a device when the device is removed and after a panic
  of the device.
- `Pair again`: the link sets it while the status of the actor is `AuthError` because the device
  rejected the credentials (`ratv::Error::is_auth`). `AuthError` because another device answers
  at the address (`is_other_device`) is not marked: pairing again may not fix it. A device that
  cannot be reached is not marked. A device is marked only after a connect failed this way
  since the driver started.
- `AirPlay password needed`: it is set when, in the last MRP connect of the device, the Apple
  TV asked for a password that the driver did not have, did not accept the stored one, or had
  locked its password check. The mark ends when MRP connects, when a setup stores an AirPlay
  password for the device (also the stored one, entered again), and when a setup or a restore
  stores another AirPlay password, pairing, address or ids. A disconnect keeps it. See
  [Refused AirPlay password](#refused-airplay-password).
- `Change Allow Access on the Apple TV`: it is set when the Apple TV refused an MRP connect of
  the device because of its `Allow Access` setting. See [Home-only access](#home-only-access).

### Device page and options page

These two pages hold the options of a device. A field that a page does not show keeps its
value.

- The device page (`device`) follows the PIN or the AirPlay password of a new device. It has the
  `global_volume` option, and in the advanced setup the address and the play/pause option
  (`play_pause_key`). The address follows the [address rule](#address-rule).
- `configure_device` searches the network and shows the options page (`Configure <name>`): an
  Apple TV on the network to use for the device (its ids), the `global_volume` option, and in
  the advanced setup an optional IP address and the play/pause option.
  The list hides the Apple TVs of other configured devices. When the device itself is not
  found, the list ends with a selected item that keeps the ids. When the search finds no Apple TV
  other than those of other configured devices, the page has no list; the other options are saved
  in each case. The Apple TV of the device itself keeps the stored ids; another Apple TV gives its
  ids. The address follows the address rule.
- The options page has the password field `airplay_password`, labeled `AirPlay password`, in
  three cases: the Apple TV of the device was found and announces `Require Password`, the device
  has the mark `AirPlay password needed`, or the device has a stored password. While the device
  is marked, the page shows a note above the field that the Apple TV asks for a password,
  because a setup with one device shows no choice of the device. An empty field is always
  accepted and keeps the stored password; a device without one stays without one. So a user
  without the password can still change the other options. A password of more than 255
  characters shows the page again. The setup makes no connect to check the password.
- While the device has the mark `Change Allow Access on the Apple TV` and not the mark
  `AirPlay password needed`, the options page shows a note as its first field. It names the
  `Allow Access` setting and what the device lacks without it: media info, volume and outputs.
- A password of the options page reaches the actor in one of two ways. Another password than the
  stored one is a store change, and the actor gets it with `UpdateConfig`. The stored password,
  entered again, changes nothing in the store, and an equal configuration is not sent to the
  actor. So the setup then calls `ManagerHost::password_stored` (`HostRequest::PasswordStored`
  in `driver/host.rs`), and the manager sends `DeviceMsg::PasswordStored` to the actor of the
  device. A device without an actor gets none: a new actor tries the password at its first
  connect. The setup sends this request only for an equal password that is not empty. With a
  request for another password too, the request and the store change could reach the actor in
  either order, and one password more would be sent. What the actor does with a stored password
  is in [Refused AirPlay password](#refused-airplay-password).

### Address rule

One rule (`device_address`) decides the address of a device for every setup path. It keeps an
address that the user entered and follows the Apple TV otherwise.

- An entered address in a shown field is the manual address.
- Otherwise the address stays while the own Apple TV of the device still has it, or while the
  search did not find its Apple TV; else the device takes the address of the found Apple TV, its
  own or a newly chosen one, if it has one.
- An empty field ends the manual address; without the field, the manual address stays only when
  the address stays. With an empty or hidden field, a change to another Apple TV always ends the
  entered address.
- The address page is the field of a pairing: only the found Apple TV that has the typed address
  and stores it gets it as the entered address.

What the manager does with an address that the actor finds later is in
[Device manager](#device-manager).

### Discovery

The setup finds the Apple TVs with mDNS (`discovery::scan_apple_tvs`).

- The search is a multicast mDNS scan of 3 s. With an IP address,
  that host is asked first (`ask_host`; an IPv6 host is asked from an IPv6 socket). If it does
  not answer, the multicast scan keeps only the devices with that address. Adding a device lists
  only the Apple TVs that are not configured. A first setup and `reset` list all.
- A failed search ends the setup with the kind of its error (`discovery_failed`): `TIMEOUT`,
  `CONNECTION_REFUSED` or `OTHER`. `configure_device` shows its page without the list instead.
- The name and the model of a found Apple TV lose the characters that break a log line, and
  each is cut to 255 characters (`clean_text`), so that the device passes the check of a stored
  device. A name that is then empty becomes the model, or `Apple TV` when the model is empty
  too (`found_name`). The running driver cleans the name it finds at a connect in the same way,
  and keeps the stored name when the found one is empty. Identifiers are never changed: an Apple
  TV whose main identifier is empty or fails the check is left out, and such a further identifier
  is not stored (`usable_id`).

### What a setup stores

A setup must not undo what the running driver found, and must not change the entity ids of a
device that the user sets up again.

- `DeviceSetup::merge` keeps what an actor found and stored while a setup ran, where the setup
  did not change it, when the library stores a device in place of the stored device with its id.
  A restore does not merge. The rules are in the doc of `merged` in `setup/mod.rs`.
- A first setup and `reset` replace all devices, but only when an Apple TV is paired. They keep
  the key, name and options of the configured device that matches the paired Apple TV
  (`matching_config`, `paired_config`). The entity ids then stay the same. The address follows
  the address rule.
- What the manager does after the store changed is in [Device manager](#device-manager).

### Backup and restore

The backup is the device list of `config.json`.

- It holds the pairing keys, the AirPlay passwords and the Music User Tokens, and the note of the
  backup page names all three (`backup.note` in `locales/en_US.json`). The developer token is in
  `apple_music.json`, not in the backup.
- The library checks the pasted list; each device is checked like a device of `config.json`
  (`DeviceConfig::check`). A bad identifier, key or pairing key refuses the list. Another value
  that cannot be used takes its default or is dropped, with a warning in the log. The value
  `siri_mode` of an earlier version is dropped without a warning. Fields that the driver does
  not know are kept. Invalid text shows the page again.
- The text is not logged, only the device name in a warning.

### Apple Music pages

The setup stores the two tokens of Apple Music: the developer token of the driver, and the Music
User Token of each Apple TV (`MusicSetup` in `setup/music.rs`). The pairing has no Apple Music
step; the two menu actions are the only way in.

- The menu has the actions only when the driver has its HTTPS client. `apple_music_token`
  (`Apple Music developer token`) is in the advanced menu. `apple_music_sign_in`
  (`Sign in to Apple Music`) is an action for one device. It applies to each device while a
  developer token is stored, else only to a device with a Music User Token (`action_applies`):
  the library leaves it out of the menu when it applies to no device.
- The token page has the password field `developer_token`, and while a token is stored the label
  `A token is stored.` and the checkbox `Remove the token`. A field that is empty after the trim
  keeps the stored token. The checkbox wins over an entered token. A new token is checked with
  `/v1/storefronts/us` while a page shows. A token that fails the character check, a 401 or 403,
  and any other failure show the token page again with the reason. A failed write of
  `apple_music.json` ends the setup with the store error of the library (`OTHER`).
- A stored or removed developer token goes to each actor at once by a `watch` channel, see
  [Media player features](#media-player-features).
- The sign-in first shows the checkbox `Remove the sign-in` while the device has a token. A
  checked box returns the device without it. Without a developer token that page is the only
  one, and without the checkbox the device is returned as it is. Else the setup opens the
  sign-in page (`apple_music/sign_in.rs`) and shows its address on a wait page
  (`SetupUi::wait_for`), which drops the page when the setup is aborted. The library stores the
  returned device through `merge`.
- The sign-in page runs on its own port. It listens on `UC_APPLE_MUSIC_SIGN_IN_INTERFACE`
  (default `0.0.0.0`, not `UC_INTEGRATION_INTERFACE`) and `UC_APPLE_MUSIC_SIGN_IN_PORT` (default
  9091). The three variables are read at each sign-in. The address has a nonce of 16 random
  bytes in hex.
- Below the address, the wait page shows its QR code (`apple_music/qr.rs`, `qrcodegen` with the
  error correction level medium): a 1-bit grayscale PNG, 6 pixels for each module, a quiet zone
  of 4 modules, zlib with stored deflate blocks, base64 for `Confirmation::image`. A code over
  version 10 (`MAX_VERSION`) gives no image and a debug line without the address, so the image
  stays within the 32768 characters of the library. The image holds the nonce; the driver never
  logs it (the message trace of the library shows it).
- `GET /<nonce>` gives the page, which loads MusicKit JS v3 from Apple with the developer token
  as a JSON string (`<` escaped). `POST /<nonce>/token` takes the Music User Token: at most
  8 KiB (413), the character check (400), one token (409 for a later one). The driver checks
  the token with `/v1/me/storefront` and answers the post with the result. Other paths get 404.
  Each answer has `Cache-Control: no-store` and `Referrer-Policy: no-referrer`.
- Bounds: 4 connections at a time (more are closed at once), 10 s to read a request, no
  keep-alive, 5 minutes to wait for a token (`Limits::DEFAULT`). A check with Apple that has
  started still ends. `UC_SETUP_TIMEOUT` can end the wait earlier.
- The ends of a sign-in and their error kinds:

  | End                                         | Kind                  |
  |---------------------------------------------|-----------------------|
  | Apple answers 403 to the check              | `AUTHORIZATION_ERROR` |
  | Apple answers 401 to the check              | `AUTHORIZATION_ERROR` |
  | Another status, or a network or time error  | `CONNECTION_REFUSED`  |
  | No token in 5 minutes                       | `TIMEOUT`             |
  | The port cannot be opened                   | `OTHER`               |
  | No address of the page is known             | `OTHER`               |
  | The system gives no random bytes            | `OTHER`               |

- A first setup and `reset` keep the Music User Token of the matching device, as they keep its
  key. Values that an actor finds on the network keep the stored token. A new Music User Token
  does not make the actor connect again, so waiting commands stay.

## Device connection

A device connects while a Remote uses it or a command needs it
([ADR 0007](adr/0007-a-device-connects-while-a-remote-uses-it-or-a-command-needs-it.md)). The
state is `DeviceStatus` in `device/mod.rs`, changed by `AppleTvActor` in `device/actor/`.

```mermaid
stateDiagram-v2
    [*] --> Disconnected
    Disconnected --> Connecting: Connect, command, reconnect timer
    Disconnected --> Connecting: new pairing, address, ids or play/pause option while wanted
    Connecting --> Connected: connected
    Connecting --> Connecting: new pairing, address, ids or play/pause option [connect starts again]
    Connecting --> Disconnected: failed, not found [reconnect timer]
    Connecting --> Connecting: failed, not found after a Connect while it ran [unavailable, connect starts again]
    Connecting --> Disconnected: Disconnect
    Connecting --> Connecting: network not ready [retry every 50 ms, up to 3 s]
    Connecting --> AuthError: pairing not valid
    Connected --> Disconnected: Disconnect [waits up to 2 s for a running command]
    Connected --> Connecting: all protocols closed after 30 s or more [connect at once]
    Connected --> Disconnected: all protocols closed sooner [reconnect timer]
    Connected --> Connecting: 3 timeouts in 60 s
    Connected --> Connecting: new pairing, address, ids or play/pause option
    AuthError --> Connecting: Connect, or new pairing, address or ids while wanted
    AuthError --> Disconnected: new pairing, address or ids while not wanted
```

### Reconnect

After a failed connect the actor tries again, fast at first, so that an Apple TV that is back
shows again soon.

- Reconnect timer: the `RetryPolicy` of the library with a longest wait of 5 s
  (`retry_policy` in `device/actor/reconnect.rs`,
  [ADR 0018](adr/0018-the-reconnect-wait-is-at-most-5-s.md)). 0.5 s after the first failed try,
  doubled for each further one, at most 5 s, shortened at random by up to a fifth. The wait
  counts from the start of the connect that failed, or from the end of a connection that was not
  stable, and is at least 50 ms. The count starts again at a `Connect` or a command while the
  device is disconnected or waits for the network. It also starts again at a `Connect` while a
  connect runs or after a pairing error, and at each connect at once (below). The timer runs
  only while the device is wanted. `Reconnect` in `device/actor/reconnect.rs` keeps the
  count, whether a failed connect starts the next one at once, and the 3 s window below, without
  IO, timers or clock reads.
- A `Connect` while a connect runs, for example after the Remote woke: if that connect fails or
  does not find the device, the entities become unavailable and the next connect starts at once
  with a new count. The Remote wants the device now, so it does not wait for the timer. An
  ended 3 s window for a network that is not ready starts again.
- Connect at once: after the loss of a stable connection (up for 30 s or more, the
  `RetryPolicy` limit), after 3 timeouts, and after a new pairing, address, ids or play/pause
  option. The status goes to `Connecting`, so the entities keep their state through this
  connect. Only if it fails do they become unavailable, and the reconnect timer starts. A loss
  of a connection that was up for a shorter time counts as a failed try: the entities become
  unavailable at once.
- While the network is not ready, the actor tries again every 50 ms for up to 3 s.

### Two protocols

An Apple TV has two protocols, Companion and MRP. Companion connects first, so that commands can
run soon, and MRP joins after it
([ADR 0006](adr/0006-companion-connects-first-and-mrp-joins-after.md)).

- `Connected` can have only one protocol open. The actor tries to connect the missing protocol
  again and keeps the status, see [Missing protocol](#missing-protocol).
- With the MRP join, Companion connects first and the status becomes `Connected`. MRP connects
  next. Commands and Siri wait for MRP for at most 0.5 s.
  If MRP connects while Companion connects, both are used at once and there is no join.
- When Companion fails for another reason than a network that is not ready, an MRP connect
  alone runs after it. When Companion takes longer than 0.5 s (its head start,
  `COMPANION_HEAD_START`), an MRP connect alone runs next to it, and a Companion that still
  connects is used. So an Apple TV with only MRP still connects.
- Each MRP connect sends the stored AirPlay password of the device, if it has one
  (`client_options`): the connect of the device, the MRP join and each missing-protocol try. An
  Apple TV with `Require Password` on asks for it at each MRP connect; Companion needs no
  password. A password error of MRP is not a pairing error: the status stays `Connected` with
  Companion, and there is no `AuthError`. See
  [Refused AirPlay password](#refused-airplay-password).

### Disconnect and pairing errors

- After a requested `Disconnect`, the entities keep their state, so they do not show as
  unavailable each time the Remote goes to standby. After a lost connection, they become
  unavailable, unless the connect at once works, see [Reconnect](#reconnect).
- The actor closes a connection by dropping its ratv `AppleTv`. When the last clone is
  dropped (a running request can hold one), ratv closes the connection cleanly in the
  background, in at most 1 s (behavior of ratv), while the tokio runtime runs. At driver exit
  the runtime stops, so open connections close without a clean close.
- `AuthError` stays after a `Disconnect`. There is no reconnect until the next `Connect` or a
  new pairing, address or ids. A command in `AuthError` starts no connect and is refused with an
  error.
- In `AuthError`, the library connection is `Unauthorized` and the entities show as unavailable,
  see the table in [Connection in the library](#connection-in-the-library). The log says why.
  The setup marks a device that rejected the credentials, see [Marks](#marks).

### Own connect loop

The actor has its own connect and reconnect logic and does not use the `Supervisor` of the
library ([ADR 0005](adr/0005-the-actor-keeps-its-own-connect-loop.md)). The `Supervisor` needs a
connect function that is `Send`, connects only while a Remote uses the device, and knows one
connection per device with one delay rule. The actor is not `Send`, also connects for a command
(`connect_for_command`), has two protocols, needs the short retry window for a network that is
not ready, and its link delays `Connected` until the first changes of the device
(`CONNECTED_HOLD`).

### Connection in the library

The link (`driver/link.rs`) sets the connection of the device in the library (`connection`), so
the Remote shows the entities as available or not:

| Actor status                        | Library connection | Entities               |
|-------------------------------------|--------------------|------------------------|
| `Connected`                         | `Connected`        | shown with their state |
| `Connecting`                        | no change          | no change              |
| `Disconnected` after a `Disconnect` | `Disconnected`     | keep their state       |
| `Disconnected` while wanted         | `Unreachable`      | unavailable            |
| `AuthError`                         | `Unauthorized`     | unavailable            |

- "While wanted" in the table: the `wanted` field of `DeviceEvent::Status` is true. The actor
  wants a connection: a `Connect` or a command asked for one, and no `Disconnect` came since. This
  is the case when the connection was lost or could not be made.
- The link delays `Connected` until the next `Change` of the actor, at most 500 ms
  (`CONNECTED_HOLD`). It applies those changes, and the events queued with them, first. So the
  entities show again with the state of the connection, not with the state from before it.
- The connect wait of the library is off (`connect_wait(Duration::ZERO)` in
  `configuration::builder`). The device actor answers a command at once and keeps it waiting
  while it connects. A wait in the library would delay the answer until the link shows
  `Connected`, which can come up to `CONNECTED_HOLD` after the connect.
- The library value `Wanted` is true while a Remote uses one of the entities of the device: the
  Remote subscribed to it, is not in standby and did not send `disconnect`. This value is not the
  `wanted` field of the actor. When a Remote starts to use the device (`Wanted::woken`), the link
  sends `Connect` if `Wanted` is true at that moment. `Connect` connects, or reads the state again
  when connected. After a pairing error it tries again. If a connect runs and fails, the next one
  starts at once, see [Reconnect](#reconnect).
- When `Wanted` turns false after a `Connect` of the link (`Wanted::released`), the link sends
  `Disconnect`. This is a device release. A device release that comes together with its wake is
  handled in another way, see [Release gate](#release-gate).
- A command also connects a device when `Wanted` is false. The link sends no `Disconnect` for
  that connection: it stays until `Wanted` turns true and then false again.
- `Unreachable` and `Unauthorized` look the same on the Remote. A 503 answer for an entity of the
  device names the reason in its text code: `DEVICE_UNREACHABLE` or `DEVICE_UNAUTHORIZED`.
- A link sends `Connect` at its start if `Wanted` is true. The manager takes `Wanted` right
  after it adds the device, before the entities, so no wake is missed.

### Release gate

A driver that runs on the Remote is suspended with it. After the wake it can find `enter_standby`
and `exit_standby` at once, and the command of the press that woke the Remote can already wait
in the actor. A `Disconnect` for that standby would drop the press: a command that waits is not
sent after a `Disconnect`. So a standby that ended before it was seen gets its own message,
`StandbyEnded`. It must reach the actor before the command of the press, and the release gate
makes sure of this
([ADR 0034](adr/0034-the-command-that-finds-the-end-of-a-standby-first-sends-standbyended-before-itself.md)).

- A device release also counts when `Wanted` is already true again. For a device release with
  its wake, after which `Wanted` is true, the link sends only `StandbyEnded` in place of
  `Disconnect`. The `Connect` of the link stays open, so the next standby sends `Disconnect`.
- At `StandbyEnded` (`standby_ended` in `device/actor/mod.rs`), the actor ends the long remote
  runs that send and a kept hold whose run started. It keeps the commands, long runs and hold
  begins that wait. It closes nothing and stops no running connect. It starts the connect and
  reads the state again, as `Connect` does. See [Long runs](#long-runs) and
  [Press-and-hold](#press-and-hold).
- The link and a command handler run as two tasks, and nothing orders their messages to the
  actor. The command of the press that woke the Remote runs on a task of the library, and can
  reach the actor before the link looks. When the run of that command has started, a later
  `StandbyEnded` ends it after its first step, if it is a long run or the run of a hold.
- So the link and the command handlers of a device share a release gate (`ReleaseGate` in
  `driver/release_gate.rs`): it has its own `Wanted`, behind a lock. The first of them that
  finds the device release while `Wanted` is true sends `StandbyEnded`, a handler before its
  command, while it has the lock of the gate. The other then sends none.
- A handler takes nothing while `Wanted` is false, and a refused command does not look.
- The link takes the device releases of the gate as seen when it sends `Disconnect` and at a
  wake without an open `Connect`, which is also its start. A device release before the `Connect`
  does not count.

## Missing protocol

A connect can end with only Companion or only MRP open, and one protocol can close while the
other stays open (`protocol_lost`). The device stays `Connected`, and the actor tries to get the
missing protocol back. The code is in `device/actor/connect.rs`.

- The actor logs what is not available (`lost_features`), clears the state of the missing
  protocol and calls `start_missing`. With the MRP join, MRP is not logged or cleared at the
  connect: the first try is the join, and a failed join logs and clears MRP.
- `start_missing` tries at once, then after each wait in `MISSING_RETRY_STEPS`: 1, 2, 5, 10 and
  30 s. The last wait repeats. A try that still runs, or the wait of a `Disconnect`, does not use
  up a step.
- A try (`retry_missing_at`) calls ratv `connect_missing` at the known endpoints. When the device
  refuses it or an endpoint is not known, it scans for the device (`discovery::find`) and tries
  at the found endpoints. A scan can change the address, ids or name in the configuration.
- When it connects, `use_handle` takes the new handle. The open protocols stay connected, and a
  Companion that stays open keeps its requests and events. The steps start again at the first
  wait. When all protocols are open, no more tries are made.
- No try runs while a Siri session runs or a fast forward or rewind is active: a new handle
  starts the tasks of the connection again. The MRP join is not skipped.
- While the network is not ready, a try runs every 50 ms, up to 3 s.
- A pairing error stops the tries (`stop_missing`) until the next connect.
- An AirPlay password error stops the tries for MRP, see
  [Refused AirPlay password](#refused-airplay-password).
- A refusal for home-only access stops the tries for MRP, see
  [Home-only access](#home-only-access).

### Refused AirPlay password

A password error is an MRP connect that fails for one of three reasons: the Apple TV asks for an
AirPlay password and the connect sent none, the Apple TV does not accept the password that was
sent, or the Apple TV has locked its password check after wrong passwords. The Apple TV locks the
check after 7 wrong passwords. How long the lock lasts is not known. So the driver sends a
password that was not accepted again only when something shows that it may be right now
([ADR 0036](adr/0036-the-airplay-password-is-stored-with-the-device.md)).

- The actor remembers what the MRP connect with the password error sent: a password, or no
  password. This is the refused value. MRP is allowed (`mrp_allowed`) unless the refused value
  equals the password of the configuration, or the Apple TV refused the access (see
  [Home-only access](#home-only-access)). The comparison is by the password, so a change of
  another option does not send a refused password again.
- Each place that can connect MRP asks `mrp_allowed`. While it is false, the connect of the
  device leaves out the AirPlay endpoint, also the MRP connect alone when Companion fails or is
  slow. No MRP join starts, and no missing-protocol try runs for MRP. A connect with no endpoint
  left searches the network, and fails as not found when the Apple TV has no Companion service.
  The connects after a failed connect go on for Companion.
- A password error sets the refused value to what the connect sent (`password_refused`). When
  MRP is then not allowed, the missing-protocol timer stops, the status stays `Connected`, and
  the actor sends `DeviceEvent::PasswordNeeded(true)`. The link sets the mark of the device, see
  [Marks](#marks). The event is not part of `DeviceEvent::Status`: the status does not change,
  and a second `Connected` status would start the `CONNECTED_HOLD` delay of the link again.
- When the configuration has another password than the connect sent, the error is of an earlier
  password. The device is not marked, no line about the password is logged, and MRP is tried
  with the password of the configuration. The warning of a failed MRP join is still logged.
- The connect of the device keeps the MRP error also when Companion is slow or fails, so a
  password error or an access refusal is not lost. After one of them, the same connect makes no
  MRP connect again and sends no password again: its second call, after a search of the network,
  leaves out the AirPlay endpoint.
- The log names the case: a password is needed (the connect sent none), the password was not
  accepted, or the Apple TV locked the check. It also says what the user can do. A later connect
  that leaves out MRP logs only the line of a connection without MRP. No line has the password
  (`password_line`).
- The refused value is cleared in five cases, and nowhere else:
  1. A Remote asks for the device (`Connect` or `StandbyEnded`), only while the refused value
     is "no password". The missing-protocol tries then start again, and
     the next password error stops them. This is how a device without a stored password finds
     out that the setting was turned off. A stored password that was not accepted is not sent
     again this way: a Remote asks many times a day.
  2. `UpdateConfig` with another pairing, address or ids. Values that a connect finds on the
     network do not count.
  3. MRP opens.
  4. `UpdateConfig` with another password.
  5. `DeviceMsg::PasswordStored`: the setup stored the same password again.

  A lost connection, a failed connect, a `Disconnect`, a search and a command that starts a
  connect do not clear it. Case 1 keeps the mark, so the device stays marked while the tries
  run. Cases 2 to 5 also clear the mark (`DeviceEvent::PasswordNeeded(false)`), also for a
  device that is not wanted.
- The refused value is kept only in the actor. A new actor tries MRP at its first connect, with
  the stored password if there is one: after a start of the driver, for a new device, when a
  setup or a restore starts a device without an actor, and after a panic.
- A stored password (cases 4 and 5) clears the refused value and the mark, and keeps the
  connection and the endpoints. `DeviceMsg::PasswordStored` changes no configuration. What
  follows depends on the device (`try_password`):

  | State of the device               | What happens                                           |
  |-----------------------------------|--------------------------------------------------------|
  | Connected without MRP, wanted     | a missing-protocol try at once, the waits from the start |
  | Connected without MRP, not wanted | no try; a try when it is wanted again while connected  |
  | MRP open                          | nothing; the next connect uses the password            |
  | A connect runs                    | the join or a try at its end uses the password         |
  | Not connected                     | nothing; the next connect uses the password            |

  A try that runs with the earlier password ends first; then a new try starts with the password
  of the configuration. Another password together with another pairing, address, ids or
  play/pause option connects again as each such change does, with the new password.
- Limits: one connect of the device can send a refused password two times, when Companion
  connects after its head start of 0.5 s and the MRP join sends the password again. A connect or
  a try that is stopped after it sent the password leaves no refused value, so the next connect
  sends the password again. Each start of the driver or of the device sends a stored password
  again.

### Home-only access

An access refusal is an MRP connect that fails because `Allow Access` in the AirPlay settings of
the Apple TV is `Only People Sharing This Home` (`ratv::Error::is_access_denied`). Companion
still connects with the pairing key. A new try does not help until the user changes the setting
([ADR 0037](adr/0037-home-only-access-is-not-an-error-state.md)).

- An access refusal (`access_refused`) stops MRP as a password error does: `mrp_allowed` is
  false, the missing-protocol timer stops, and the status stays `Connected`. The actor sends
  `DeviceEvent::AccessDenied(true)`, and the link sets the mark of the device, see
  [Marks](#marks). The connect of the device keeps the error and leaves out MRP in its second
  call, see [Refused AirPlay password](#refused-airplay-password).
- The log names the case and the setting to change, and says that no more tries come until the
  next connect or until a Remote asks for the device (`access_line`).
- The refusal is forgotten, so that MRP is tried again, in these places:
  1. Each new connect of the device.
  2. A Remote asks for the device (`Connect` or `StandbyEnded`). A connected device without MRP
     starts a missing-protocol try.
  3. `DeviceMsg::PasswordStored` and `UpdateConfig` with another password, so that the try of a
     stored password is not left out.
  4. `UpdateConfig` with another pairing, address or ids.
  5. MRP opens.

  Cases 1 to 3 keep the mark, so the device stays marked while the Apple TV refuses each try.
  Cases 4 and 5 also clear the mark (`DeviceEvent::AccessDenied(false)`). A password error
  clears the mark too. An access refusal does not clear the mark `AirPlay password needed`.
- The refusal and the last value of the mark are kept only in the actor. A new actor tries MRP
  at its first connect.

## Entities

`entities/` builds the entities of one Apple TV. Each device has every entity of
`EntityKind::all()`: a media player, a remote, a voice assistant, the selects (`SelectKind`) and
the sensors (`SensorKind`). The features of the media player follow what the Apple TV reports
([ADR 0035](adr/0035-the-media-player-features-follow-what-the-apple-tv-reports.md)); the search
features follow the Apple Music developer token
([ADR 0039](adr/0039-the-search-features-follow-the-apple-music-developer-token.md)).

Each kind module has `entity`, which builds the entity for the library.

- `mod.rs`: the entity kinds and ids (`<type>.<key>[.<suffix>]`, the key has 12 characters), and
  `change`. `AppleTvActor::emit` calls `change` for the entities that the `Dirty` flags touch. It
  gives a `Change`: an update of the library, or for the media player a `PlayerChange` for the
  position pre-filter.
- `media_player.rs`: entity with features, simple commands and stable media ids, `state`,
  `change`, and `parse`, which maps a command to an `Action`. `entity` lists the features of
  `FEATURES` that `MediaFeatures` turns on, in their order. `MediaFeatures::next` reads
  the `Snapshot`: the volume features follow the volume control and the volume capabilities
  (`Snapshot::volume_capabilities`), `shuffle` and `repeat` follow the command list of the app. A
  volume value that is not known keeps its features, and an empty command list keeps `shuffle` and
  `repeat`. `change` leaves out an unknown volume or mute: the Remote keeps the last value. It also
  leaves out the mute while `Snapshot::mute_key` is true, see
  [Planned calls](#planned-calls). While the Apple TV is off, `change` clears
  the media attributes (`PlayerChange::clear_media`): the Remote gets `null` for them. While it
  is on, a missing text is sent empty.
- `remote.rs`: entity with buttons and UI page, `state`, and `parse`, which gives a `RemoteRun`:
  the actions of one command and how the actor runs them. The actor sends the whole list of
  actions `repeat` times (`plan` in `device/actor/run.rs`). The command names use the media
  player mapping: `map_command` calls `named` in `media_player.rs`, which parses a name
  with `MediaPlayerCommand::from_name` of the library and maps it with `parse`. The power button
  sends the `toggle` command of the entity. Limits of the driver: repeat 20 (`MAX_REPEAT`), delay 5
  s (`MAX_DELAY`), 200 presses in a sequence (`MAX_PRESSES`). The driver lowers a higher repeat or
  delay to its limit. The limit of 10 s for `hold` is the limit of the library, which lowers a
  higher value. A repeat of 4 is used as 1: the Remote sends 4 for a held button (`limit_repeat`).
- `select.rs`: options, current option, `update`, and `parse`, which gives a `SelectOp`.
  `device/commands.rs` uses `options`, `current` and `resolve` to find the option to set.
- `sensor.rs`: entity (binary for `IsLive` and `VolumeControl`) and `update`. Seven sensors show
  the current option of a select.
- `voice.rs`: entity with the audio format (`siri_audio`), and the state: `ON` with Siri, `OFF`
  when connected without Siri, else `UNAVAILABLE`.
- `command/mod.rs`: `EntityCommand::parse`, which the command handlers call. It calls the `parse`
  functions above and needs no device state. What the actor does with the result is in
  [Entity command](#entity-command).

## Entity command

The Remote core waits at most 10 s for the answer to a command, and a run can wait for a
connect and for the command before it. So the driver answers a command when the device actor
has accepted it, and runs it in the background
([ADR 0011](adr/0011-a-command-is-answered-when-the-device-accepts-it.md)).

```mermaid
sequenceDiagram
    participant R as Remote
    participant L as ucr-integration
    participant H as Command handler
    participant D as AppleTvActor
    participant T as Apple TV (ratv)

    R->>L: entity_command
    L->>L: parse the parameters
    L->>H: command (lane of the device)
    H->>H: map to a RemoteRun (parse)
    H->>D: Command
    D->>D: check the queue limit, connect if needed
    D-->>H: Ok or error
    H-->>L: Ok or CommandError
    L-->>R: result
    Note over D,T: The command runs in the background,<br/>after the connect and the command before it.
    D->>T: request
    T-->>D: state change (watch channel or event)
    D->>L: DeviceEvent::Change per entity (through the link)
    L->>R: entity_change (subscribed Remotes not in standby)
```

### Answers

The Remote shows an error dialog for each answer that is not OK, and the user must close it. So
an answer is an error only when the user can do something about it.

- The result tells only that the command was accepted. Errors after the result are only logged.
- A command that the library, the handler or the device actor refuses is answered at once,
  before a connect starts, and does not end a run.
- The library parses the parameters strictly. A number as text, a fraction where a whole number
  is needed, a value out of its range, an empty `sequence` and a `cycle` that is not a bool give
  `BAD_REQUEST`. A whole number such as `3.0` is accepted. An unknown entity gives `NOT_FOUND`.
  For the remote and the selects, an unknown command id gives `NOT_IMPLEMENTED` before the
  handler. The media player gets an unknown command id as a simple command.
- Without `UC_PRESS_AND_HOLD`, `stop_send` gives `NOT_IMPLEMENTED`: the library answers it for
  the media player, and the handler of the remote gets it from the library and answers it. With
  it, see [Press-and-hold](#press-and-hold).
- The handler answers `NOT_IMPLEMENTED` for a command name that the driver does not know: an
  unknown simple command of the media player, or an unknown button name in `send_cmd` or
  `send_cmd_sequence`. The text is `Unknown command: ` and the name. A name with the prefix
  `remote.`, a name of a command that needs a parameter and that the Apple TV has a command for,
  and a sequence with too many presses give `BAD_REQUEST`.
- A known command id of the Integration API that the Apple TV has no command for, for example
  `digit_1`, a color key or `info`, is answered OK and logged at debug level
  (`Refusal::NoCommand` in `entities/mod.rs`): the user can do nothing about it
  ([ADR 0028](adr/0028-a-command-without-an-apple-tv-command-answers-ok.md)). This holds for
  the media player, for a name in `send_cmd` or `send_cmd_sequence` (the whole command is then not
  run; an unknown name at any place in the sequence still gives `NOT_IMPLEMENTED`) and for the
  selects. A command of the library that the driver does not know counts as such a command, and
  so do the names `stop_send`, `send_cmd` and `send_cmd_sequence` in `send_cmd` or
  `send_cmd_sequence`.
- The answer of the actor is a `ServiceError` (`errors.rs`), and `answer` in
  `driver/handlers.rs` turns it into the answer for the Remote. `ServiceError::answers_ok` is
  the rule:

  | Error of the actor                                    | Answer | Why                         |
  |-------------------------------------------------------|--------|-----------------------------|
  | `NotConnected`, `Timeout`, `TooManyWaiting`           | OK     | the user can send it again  |
  | `NotSupported`, `BadRequest`, `NotFound`              | error  | the command cannot run      |
  | `ServiceUnavailable`                                  | error  | the user must act, see below |

  An error that is answered OK is logged, so the log says why the command was not done. Two
  `ServiceUnavailable` errors come before the answer: the pairing is not valid, and the user
  must pair again; or the actor has stopped, see [Panics](#panics). `NotSupported` is answered
  as `NOT_IMPLEMENTED`.
- An error text of the driver starts with a capital letter and has no period at the end. An error
  text of a library is passed on as it is.

### Queue and command lock

The Apple TV must get the commands of a device in their order, and one at a time. The command
lock gives this order.

- The library runs the commands of the entities of one device one at a time, in their order (the
  lane of the device). A handler never waits for the end of a run or for a connect: it returns
  when the actor has accepted the command.
- Each device has one command lock (`cmd_lock`). A command takes it at once when the device is
  connected, no other command waits and no command runs. Else it waits for the connect and then
  for the lock, in the order of the commands. A long run (see [Long runs](#long-runs)) keeps
  the lock to its end. A new command ends its wait or its run and frees the lock. A stopped run
  releases held keys.
- The calls of a command are planned when it has the lock (`plan` in `device/actor/run.rs`), so
  a toggle sees the result of the command before it. The actor keeps the power state and the
  mute state that the last run set (`expected_power`, `expected_mute`) until the Apple TV
  reports the state, and the plan uses them first.
- A command that waits longer than 10 s (`COMMAND_MAX_WAIT`) for the connect or for
  the command before it is not sent: the user does not expect it anymore.
- At most 8 commands (`MAX_WAITING_CMDS`) wait for the connect or for the command
  before them; a further command is dropped, answered OK and logged as a warning, so the Remote
  shows no error for a press that the user can send again
  ([ADR 0024](adr/0024-a-full-command-queue-answers-ok.md)). The end of a fast forward or rewind
  hold is never refused.
- A command for an Apple TV that is not connected starts a connect, and its run waits for it in
  the background. After a pairing error no connect starts, and the command gets the pairing
  error. A command that is not supported keeps its error.
- A command that waits is not sent after a `Disconnect` or a reconnect for a new configuration,
  so a press from before a standby does not run after the wake. Each `Disconnect`, when it
  comes, and each reconnect for a new configuration raise a count that the commands read
  (`disconnects`). A command that took the lock while connected counts as running: the
  `Disconnect` waits for it, up to 2 s. A long run does not get this wait: the `Disconnect` ends
  it. A `StandbyEnded` does not raise the count and keeps each command, long run and hold begin
  that waits, see [Release gate](#release-gate).

### Long runs

A long remote run is a `send_cmd` or a `send_cmd_sequence` with more than one press or a
`hold` value. It can take seconds, so other events must be able to end it.

- A new command for the device ends the long runs that run or wait (`stop_runs`). The new
  command then runs. A single command always runs to its end. A voice session does not end a
  run.
- A `Disconnect` ends the long runs too, so a sequence sends nothing while the Remote is in
  standby. They stay ended when a `Connect` in the disconnect wait keeps the connection.
- A lost connection does not end them: a long run of which nothing was sent is sent once more
  after the reconnect, see [Send again](#send-again).
- A `StandbyEnded` ends only the long runs that send (`stop_sends`). The run of the press that
  woke the Remote starts after it, and is sent in full.

### Planned calls

`Planner` in `device/commands.rs` turns each `Action` of a command into calls (`Call`) with the
device state. These are the cases with a rule of their own.

- Mute toggle: it is a press of the Mute key while the volume capabilities of the Apple TV are
  known and lack the mute flag (`Snapshot::mute_key`), for example with HDMI-CEC audio. The
  Apple TV does not report the mute then, so the media player sends no `muted`
  ([ADR 0032](adr/0032-mute-toggle-presses-the-mute-key-when-the-apple-tv-cannot-set-mute.md)).
  While the Apple TV reports that it can change the volume, the media player then also does not
  list `mute` and `unmute`
  ([ADR 0035](adr/0035-the-media-player-features-follow-what-the-apple-tv-reports.md)).
  `Snapshot::update_volume` sets the flag from each volume update. It stays when the connection
  closes, like the volume values, and ends when MRP closes.
- A mute toggle without the flag, in the first second after the handle got its volume channel
  (`AppleTvActor::volume_due`), is a `Call::MuteToggle`: `Sender::exec` waits at most 1 s for
  the volume capabilities in the channel (`mute_key_after_wait`), logs the time, and then
  presses the Mute key or sets mute.
- `Action::ClearImageCache` has no call: `AppleTvActor::command` runs it when the command comes,
  also without a connection (`clear_image_cache` in `device/actor/artwork.rs`).
- `play_pause` is `Call::PlayPause`, the ratv call `AppleTv::play_pause`. With the device option
  `play_pause_key` (on by default), ratv presses the Play/Pause key when MRP reports no playback
  state, no title and no command: the key goes to the app on the screen. The actor gives the
  option to ratv at each connect (`client_options`), so a change of it connects again
  (`update_config`).

### Skip while paused

A skip while the item is paused is sent as a seek to the position plus or minus the interval,
at least 0 and at most a known length: after a pause some apps drop the first skip
and show no new position for fast skips after it, but a seek moves
([ADR 0017](adr/0017-a-skip-while-paused-is-a-seek.md)).

- ratv does this in `AppleTv::skip` (`ClientOptions::seek_skips_while_paused`, on by default;
  the driver keeps the default).
- ratv also builds fast skips on the last seek target, because the Apple TV reports a seek up to
  about 1 s later; a `SEEK` or chapter select of the driver while paused counts as such a seek.
- While playing, in apps that ratv keeps on the skip, and when ratv cannot seek (no position, no
  seek command or no MRP), the skip is sent as a skip.
- A fast forward or rewind that ratv sends as a skip follows the same rule.

### Press-and-hold

A held button of the Remote comes as one hold and one release. What the hold starts on the Apple
TV must also end, also when the connection or the Remote goes away in between. Press-and-hold is
off by default ([ADR 0012](adr/0012-press-and-hold-is-off-by-default.md)).

- `UC_PRESS_AND_HOLD` (`1` or `true`), read once at the start, turns it on: the remote entity
  and the media player then have the feature `press_and_hold`
  ([ADR 0030](adr/0030-press-and-hold-of-the-media-player-uses-the-same-switch.md)), and
  the library sends a held button as one hold and, when the hold ends for any reason, one
  release. For the remote entity, a `stop_send` while nothing is held is a stop.
- `remote::parse_held` and `media_player::parse_held` in `entities/` map these commands to a
  `PressAndHold`: hold, release or stop. The handler of the remote entity sends the three to the
  device actor. The handler of the media player sends the hold and the release. Both use one
  message type: a `HoldCommand` in `DeviceMsg::Hold`.
- The media player holds a simple command or a command without parameters, not `on`, `off` and
  `toggle`, and only when `press: true` is the only parameter. Each other request is a tap. A
  held command is mapped as its tap, with the same refusal. The actor runs it as a run of the
  remote entity. A hold of one entity ends a hold of the other entity of the device. The library
  answers a `stop_send` of the media player that matches no hold with OK: the handler gets
  nothing, and no run is stopped.
- The hold kind comes from the action of the command (`HoldKind::of`). Fast forward and rewind
  begin at the hold, and the release sends the end after the begin. Volume up, volume down and
  the skips repeat until the release. The cursor keys, Select, Back, Home and the key of
  `PLAY_PAUSE_KEY` go down at the hold and up at the release. Each other command runs once, as a
  tap, and its release does nothing.
- The run of a key hold sends its calls once: the key down is the last one (`key_down` of
  ratv). A stop does not end these calls. Then the run waits and keeps the command lock and the
  held key. The release, a `Disconnect`, a new command for the device, a stop and a close of the
  connection end the wait (`stop_runs`), and so does a `StandbyEnded` after the start of the run
  (`stop_sends`): the run sends the key up over the protocol of the key down and then frees the
  command lock, so the next command runs after the key up. After a release that came before the
  key down was sent, the key up follows the key down at once. A failed key up ends the run as an
  error. When the run is dropped, ratv queues the key up.
- The run of a repeat hold first sends its calls once. This first pass runs like a tap: a stop
  does not end it. Then the run sends its last call again and again, with a pause before each
  time, and keeps the command lock. The same events as for a key hold end this repeat phase. A
  failed call ends it too.
- The hold of the button that woke the Remote reaches the actor after the `StandbyEnded` of its
  wake, see [Release gate](#release-gate). Its run starts after that message and is kept until
  the release.
- A stop ends the long runs that run or wait, and is answered OK also when nothing runs.

Each exit of a kept hold goes through one method, `end_hold` in `device/actor/run.rs`
(`HoldExit` in `device/actor/holds.rs`). Its doc describes each exit in full. In short:

- Release, also before a new hold: the run of a repeat or key hold is stopped. The end of a
  fast forward or rewind goes out as a lost end, see [Lost ends](#lost-ends).
- `Disconnect` while connected, for example at standby: the hold ends as at a release, before
  the actor waits for the command lock, while the connection is still open. The library sends
  its release on another path, and it can come after the close. A later release finds nothing to
  end.
- `StandbyEnded`: the hold ends as at a `Disconnect`, but only when the run of the hold has
  started. A hold whose begin waits, or whose run waits to be sent once more, stays kept.
- Close of the connection (lost, a failed connect, a `Disconnect` while a connect runs, a
  reconnect for a new configuration): the actor forgets the hold. The begin of a hold that was
  not sent by then is not sent on a later connection. The run of a held key is stopped and sends
  the key up. After a lost connection the key up fails, which gives one line in the log. What can
  still go on on the Apple TV becomes a lost end.
- The close at a failed connect that the driver retries at once, because a Remote asked for the
  device while it ran: it is a close only when the run of the hold has started. Otherwise the
  hold stays kept, its begin waits on and is sent after the next connect, and no lost end is
  added.
- Stop of the actor (the device is removed, the driver stops, or its link panicked; the device
  manager sends `Stop` in each case): the runs are dropped, also runs that wait, and no later
  connection comes. The hold ends as at a close, so its end is a lost end. With a connection,
  the actor sends the lost ends once in a task of its own, which keeps the connection open
  until it ends. The result is only logged. At the driver stop,
  the stop waits for this task, for at most 1 s in all. Without a connection, the lost ends are
  not sent and are lost when the driver stops.

The state of the holds (the kept hold, the hold whose run started, the hold ids, the lost
ends and the count of the waiting commands) is one type without IO (`HoldBook` in
`device/actor/holds.rs`), tested with property tests. The actor gives it the inputs and runs
what it gives back.

### Lost ends

A lost end is an end that a hold owes the Apple TV and that may not have arrived: the key up of
a held key, or the end of a fast forward or rewind. A key whose key up did not reach the Apple
TV stays down there, also after a reconnect, and key presses of other clients do not end it.
Only a key up from the same pairing ends it. A fast forward or rewind also goes on without its
end, also after the connection is gone. So the actor keeps these ends in a set (in `HoldBook`)
and sends them until the Apple TV got them.

- What goes into the set: the key at a close with a key hold kept, and when the run of a key
  hold fails after it may have sent the key down; the seek end at the release, after the begin,
  and at a close with a seek hold kept, together with each seek end that still waits behind its
  begin. At the stop of the actor, also the ends that the run with the command lock may be
  sending: the stop drops that run.
- The end of a seek hold always goes out as a lost end. It is never skipped, and it never turns
  the Apple TV on. A tap of the end command is a normal command and turns the Apple TV on.
- At the release, the seek end first waits behind the begin (`queue_seek_end`): it waits for
  the connect and the command lock as a command does, and only then goes into the set, which is
  sent at once. So no command and no connect sends the end before the begin. This also covers a
  release that comes just before a `Disconnect`, while another run keeps the command lock. As
  the planner does for a tap of the end command, this clears the active seek when it is the
  same one. When the begin was not sent, the end does nothing on the device.
- When they are sent: the next command sends each lost end (key up, end of fast forward, end of
  rewind) before its own calls, in a fixed order, under the command lock. At a connect the
  actor also waits for the command lock and sends them, for when no command comes. After an end
  that worked, it is forgotten. An extra key up or seek end does nothing on the device.
- Timeouts: a send of lost ends stops after the first call that times out, and keeps the ends
  after it unsent for the next command or connect. A command waits at most one request timeout
  for its own send of lost ends. The first command after a connect can also wait for the send at
  the connect. A timeout of a lost end counts toward the reconnect after 3 timeouts, as a
  timeout of a command does, while the connection is the same.
- One rule (`may_go_on`) decides for all paths whether a key can still be down or a seek can
  still run: after an error of the run of a key hold that may have sent the key down, and of a
  lost end. The end is kept after an error after which it may not have reached the Apple TV:
  not sent, connection closed, not connected, timeout or no answer. It is not kept after a
  refusal: the Apple TV answered with an error, or said that it cannot run the command. Sending
  it again would give the same answer.
- All adds to the set, except the ones at a close, at a stop and of a seek end after its begin,
  go through one method (`keep_lost_ends`). When a reconnect came while the run that adds the
  ends was on the old connection, that connect may have found the set without them. So the
  method then sends them at once. On the same connection it does not, so an end that fails does
  not repeat without end.
- Sleeping Apple TV: the key up of `Menu` or `Home` wakes the Apple TV, also without its key
  down. The key ups of the other keys and the seek ends do not. So while Companion reports that
  the Apple TV sleeps, and while the power state of the current Companion connection is still
  being read, these two ends stay in the set and the other ends go out as usual (`WakeEnds` in
  `device/actor/holds.rs`). A power state of an older connection counts as unknown. When the
  Apple TV wakes, or the read ends and the Apple TV does not sleep, the actor sends the two ends
  that stayed in the set under the command lock (`with_wake_rule`); a power-on command keeps the
  lock, so they go out after its calls. A state that is still unknown after the read sends them
  too: the read failed, or there is no Companion, so the state can stay unknown, and a key that
  stays down on an awake Apple TV is worse than a wake. So the wait during the read always ends.
  At the stop of the actor, the ends that stayed in the set are not sent and are lost. A
  sleeping Apple TV refuses the end of a fast forward or rewind, so that end is cleared.
- Limits: over MRP, ratv gives `Ok` for the release of a key hold when it is only queued. After
  a silent loss of the connection, the key is then not kept and can stay down after the
  reconnect. ratv sends keys over Companion when it is open, so this happens only without
  Companion. The key up of a lost end has the same limit. The key up takes the protocol that is
  open at that time, and the key down took the route of `key_down`. When after a reconnect only
  the other protocol is open, it is not known if tvOS ends the key.

### Send again

A press must not be lost only because the connection closed at that moment. So a command of
which nothing was sent is sent once more (`send_again` in `device/actor/run.rs`).

- When nothing of a command was sent when it ran (no connection, or the first call failed
  before it was sent), it keeps the lock, waits 200 ms (`SEND_AGAIN_DELAY`), waits for a new
  connect and is sent once more. This happens only when a new connection can help, the device
  is wanted and less than 10 s (`COMMAND_MAX_WAIT`) have passed since the command came.
- The run of a repeat or key hold that a `StandbyEnded` ended while it ran is not sent once
  more: no stop would end its repeat or its held key. A later stop changes this: the run is then
  sent once more, and its phase ends at once.
- A key press that fails because the connection has closed counts as not sent: ratv queues
  the key down and the key up of a press together, over Companion and over MRP, so the Apple TV
  gets both or neither (`Call::unsent_when_closed` in `device/commands.rs`).

### Shuffle and repeat

Shuffle and repeat that the app does not list, for example while a radio station plays, are
accepted ([ADR 0033](adr/0033-shuffle-and-repeat-that-the-app-does-not-list-answer-ok.md)). The
media player does not list them then
([ADR 0035](adr/0035-the-media-player-features-follow-what-the-apple-tv-reports.md)), but an
activity can still send them, and the user can do nothing about the error. ratv does not send
them, and the driver logs the reason at info level. When nothing plays after Home, there is no
list: the command is accepted and the error is only logged.

## Siri voice

The voice assistant entity relays the audio of the Remote to Siri on the Apple TV. Siri starts
over Companion, and over MRP only when Companion is not connected
([ADR 0013](adr/0013-siri-uses-companion-mrp-is-a-fallback.md),
[ADR 0038](adr/0038-siri-has-no-protocol-setting.md)). Siri shows its answer on the TV. No text
or speech goes back to the Remote.

```mermaid
sequenceDiagram
    participant R as Remote
    participant L as ucr-integration
    participant V as Voice handler
    participant D as AppleTvActor
    participant T as Apple TV (ratv)

    R->>L: entity_command voice_start (session_id)
    L-->>R: result
    L->>V: session (VoiceSession)
    V->>D: VoiceStart (token, event channel, end of the session)
    D-->>V: answer
    D->>T: start Siri
    D->>V: Ready with the audio queue (event channel)
    V->>L: ready()
    L->>R: assistant_event Ready
    R->>L: binary VoiceData
    L->>V: next_chunk()
    V->>D: chunk (audio queue)
    D->>T: audio
    R->>L: binary VoiceEnd
    L->>V: end of the audio
    V->>D: drops the sender of the audio queue
    D->>T: finish
    D->>V: End: Ok or error (event channel)
    V-->>L: Ok or VoiceError
    L->>R: assistant_event Finished or Error
```

### Start

- The library answers `voice_start` at once and decodes the binary messages. An error of the
  actor, for example no connection or a pairing that is not valid, comes as an assistant `Error`
  event.
- Each session has a token (`VoiceToken`), unique in the driver. The actor knows a session only
  by its token, and sends its events on the channel of the session (`SiriEvent`).
- The library runs one session per voice entity. A new session of the same Remote replaces the
  running one, which is aborted. Another Remote gets an error while a session runs.
- The actor has one session (`siri`). A new `VoiceStart` that is accepted replaces it: a replaced
  session that has not started Siri does not start it. The actor keeps the flags of each session
  whose future runs (`siri_running`), so a `VoiceAbort` also finds a session that it let go of
  (replaced or closed connection). An aborted session does not start Siri, or it ends
  Siri with `finish` before the next audio chunk. Each session sends one end event.
- `VoiceStart` starts a connect if needed. When no connect runs, the actor refuses the start at
  once in two cases (`voice_start` in `device/actor/siri.rs`): there is no connection (after a
  pairing error with the text of the pairing error), or the connection has neither Companion
  nor MRP (`siri_available`).
- Siri starts with ratv `start_siri`: over Companion, and over MRP only when Companion is not
  connected. The session waits for the connect and the MRP join as described in
  [Two protocols](#two-protocols).
- ratv allows one Siri session. A session waits up to 15 s (`SIRI_WAIT`) for the one before to
  end (`siri_lock`).
- The handler calls `ready()` only after the actor has sent the Siri start to the Apple TV, or
  has found the Apple TV asleep at that start (`SiriEvent::Ready`). The Remote sends audio after
  `Ready`, and the audio queue of the library holds only 64 chunks (a limit of the library).
- Over Companion, ratv returns from the Siri start without the answer of the Apple TV, so `Ready`
  can come before that answer. A start that failed shows as an error of the next `push_pcm` or
  `finish`. An error while no audio chunk was sent is an error of the start (`audio_error`,
  `start_result`): a closed connection ends the session as a close before the start, see
  [End and errors](#end-and-errors); other errors keep their text. After a chunk was sent, each
  error keeps its text. After an error of `push_pcm` the session does not call `finish`: ratv
  releases Siri when it is dropped.

### Wake

A sleeping Apple TV cannot start Siri. The session wakes it and starts Siri again, so that the
voice button also works while the Apple TV sleeps.

- A Siri start over Companion fails with `Error::SiriAsleep` when the Apple TV sleeps. The session
  (`start_awake`) then wakes the Apple TV with `turn_on`, waits for a power state that is on and
  starts Siri one more time.
- The wake and the wait take at most 25 s together (`SIRI_WAKE_WAIT`). tvOS can ignore a Wake
  key, so ratv presses it again 10 s later while the Apple TV still reads asleep; the 25 s cover
  one more Wake key. `turn_on` returns after at most 6 s, long before the 25 s end, so the
  driver puts no shorter time limit around it. The 10 s and the 6 s are behavior of ratv.
- The wait also ends 2 s (`SIRI_WAKE_MARGIN`) before the end of the voice session
  (`wake_limit`): the handler gives the time limit of the session to `VoiceStart`, and the Remote
  sends 15 s. So the Remote gets the error of the driver and not the timeout of the library.
- An Apple TV that is not awake in time, or that is asleep again at the second start, ends the
  session with a service-unavailable voice error with the text of the constant `SIRI_NOT_AWAKE`.
- `Ready` comes before the wake (`run_siri`), so the Remote records while the Apple TV wakes.
  The audio queue of the session keeps that audio, see [Audio](#audio), and `relay_audio`
  sends it after the second start, in its order. ratv sends Siri audio over Companion at the
  pace of speech, so Siri hears the question late by the time of the wake. An end of the audio
  during the wake does not end the wake. When the Apple TV is awake and the audio has ended
  with no chunk, Siri is not started (`SiriRun::NoAudio`). A session that ends before the
  second start drops the audio that it kept.
- The actor tells the session each power state and a lost Companion (`siri_power_changed`). An
  unknown power state does not count as awake. An abort, a new session and a close of the
  connection end the wait, and the session does not start Siri. A close, also of Companion
  alone, ends the session as a close before the start.

### Audio

- The audio must be PCM, 16 bit signed, mono, 16 kHz (`siri_audio`, `VOICE_SAMPLE_RATE`). The
  voice handler ends a session with another format with an audio error (`invalid_audio`).
- `Ready` (`SiriEvent::Ready`) holds the sender of the audio queue of the session. The handler
  puts each chunk in the queue and waits while it is full. Dropping the sender ends the audio.
  The queue closes when the session ends on the actor, and the end event follows. An empty chunk
  from the Remote is skipped.
- The audio queue of the session holds up to 256 chunks (`SIRI_QUEUE`) that wait to be sent to
  Siri. No chunk is dropped when the queue is full: the handler waits, and the audio queue of
  the library fills. When that one is full too, the library ends the session with an error.

### End and errors

- Siri ends at the end of the audio, when no audio comes for 10 s (`SIRI_AUDIO_TIMEOUT`), when the
  Apple TV stops listening (over Companion), when a Menu key press that the driver sent over
  Companion ended Siri, or when the session is replaced or aborted. Until the abort of a replaced
  session arrives (`SiriGuard` sends `VoiceAbort`), the session sends the audio in its queue. Then
  it drops the audio that still waits there. A session without audio gives the error
  `No audio from the Remote`, unless it was replaced or aborted.
- Over Companion the Apple TV tells when it stops listening (`Event::SiriEndpoint`). The actor
  passes the signal to each session whose future runs (`siri_endpoint`). When an audio chunk of
  the session was sent, the session drops the audio that waits in its queue and ends Siri with
  `finish`, and the Remote gets `Finished`. A signal before the first chunk is ignored: it can be
  a late signal of the session before. A session over MRP does not end at the signal.
- A drop guard (`SiriGuard`) sends `VoiceAbort` when the handler ends before the end event of the
  actor: at an abort, at an error, and when the library drops the handler (session timeout, or
  5 s after an abort). So the actor always ends Siri. The library aborts the sessions of a Remote
  that disconnects.
- A close before the start: a close for a `Disconnect` or a reconnect for a new configuration
  during the wait before the start, and a close of the connection while Siri starts, while the
  Apple TV wakes or before the first audio chunk was sent. The session ends with a
  service-unavailable voice error with the text of the constant `SIRI_CLOSED` (`siri_result` in
  `device/actor/siri.rs`). The actor counts the closes before the start in `closes`. A
  `Disconnect` whose wait a `Connect` ends keeps the connection, and the session goes on. A close
  keeps a session that waits for the connect. When a failed connect is retried at once, the
  session goes on with the next connect. A reconnect at once in the MRP join ends it with the
  text of a missing connection. A `StandbyEnded` does not count as a close: it closes nothing,
  and a voice start that waits goes on.
- A pairing error ends the session with a service-unavailable voice error with the text of the
  constant `PAIRING_INVALID`.
- When Siri is off on the Apple TV, the start fails (`ratv::Error::SiriDisabled`; over MRP the
  Apple TV does not start to listen, `SiriNotRecording`). The session ends with a
  service-unavailable voice error that tells the user to turn Siri on in the settings of the
  Apple TV. A start that finds the needed protocol closed ends with a service-unavailable voice
  error too. Each other error of ratv ends the session as an unexpected error with its text.

## Browse

The media browser shows what the Remote can start on the Apple TV: the apps and the Up Next
queue. With a developer token it also shows Apple Music, see [Apple Music](#apple-music).

- `browse_media` works only for the media player entity. The library runs each browse on a task
  of its own, so it has no order with the commands. The actor answers from its `Snapshot`
  (`device/browse.rs`), with no request to the Apple TV.
- The root `Apple TV` has two folders: `Apps` (the app list) and `Up Next` (the queue of now
  playing). Up Next items without an id are left out. While Apple Music is on (the driver has its
  HTTPS client and a developer token), the root has a third folder, `Apple Music` (`am:`), with
  no request. Another `media_id` gives `NotFound`.
- The library checks the paging: page 0 or a page size of 0 gives an error, and a page size above
  100 is used as 100.
- `search_media` searches Apple Music (`DeviceMsg::Search`). Without a developer token it is not
  supported (501).
- `play_media` is a media player command and runs in the command queue (`play_media` in
  `device/commands.rs`). The media player says that these ids are stable (`with_stable_ids` in
  `entities/media_player.rs`). The id is checked when the command runs, after the answer, so
  the errors below are only logged.
  - `queue:<id>` plays an Up Next item. `<id>` is the id of the item. The driver looks up the
    index of the item in Up Next and sends the index (`Call::PlayQueueItem`), because the Apple
    TV rejects content ids. An id that is not in Up Next is `NotFound` (`Item not in Up Next`).
  - `app:<bundle id>`, or a bundle id without the prefix, launches the app (`Call::LaunchApp`).
    An empty id is `BadRequest` (`Empty media_id`). With a known app list, a bundle id that is
    not in it is `NotFound` and nothing is sent. The actor then reads the app list again, at
    most once in 10 s (`MISSING_APP_INTERVAL`), so a later command finds an app that was
    installed after the last read.
  - An `am:` id plays Apple Music (`Call::PlayMusic`), see [Apple Music](#apple-music). It is
    never opened as an app.

### Apple Music

The Apple TV protocols do not list the Apple Music catalog or the library of the user, so the
driver asks the Apple Music REST API
([ADR 0026](adr/0026-the-driver-browses-the-apple-music-library-with-the-rest-api.md),
proposed). This is a proof of concept: it is not tested with a real developer token.

- Ids (`apple_music/ids.rs`) start with `am:`: `am:` is the `Apple Music` folder,
  `am:lib/<folder>` a library folder, `am:top/<folder>` a chart, `am:<kind>:<id>` an album,
  playlist, artist or song, `am:<kind>:<id>/<song>` a song of an album or a playlist by its
  catalog id, and `am:signin` the item `Sign in to Apple Music again`. An id has at most 255
  characters, and each part only ASCII letters, digits, `.`, `_` and `-`, with a letter or digit
  first, so an id cannot change the path of a URL. A library id starts with `l.`, `p.`, `i.` or
  `r.`.
- The actor handles a browse of an `am:` id and each search (`device/actor/music.rs`). The
  actor owns the Music User Token of its device and what Apple said about it. A page that needs
  Apple runs as a task of the actor (`Ctx::spawn`), at most 4 at a time (`MAX_TASKS`); one more
  gets 503 `Apple Music is busy`. All requests of one browse or search share one deadline of
  8 s (`api::DEADLINE`), below the library deadline of 10 s, so the Remote gets the 503 of the
  driver and not the 408 of the library. A page fills its limit with at most 10 requests, in
  order (`MAX_REQUESTS`).
- `am:` lists the 3 chart folders, and before them the 6 library folders while the device has a
  Music User Token. It needs a request only for the check of the token: an accepted token is
  checked again with `/v1/me/storefront` when the check is 10 minutes old (`MARK`). A token that
  was not checked since the start or since it changed is checked at the next browse of `am:`;
  until a check answers, it counts as accepted. A 401 gives 503. A check that fails for
  another reason than 401 or 403 keeps what `am:` listed before, with a warning.
- A 403 on a `/v1/me/` path marks the token as refused for 10 minutes. Then `am:signin` takes the
  place of the library folders, and it is the only item of a library folder, a library item and
  a library search. A new token or a removed one ends the mark.
- Without a developer token, an `am:` id gives 404 `Unknown media_id`. So does a library id
  without a Music User Token, a song id, `am:signin` and an id that cannot be read.
- The storefront of the catalog is the one of the account (`/v1/me/storefront`, learned once
  after a token is set and kept in memory). Without it, it is the country part of the language
  of the first Remote that reports one (`Languages` in `apple_music/mod.rs`). A storefront that
  is not 2 ASCII letters is `us`.
- Search (`api::search_kinds`, `api::searches_library`): the query without white space at both
  ends, at least 2 characters, else no items and no request. The kinds are the media classes
  other than `directory`, else the kind of the folder, else all four. It searches the library
  when it starts in a library folder or has the class `directory`, and the device has a Music
  User Token. One request asks for all kinds, with the page limit split between them (1 to 25
  for each kind). The total is only on page 1, when no kind has more and the join was not cut.
- Items (`apple_music/api.rs`): the title is `name` (`---` without one), the subtitle the artist,
  or the curator of a playlist; each text is cut to 255 characters. The image URL asks for 480 by
  480 pixels. Albums and playlists have `can_browse` and `can_play`, artists `can_browse`, and
  songs `can_play`. Only songs, albums, artists and playlists become items, and a song without a
  catalog id is left out.
- Requests (`api::Api::get`): one `reqwest::Client` for the driver, built at start and shared by
  the actors. Only `GET`. The developer token goes in `Authorization`, and the Music User Token
  only on `/v1/me/` paths, so a refused user token does not break the catalog. Both header
  values are marked sensitive. No redirect is followed. Each request has 5 s to connect and 8 s
  in all, and a body over 2 MiB is refused.
- Answers: 401 on any path means the developer token (503, and the log has
  `Apple Music did not accept the developer token`). 403 on a `/v1/me/` path means the Music
  User Token. 404 on a list or a search is an empty page, with the total of the items before it
  for a list. 404 on an item is 404. Each other status, a network error, the deadline or an
  answer that cannot be read is 503, with a warning.
- A log line about a request names its kind and status, never the URL (its query has the search
  text) and never a header.
- Play (`apple_music/play.rs`): `play_media` with an `am:` song, album or playlist replaces the
  queue of the Music app with one ratv call (`AppleTv::play_apple_music_songs`). It runs in the
  command lane, like the other commands. `play::plan` checks the id and the tokens when the
  command runs: a song needs no request and no token, an album or a playlist needs the developer
  token, and a library one also the Music User Token. An artist is `NotSupported`, and a folder
  or `am:signin` is `NotFound`.
- Without an MRP connection the play fails with `MRP not connected` before any request to Apple.
  When the play is the first call of the command, it then counts as not sent, so the living
  resend sends it once more after MRP joins, and that try reads the songs. After a `TurnOn`, for
  example when the Apple TV is off, the play is the second call: without MRP it fails with
  `MRP not connected` and is not sent again, as other MRP calls.
- When MRP drops while the songs are read, the ratv call fails with `Closed`, and the play is not
  sent again.
- The song read (`Session::songs` in `apple_music/browse.rs`) asks for pages of 100 songs, at
  most 500 (`MAX_SONGS`), with the 8 s deadline of a browse. A 404 ends the list. When the
  deadline ends after a page, the songs read so far play. Items without a catalog song id are
  left out. The start song is named by its catalog id; when it is not in the list, it plays
  alone. Only a catalog album gives its id to ratv.
- ratv sets no overall limit on the play call, and the driver sets none either. Each MRP
  request of the call has the 5 s ratv timeout. A ratv timeout ends the call and counts toward
  the 3 command timeouts in 60 s. A command queued behind a slow play is dropped after
  `COMMAND_MAX_WAIT` (10 s).
- An Apple error of a play is a `ServiceError` (`CallError::Music`), not a ratv timeout, so it
  does not count toward the 3 command timeouts that end the connection. What the song read
  learns (a refused Music User Token, the storefront) goes back to the actor.
- A Disconnect during a play, for example a standby of the Remote, waits `DISCONNECT_WAIT`
  (2 s) for it and then closes. The ratv call can end between its steps, so the new queue may be
  set and the Music app paused.
- What the Apple TV does with the queue, as seen by ratv on an AppleTV18,1 with tvOS 27.3.1
  (ratv `docs/device-notes.md`, "Apple Music songs"): the Music app plays in the background; an
  app that played is paused and stays on the screen. After a start song, _Previous_ goes to the
  songs before it. A queue with a song id that Apple does not know is refused (handler status 2),
  the Music app stops, and its old queue is gone.
- More results of the ratv developers on the same device, not in the ratv docs of the pinned
  version: the play works while the Music app does not run, also as the first call after a
  restart of the Apple TV (about 2.6 s with a start song, 0.3 s without). The Apple TV does not
  check the album id: songs with the id of another album or an id that is not valid still play.
  For a user without an Apple Music subscription, the call failed with handler status 104 (seen
  in 2 of 2 calls, not documented by Apple). The driver reports it as `The Apple TV did not play
  the songs. Does its user have Apple Music?`. What the Apple TV shows then is not known.

## State changes

The driver shows what the Apple TV reports
([ADR 0016](adr/0016-the-driver-shows-what-the-apple-tv-reports.md)). This section follows a
change from ratv to the Remote.

- ratv reports changes through watch channels and events. `AppleTvActor` updates its `Snapshot`
  and marks what changed with `Dirty` flags. `emit` builds the changes of the entities that the
  flags touch (`entities::change`) and sends one `DeviceEvent::Change` per entity, in a row.
- The link sends the changes of each entity to the library (`EntityHandle::update`). The changes
  of the media player first go through the position pre-filter, see [Position](#position).
- The library keeps the last attributes of each entity and sends only the changed ones as
  `entity_change`, to the Remotes that subscribed to the entity and are not in standby. For a
  Remote in standby, it keeps which subscribed entities changed, and sends their state when the
  Remote wakes (`exit_standby`, `connect`, or a request in standby).
- The library answers `get_entity_states` at once, with the subscribed entities. After the Remote
  read the entity states once, a new subscription sends the state of each newly subscribed
  entity. Lists of entities and entity states are in entity id order.

### Media player features

The feature list of the media player changes while the driver runs
([ADR 0035](adr/0035-the-media-player-features-follow-what-the-apple-tv-reports.md)), so the
actor sends a new definition of the entity when it does.

- At each call, also when no flag is set, `emit` first runs `MediaFeatures::next`. When the
  features differ from the shown ones, it sends `DeviceEvent::MediaPlayer` with the new media
  player definition before the changes of that update, and logs the features at info level. It
  writes the shown features to a cell of the device (`Rc<Cell<MediaFeatures>>`), which the manager
  makes in `add_entities` with all features, search as the developer token says, and keeps in
  `Device`. The manager never reads it. A new actor, for example after a panic, starts with the
  features of the cell.
- After `add_entities`, the actor is the only sender of the media player definition. It sends one
  at its start and one at each new name (`set_config`), with its configuration and the shown
  features. The manager's `redefine` leaves out the media player.
- The link gives `DeviceEvent::MediaPlayer` to `EntityHandle::redefine`. The library keeps the
  attributes and the subscriptions, tells the Remotes that support it, and sends nothing for a
  definition that is equal to the one the entity has. A definition does not end the
  `CONNECTED_HOLD` delay.
- The search features (`search_media`, `search_media_classes`) are the exception: they follow the
  stored Apple Music developer token, not the Apple TV
  ([ADR 0039](adr/0039-the-search-features-follow-the-apple-music-developer-token.md)). The
  token goes to each actor by a `watch` channel, which the actor loop reads on each turn. A change
  sets the switch `search` of `MediaFeatures` and sends a new definition at once, also while the
  Apple TV is not connected (`developer_token_changed`). `next` keeps the switch. The manager adds
  the media player with `MediaFeatures::ALL.with_search` of the stored token. A device without an
  actor gets the search features of the token at its next start.
- The entity always has the attribute `search_media_classes` (`album`, `playlist`, `artist`,
  `track`, `directory`), also without the search features: the library applies the attributes of
  a definition only when it adds the entity. The ids of browse and search are stable
  (`with_stable_ids`).

### Reads and polls

The Apple TV does not report every change, so the actor also reads the state itself.

- After the power state at each new Companion connection, and then every 5 minutes
  (`POLL_INTERVAL`), the actor reads the accounts while Companion is open. It reads the apps only
  when the last read is 270 s old or older (`poll_due`). The AirPlay scan runs at each connect
  and each poll, with the same 270 s rule, only while MRP is open and no scan runs.
- A known AirPlay device that did not answer the scan stays in the list until it misses 3 scans in
  a row (`MissedOutputs`). Until then, the next scan comes after 15 s (`SCAN_RETRY`) or at the next
  connect. A failed scan does not count as a miss; while a device misses, it also gets the 15 s
  retry. A speaker in the group that is not in the list also starts a scan, unless the last scan
  that found all known devices ended less than 15 s ago (`group_changed`).
- The actor reads the state again at a `Connect` while it is connected, and when the Apple TV
  wakes from a sleep seen on the same Companion connection.
- The Apple TV can keep the media controls of a paused app whose item it no longer has, and it
  sends no change for that. So the actor also reads the state again when the screen settles
  (1.5 s after the last screen event, `SCREEN_SETTLE`), an item shows that does not play, the
  Apple TV did not report that it sleeps, and the Home Screen check did not clear it (`settled`
  in `device/actor/playing.rs`, see [Home Screen clear](#home-screen-clear)). A Home press that
  the driver sent starts the same wait.

### Home Screen clear

The Apple TV keeps a paused item as now playing after the user went to the Home Screen. The
actor clears now playing then (`clear_for_home` in `device/actor/playing.rs`), so the Remote
does not show an item that is not on the screen.

- When the screen settles, no item plays and no app has media controls, the actor clears now
  playing (`settled`). It also runs this check at each new connection that reports no player.
- When the Apple TV wakes from a sleep seen on the same Companion connection, with an item that
  does not play, the actor clears now playing too: tvOS wakes to the Home Screen. `HomeClear`
  remembers that item. Until it plays or seeks, the same item does not end the clear.
- For 1 s after the clear (`HOME_GRACE`), a now playing update is not used: it belongs to the
  switch to the Home Screen. When the 1 s end, the actor uses the value only if something plays.
- The clear ends, and now playing shows again, at a later now playing update, or when the media
  control flags show a player and differ from the flags at the clear. A close of the connection
  ends the clear too.
- An app that the driver launched shows as the current app until another app plays media
  (`Snapshot::launched_app`). A screen change that settles more than 5 s after the launch
  (`LAUNCH_GRACE`) ends this: another screen may then be in front.

### Artwork and chapters

- At an item change with a new image (`Dirty::ARTWORK`), the actor gets the image
  (`update_artwork` in `device/actor/artwork.rs`). A URL goes to the Remote as it is. Image bytes
  from Companion are loaded into the artwork store. Else the actor fetches the image over MRP at
  a width of 480 (`ARTWORK_SIZE`), also without an artwork id: some apps send none. No image is
  fetched while nothing plays, or for an item without metadata and without an artwork id. While
  MRP is not open, the item waits for it (`ArtworkFetchState`). A result for an older item, or
  over an older MRP connection, is not used
  ([ADR 0015](adr/0015-artwork-bytes-go-to-the-library-store-urls-pass-through.md)).
- Chapter timer: while an item with chapters plays, a timer runs at the start of the next
  chapter and updates the chapter select (`schedule_chapter` in `device/actor/playing.rs`).

### Position

The Remote counts the position itself, so the driver sends a position only when it gives the
Remote something new. The position pre-filter does this (`PositionFilter::apply` in
`driver/position.rs`).

- The Remote keeps counting from the last position and `media_position_updated_at` while playing
  with a length (`media_duration` above 0), also in standby. The actor sends the position in
  whole seconds, rounded down. While playing, its time is the time at which the Apple TV was at
  that second, so values in the same second give the same pair. A new item also makes the actor
  send the position, also when no position field changed.
- The pre-filter keeps the last pair that was sent, and the last known state and length. It always
  leaves out a pair equal to the sent pair (same position and same time), also with a new state or
  length: the Remote has that pair. A new state or length sends each other pair, so that the
  Remote keeps counting from a current time. With the same state and length (or left out), it
  also leaves out a position that gives the Remote nothing new (`same_position`):
  - Playing with a length (the Remote keeps counting): a pair with the same start (time minus
    position, up to 1 ms apart) as the sent pair.
  - Not playing, or playing with a length of 0 or no length (live content): the same position,
    with or without a time. While playing, also a pair with the same start.
- A clear of the media (`MediaPlayerUpdate::clear_media`) goes first in the update, so the state
  of the same change is kept. The pre-filter then forgets the sent pair and the length: the next
  pair is sent, also with the same start.
- A pair that the pre-filter sends gets the time of now if it has no time: the start check needs
  a time, and the library adds a time only when the position or the state changed.
- The pre-filter gives the pair to the library with `MediaPlayerUpdate::position_at`. The library
  sends the time in UTC with milliseconds, cut off, such as `2026-12-11T10:00:00.250Z`.
- The library keeps the pair as it was sent and does not move its position forward. It sends that
  pair each time it sends the kept state (the answer of `get_entity_states`, a new subscription,
  the missed changes). After its wake the Remote can show that old pair as the current position.
  So the link forgets the sent pair at each wake (`Wanted::woken`) and at each `Connected`
  (`PositionFilter::forget_pair`): the next pair of the actor then reaches the Remotes.

## Limits

The size and count limits of the driver, each under the file of its constant (below `src/`). The
table does not list each timeout.

| Constant                    | Value       | What it limits                                       |
|-----------------------------|-------------|------------------------------------------------------|
| `device/actor/mod.rs`       |             |                                                      |
| `MAX_WAITING_CMDS`          | 8           | Commands that wait for the connect or a command      |
| `COMMAND_MAX_WAIT`          | 10 s        | Longest wait of such a command                       |
| `MAX_MESSAGES_IN_A_ROW`     | 256         | Messages that the actor handles in a row             |
| `MAX_COMMAND_TIMEOUTS`      | 3 in 60 s   | Command timeouts before the connection is made again |
| `device/actor/siri.rs`      |             |                                                      |
| `SIRI_QUEUE`                | 256         | Audio chunks that wait for Siri                      |
| `device/state.rs`           |             |                                                      |
| `ItemArtwork::KEEP`         | 32          | Item keys with a remembered image                    |
| `MAX_COMBOS`                | 64          | Audio output entries made from whole group sizes     |
| `MAX_GROUP`                 | 4           | Devices besides the Apple TV in such an entry        |
| `device/actor/app_icons.rs` |             |                                                      |
| `MAX_WALK`                  | 256         | Icon requests of one walk over the app list          |
| `MAX_FAILURES`              | 3           | Failed icon walks in a row                           |
| `entities/remote.rs`        |             |                                                      |
| `MAX_REPEAT`                | 20          | Repeat count of a command                            |
| `MAX_PRESSES`               | 200         | Presses of a command sequence                        |
| `MAX_DELAY`                 | 5 s         | Pause between commands                               |
| `config_store.rs`           |             |                                                      |
| `TEXT_CHARS`                | 255 chars   | Name, identifier or AirPlay password of a device     |
| `BAD_KEEP`                  | 3           | Moved `config.json` files that are kept              |
| `main.rs`                   |             |                                                      |
| `ARTWORK_CACHE_MB`          | 16 MB       | Image cache on disk (`UC_ARTWORK_CACHE_SIZE_MB`)     |
| `logging.rs`                |             |                                                      |
| `REMOTE_TEXT_CHARS`         | 100 chars   | Text of a Remote in a log line or an error answer    |
| `ERROR_TEXT_CHARS`          | 300 chars   | Text of an error answer                              |
| `panics.rs`                 |             |                                                      |
| `RESTARTS`                  | 3 in 10 min | Restarts of a device after a panic                   |
| `setup/mod.rs`              |             |                                                      |
| `MAX_WRONG_PINS`            | 3           | Wrong PINs or AirPlay passwords of one setup         |
| `apple_music/api.rs`        |             |                                                      |
| `DEADLINE`                  | 8 s         | All requests of one browse, search or song read      |
| `LIST_PAGE`                 | 100         | Items of one request of a library list or song list  |
| `MAX_REQUESTS`              | 10          | List requests that fill one Apple Music browse page  |
| `MAX_BODY`                  | 2 MiB       | Body of an answer of the Apple Music API             |
| `apple_music/ids.rs`        |             |                                                      |
| `MAX_CHARS`                 | 255 chars   | Apple Music media id                                 |
| `apple_music/play.rs`       |             |                                                      |
| `MAX_SONGS`                 | 500         | Songs in the queue of one Apple Music play           |
| `apple_music/token.rs`      |             |                                                      |
| `MAX_CHARS`                 | 4096 chars  | Developer token or Music User Token                  |
| `apple_music/sign_in.rs`    |             |                                                      |
| `MAX_CONNECTIONS`           | 4           | Connections to the sign-in page at a time            |
| `MAX_BODY`                  | 8 KiB       | Posted Music User Token                              |
| `Limits::DEFAULT`           | 5 min       | Wait of the sign-in page for a token                 |
| `apple_music/qr.rs`         |             |                                                      |
| `MAX_VERSION`               | 10          | QR code of the sign-in address (26092 base64 chars)  |
| `device/actor/music.rs`     |             |                                                      |
| `MAX_TASKS`                 | 4           | Apple Music browses and searches of a device         |
| `MARK`                      | 10 min      | Refused mark and check of a Music User Token         |

These channels have no size limit:

- Messages to a device actor (`DeviceAddr` in `device/mod.rs`): the actor handles each message
  when it comes, without a wait. Commands that must wait are counted in the actor
  (`MAX_WAITING_CMDS`).
- Device events (`EventSink` in `device/mod.rs`): the actor sends an event only for a change, and
  the link of the device reads them in its loop.
- Changed configurations (`EventSink` in `device/mod.rs`): sent only when a device finds new
  values on the network.
- Siri events (`VoiceStart` in `device/mod.rs`): a session sends at most one `Ready` and one
  `End`.
- Panics of actors and links (`PanicReport` in `panics.rs`): one entry per panic. After `RESTARTS`
  restarts in `RESTART_WINDOW`, the next panic leaves the device without an actor.
- Cache file jobs (`FileStore` in `config_store.rs`): a save is queued when the app list or the
  audio output list changed. A delete is queued for a removed device and for a device that
  reached the restart limit. A flush is queued at each cache read and when the driver stops.
- Setup requests (`host` in `driver/host.rs`): a setup sends a few requests, and the library runs
  one setup at a time.
