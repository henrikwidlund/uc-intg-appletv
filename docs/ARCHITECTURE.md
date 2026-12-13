# Architecture

How the driver works. The diagrams show the main paths only. The code is the reference.

## Components

```mermaid
flowchart LR
    remote["Remote Two/3<br/>(core)"]
    subgraph driver["uc-intg-appletv"]
        ws["WebSocket server<br/>server/ws"]
        mdns["mDNS publish<br/>server/mdns.rs"]
        art["Artwork in memory, own port<br/>artwork/"]
        ctrl["Controller actor<br/>controller/*<br/>sessions, operation mode,<br/>setup, entity state cache"]
        store[("config.json, settings.json,<br/>cache_*.json<br/>config_store.rs")]
        dev["AppleTvActor<br/>one per Apple TV<br/>device/actor/"]
        disc["Discovery<br/>device/discovery.rs"]
    end
    ratv["ratv library<br/>Companion + MRP"]
    atv["Apple TV"]

    mdns -. "driver found" .-> remote
    remote <-- "WebSocket: requests, responses, events" --> ws
    remote -- "GET /artwork/{device}/{name}" --> art
    ws <--> ctrl
    ctrl <--> store
    dev -- "save cache" --> store
    ctrl -- "Connect, Disconnect,<br/>Command, UpdateConfig" --> dev
    dev -- "DeviceEvent:<br/>Changes, Status, Config" --> ctrl
    ctrl -- "setup scan" --> disc
    dev -- "find address" --> disc
    dev -- "images" --> art
    dev <--> ratv
    ratv <--> atv
```

- The controller connects a device when an awake Remote uses one of its entities. It
  disconnects the device when no awake Remote uses it.
- A command also starts a connect. That connection stays until a Remote goes to standby,
  sends `disconnect` or leaves.
- Device actors push changed attributes. The controller compares them with its cache and sends
  `entity_change` events to the Remotes that subscribed to the entity and are not in standby.
- The controller is an actix actor. Each device actor is a Tokio task on the same thread, with no
  actix (`device/actor/ctx.rs`). It handles one message, or the callback of one ended future or
  timer or of one stream item, at a time. It schedules them as actix does: up to 256 queued
  messages, then one pass over its futures and streams, which runs the callbacks of the ended
  futures and of each ready stream item. The table in `ctx.rs` lists the
  rules. A canceled timer never runs its callback. The controller sends with `DeviceAddr`.
- All device actors send their `DeviceEvent`s on one channel, which the controller reads as a
  stream. So they are not in FIFO order with the messages from the Remotes.
- `config.json` holds the devices and pairing keys, `settings.json` the setup options. A
  `cache_<device>.json` file per device holds the app list and the audio outputs.
- `config_store` writes the files on one background thread, so the actors do not wait for the
  disk. `logging` turns the debug log on and off from the setup. `RUST_LOG` overrides it.
- The artwork listener serves images that have no URL, on its own port. They are kept in
  memory only.
- `tools/remote-sim` runs the driver against a simulated Remote for tests.

Stop: at SIGTERM, SIGINT or SIGQUIT (Ctrl-C on Windows), the driver tells each Remote connection
to close with the WebSocket close code 1001. It waits up to 2 s until each connection has queued
its close frame and told the controller that it left. Then it stops the server, which waits up to
3 s for its connections to end. A second signal ends the driver at once.

## Operation mode

The `operation_mode` state machine in `src/controller/mod.rs` (`rust_fsm`). Labels on the arrows
are the inputs. `[timer start]` and `[timer stop]` are the `SetupFlowTimer` and
`CancelSetupFlowTimer` outputs.

```mermaid
stateDiagram-v2
    [*] --> RequireSetup
    RequireSetup --> Running: ConfigurationAvailable
    RequireSetup --> RequireSetup: AbortSetup
    RequireSetup --> SetupFlow: SetupDriverRequest [timer start]
    Running --> SetupFlow: SetupDriverRequest [timer start]
    Running --> RequireSetup: AbortSetup
    SetupFlow --> WaitSetupUserData: RequestUserInput
    SetupFlow --> Running: Successful [timer stop]
    SetupFlow --> SetupError: SetupError [timer stop]
    SetupFlow --> RequireSetup: AbortSetup [timer stop]
    WaitSetupUserData --> SetupFlow: SetupUserData
    WaitSetupUserData --> SetupError: SetupError [timer stop]
    WaitSetupUserData --> RequireSetup: AbortSetup [timer stop]
    SetupError --> Running: ConfigurationAvailable
    SetupError --> RequireSetup: AbortSetup
    SetupError --> SetupFlow: SetupDriverRequest [timer start]
    SetupError --> SetupError: SetupError
```

After an abort or a failed setup, the controller sends `ConfigurationAvailable` again when
devices are configured, so the mode goes back to `Running`. When the setup timer ends
(`UC_SETUP_TIMEOUT`, default 3600 s, 0 turns it off), the setup ends with `SetupError`.

## Setup pages

`SetupState` in `src/controller/handler/setup.rs` is the page that the setup waits for. Input
that is not valid shows the same page again with an error.

```mermaid
stateDiagram-v2
    state "Setup ends: Ok or error" as Done

    [*] --> RestoreChoice: first setup
    [*] --> ConfigMode: reconfigure

    RestoreChoice --> Restore: restore from backup
    RestoreChoice --> Discover: continue

    ConfigMode --> Discover: add, reset
    ConfigMode --> Configure: configure device
    ConfigMode --> Pin: pair again
    ConfigMode --> Backup: backup
    ConfigMode --> Restore: restore
    ConfigMode --> Done: settings, remove

    Discover --> ChooseDevice: Apple TVs found
    Discover --> Done: none found, scan failed
    ChooseDevice --> Pin: pairing started
    Pin --> Done: PIN checked, config saved
    Configure --> Done: config saved
    Restore --> Done: config saved
    Backup --> Done
    Done --> [*]
```

- `Pin` is shown only when pairing could start. A pairing error ends the setup with an error.
- "Pair again" first scans for the configured device. If it is not found, the setup ends with
  an error.
- Every page that changes devices writes `config.json` first. If the write fails, nothing
  changes and the setup ends with an error.
- A first setup through discovery and `reset` replace all devices, but only when an Apple TV
  is paired. Restore always replaces all devices.
- One Remote at a time runs the setup (`setup_owner`). Input from another Remote is refused. When
  the Remote of the setup disconnects, the setup is aborted.
- The first page of a first setup and the `ConfigMode` page also set the debug log and the Siri
  mode. They are saved in `settings.json` at once. A new Siri mode goes to each actor
  (`SiriModeChanged`).
- Discovery (`discovery::scan_apple_tvs`) is a multicast mDNS scan of 3 s. With an IP address,
  that host is asked first. If it does not answer, the multicast scan keeps only the devices
  with that address. The list shows the Apple TVs that are not configured. A first setup
  and `reset` show all.
- Pairing (`pair`) calls ratv `pair` with the endpoints of the found Apple TV. The Apple TV then
  shows a PIN with 4 digits. The driver refuses an empty PIN or one with a non-digit and shows
  the page again. `PinPrompt::finish` sends the PIN to the Apple TV, which checks it. The
  result of an aborted setup is not saved.
- `Configure` links the device to an Apple TV on the network (its ids), and sets an optional IP
  address and the `global_volume` option.
- Backup shows the devices as JSON with `version` 1 (`backup_json`). It holds the pairing keys.
  Restore checks the pasted text strictly (`parse_backup`). Invalid text shows the page again.
  The text is not logged and not shown in the error.
- After the write, the controller changes the devices (`apply_after_save`). A new device gets a
  new actor with empty lists. A device that is paired again or configured keeps its actor and
  gets the new configuration (`UpdateConfig`). A removed device's actor stops and deletes its
  cache file. Restore stops all actors and starts new ones with empty lists.
- Pairing again keeps the key, id and name of the device. A first setup and `reset` keep them
  for the configured device that matches the paired Apple TV (`matching_config`). The entity ids
  then stay the same.

## Device connection

`DeviceStatus` in `src/device/mod.rs`, changed by `AppleTvActor` in `src/device/actor/`.

```mermaid
stateDiagram-v2
    [*] --> Disconnected
    Disconnected --> Connecting: Connect, command, reconnect timer
    Disconnected --> Connecting: new pairing, address or ids while wanted
    Connecting --> Connected: connected
    Connecting --> Connecting: new pairing, address or ids [connect starts again]
    Connecting --> Disconnected: failed, not found [reconnect timer]
    Connecting --> Disconnected: Disconnect
    Connecting --> Connecting: network not ready [retry every 50 ms, up to 3 s]
    Connecting --> AuthError: pairing not valid
    Connected --> Disconnected: Disconnect [waits up to 2 s for a running command]
    Connected --> Disconnected: all protocols closed [reconnect timer]
    Connected --> Connecting: 3 timeouts in 60 s
    Connected --> Connecting: new pairing, address or ids
    AuthError --> Connecting: Connect, or new pairing, address or ids while wanted
    AuthError --> Disconnected: new pairing, address or ids while not wanted
```

- Reconnect timer: 2 s times the number of tries, at most 30 s. The count starts again at a
  `Connect` or a command that comes while the device is disconnected, at a new pairing, address
  or ids, and after a connection that stayed up for 60 s. The timer runs only while the device
  is wanted.
- A reconnect after 3 timeouts, or after a new pairing, address or ids, closes the connection
  first. The status is `Disconnected` for a short time and the entities become unavailable.
- `Connected` can have only one protocol open. The actor tries to connect the missing protocol
  again and keeps the status.
- With the MRP join, Companion connects first and the status becomes `Connected`. MRP connects
  next. Commands wait for MRP for at most 0.5 s. Siri over MRP waits for the end of the join.
  If MRP connects while Companion connects, both are used at once and there is no join.
- After a requested `Disconnect`, the entities keep their state. After a lost connection, they
  become unavailable.
- The actor closes a connection by dropping its ratv `AppleTv`. When the last clone is
  dropped (a running request can hold one), ratv closes the connection cleanly in the
  background, in at most 1 s, while the tokio runtime runs. At driver exit the runtime
  stops, so open connections close without a clean close.
- `AuthError` stays after a `Disconnect`. There is no reconnect until the next `Connect` or a
  new pairing, address or ids. A command in `AuthError` starts no connect and is refused with an
  error.
- While one device is in `AuthError`, the driver device state is `ERROR`.

## Missing protocol

A connect can end with only Companion or only MRP open, and one protocol can close while the
other stays open (`protocol_lost`). The code is in `src/device/actor/connect.rs`.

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

## Entities

`src/entities/` builds the entities of one Apple TV. Each device has every entity of
`EntityKind::all()`: a media player, a remote, a voice assistant, the selects (`SelectKind`) and
the sensors (`SensorKind`).

- `mod.rs`: the entity kinds and ids (`<type>.<key>[.<suffix>]`, the key has 12 characters),
  `definitions` and `attributes`. The controller calls `definitions` for `available_entities`.
  `AppleTvActor::emit` calls `attributes` for the entities that the `Dirty` flags touch.
- `media_player.rs`: definition with features and simple commands, `state`, `attributes`, and
  `command`, which maps a command to an `Action`.
- `remote.rs`: definition with buttons and UI page, `state`, and `command`, which gives a
  `RemoteRun` (actions, repeat, delay). The command names use the media player mapping. Limits:
  repeat 20 (`MAX_REPEAT`), hold 10 s (`MAX_HOLD_MS`), delay 5 s (`MAX_DELAY_MS`), 200 presses in
  a sequence (`MAX_PRESSES`).
- `select.rs`: options, current option, and `command`, which gives a `SelectOp`.
  `device/commands.rs` uses `options`, `current` and `resolve` to find the option to set.
- `sensor.rs`: definition (binary for `IsLive` and `VolumeControl`) and `attributes`. Seven
  sensors show the current option of a select.
- `voice.rs`: definition with the audio format, and the state: `ON` with Siri, `OFF` when
  connected without Siri, else `UNAVAILABLE`.
- `AppleTvActor::parse` (`device/actor/run.rs`) calls the `command` functions. They check the
  parameters without device state. `Planner` in `device/commands.rs` turns each `Action` into
  calls with the device state.

## Entity command

```mermaid
sequenceDiagram
    participant R as Remote
    participant C as Controller
    participant D as AppleTvActor
    participant T as Apple TV (ratv)

    R->>C: entity_command
    C->>D: Command
    D->>D: check parameters and the command list, connect if needed
    D-->>C: Ok or error
    C-->>R: result
    Note over D,T: The command runs in the background,<br/>after the connect and the command before it.
    D->>T: request
    T-->>D: state change (watch channel or event)
    D->>C: DeviceEvent::Changes
    C->>R: entity_change (subscribed Remotes not in standby)
```

- The result tells only that the command was accepted. Errors after the result are only logged.
- Commands run one after the other. A command that waits longer than 10 s for the connect or for
  the command before it is not sent.
- A command for an Apple TV that is not connected starts a connect and waits for it. If the
  command still fails at once because there is no connection, it is answered OK and is not
  sent. The log says why. A pairing that is not valid, a command that is not supported and a
  voice command keep their error.
- A long remote run is a `send_cmd` or a `send_cmd_sequence` with more than one press or a
  hold. `stop_send` or a new command for the device ends the long runs that run or
  wait. The new command then runs. A single command always runs to its end. A voice command
  does not end a run.
- `stop_send`, a command with invalid parameters and an unknown voice command are answered at
  once, before a connect starts. A command that is refused there does not end a run.
- Each device has one command lock (`cmd_lock`). A command takes it at once when the device is
  connected, no other command waits and no command runs. Else it waits for the connect and then
  for the lock, in the order of the commands. A long run holds the lock to its end. A stop ends
  its wait or its run and frees the lock. A stopped run releases held keys.
- The calls of a command are planned when it has the lock, so a toggle sees the result of the
  command before it.
- A command that waits is not sent after a `Disconnect` or a reconnect for a new configuration.
  A command that took the lock while connected counts as running: the `Disconnect` waits for it,
  up to 2 s.
- When nothing of a command was sent when it ran (no connection, or the first call failed
  before it was sent), it keeps the lock, waits 200 ms (`SEND_AGAIN_DELAY`), waits for a new
  connect and is sent once more. This happens only when a new connection can help, the device
  is wanted and less than 10 s (`COMMAND_MAX_WAIT`) have passed since the command came.
- Shuffle and repeat that the app does not list are refused before the result, while MRP is open,
  now playing is known and no other command waits or runs. When nothing plays after Home, there
  is no list: the command is accepted and the error is only logged.
- The controller answers a started `voice_start` itself (`VoiceStarted`), and only then sends
  the assistant events of the session, so the result comes before them. One exception: when the
  device is removed before the answer, the error event of the voice session can come first.

## Siri voice

```mermaid
sequenceDiagram
    participant R as Remote
    participant C as Controller
    participant D as AppleTvActor
    participant T as Apple TV (ratv)

    R->>C: entity_command voice_start (session_id)
    C->>D: VoiceStart (token, event channel)
    D-->>C: answer
    C-->>R: result (VoiceStarted)
    D->>T: start Siri
    D->>C: Ready (event channel)
    C->>R: assistant_event
    R->>C: binary VoiceData (R2AudioChunkMsg)
    C->>D: AudioChunk (token)
    D->>T: audio
    Note over R,D: Audio that comes before the start of Siri waits in a queue.
    R->>C: binary VoiceEnd (empty chunk)
    C->>D: AudioChunk (token)
    D->>T: finish
    D->>C: Finished or Error (event channel)
    C->>R: assistant_event
```

- The WebSocket connection decodes the binary protobuf messages (`handle_binary_message`). The
  audio must be PCM, 16 bit signed, mono, 16 kHz (`VOICE_SAMPLE_RATE`). A `VoiceBegin` with
  another format ends that session at once. `VoiceEnd` sends an empty chunk, the end marker.
- Each session has a token (`VoiceToken`), unique in the driver. The actor knows a session only
  by its token, and sends its assistant events on the channel of the session. Each Remote counts
  its own session ids.
- The controller keeps each session in `voice_sessions`, by token, with its Remote, session id
  and device. `voice_ids` gives the token of the latest session of each Remote connection and
  session id, for the audio. Both entries are made at `voice_start`, before the start goes to
  the actor, so the audio that follows finds the device. Audio of an unknown session is dropped.
- The entry ends with the last assistant event (`Finished` or `Error`), when the `voice_start`
  fails, when the Remote disconnects, and when the device is removed or gets a new actor. In the
  last case the Remote gets an error event (`DEVICE_STOPPED`). It gets the same event when the
  channel of a session closes without an end event.
- A Remote that disconnects aborts its sessions (`VoiceAbort`). A started `voice_start` with the
  session id of a running session of the same Remote ends that session in the controller, and
  aborts it. Its later events are not sent. While that `voice_start` waits for its answer, both
  sessions are known, so the Remote can get an extra end event for that id. This is accepted.
- Assistant events go only to the Remote that started the session, and not while it is in
  standby. Siri shows its answer on the TV. No text or speech goes back to the Remote.
- The actor has one session (`siri`). A new `voice_start` that is accepted replaces it: a
  replaced session that has not started Siri does not start it. The actor keeps the flags of
  each session whose future runs (`siri_running`), so a `VoiceAbort` also finds a session that
  it let go of (end marker, replaced or closed connection). An aborted session does not start
  Siri, or it ends Siri with `finish` before the next audio chunk. Each session sends one end
  event. `voice_start` starts a connect if needed. When no connect runs, it needs a connection
  with the protocol of the Siri mode (`siri_available`), else it fails at once.
- The Siri mode is a driver setting (`SiriMode`): `Auto` uses ratv `start_siri`, `Mrp` uses MRP
  only. The session waits for the connect and the MRP join as described in Device connection.
- ratv allows one Siri session. A session waits up to 15 s (`SIRI_WAIT`) for the one before to
  end (`siri_lock`). Up to 256 chunks (`SIRI_QUEUE`) wait while Siri starts. More are dropped.
- Siri ends at the end marker, when no audio comes for 10 s (`SIRI_AUDIO_TIMEOUT`), when the
  Apple TV ends Siri, or when the session is replaced or aborted. An end marker before any audio
  gives the error "no audio from the Remote".
- A `Disconnect` or a reconnect for a new configuration during the wait before the start gives
  the error `SIRI_CLOSED`. A pairing error gives `PAIRING_INVALID`.

## Browse

- `browse_media` works only for the media player entity. The actor answers from its `Snapshot`
  (`device/browse.rs`), with no request to the Apple TV.
- The root `Apple TV` has two folders: `Apps` (the app list) and `Up Next` (the queue of now
  playing). Up Next items without an id are left out. Another `media_id` gives `NotFound`.
- A page below 1 counts as page 1. The page size is kept in 1 to 100 (`MAX_LIMIT`).
- `search_media` is not supported.
- `play_media` is a media player command and runs in the command queue. `queue:<id>` plays the
  Up Next item at its index (`Call::PlayQueueItem`). `app:<bundle id>`, or a bundle id without
  the prefix, launches the app (`Call::LaunchApp`). The media player says that these ids are
  stable (`StableIdSupport`).

## State changes

- ratv reports changes through watch channels and events. `AppleTvActor` updates its `Snapshot`
  and marks what changed with `Dirty` flags. `emit` builds the attributes of the entities that the
  flags touch and sends them as `DeviceEvent::Changes`.
- The actor also reads the lists of apps, accounts and AirPlay devices every 5 minutes, and reads
  the state again at a `Connect` while it is connected.
- The controller compares the attributes with its cache (`diff`), sends only the changed ones as
  `entity_change` and stores them in the cache (`apply_changes`). The Remote counts on from the
  last position and `media_position_updated_at` while playing with a length (`media_duration`
  above 0), also in standby. The actor sends the position in whole seconds, rounded down. While
  playing, its time is the time at which the Apple TV was at that second, so values in the same
  second give the same pair. A new item also makes the actor send the position, also when no
  position field changed. A position without a time that is sent gets the time of now. A new
  state or length always sends the pair. With the same state and length as the cache (or left
  out), the controller leaves out a pair equal to the cache, and also a position that gives the
  Remote nothing new (`same_position`):
  - Playing with a length (the Remote counts on): a pair with the same start (time minus
    position, up to 1 ms apart) as the cached pair.
  - Not playing, or playing with a length of 0 or no length (live content): the same position,
    with or without a time. While playing, also a pair with the same start.
- After its wake-up the Remote does not count on from an old time: it shows the old position. So
  each send from the cache (the answer of `get_entity_states`, a new subscription, the missed
  states) counts a playing position with a length on to now in whole seconds, and its time by the
  same seconds, at most to the length. The cache keeps the pair of the actor. The counted pair has
  the same start, so the next pair of the actor with that start is not sent. A Remote with
  nothing missed gets the counted pair in the answer to its `get_entity_states` request, which
  the Remote sends after each `connect` and `exit_standby`.
- The answer of `get_entity_states` holds the subscribed entities, or all entities when the Remote
  has no subscriptions. The entities left out of the answer are marked stale.
- A Remote in standby gets no `entity_change`. After the Remote read the entity states, an entity
  with a change that the Remote does not get is marked stale: a change in standby, or a change of
  an entity that it did not subscribe.
- The Remote wakes at `exit_standby`, `connect`, or any request while it is in standby or after
  `disconnect`. Then it gets the current state of each stale subscribed entity once. If the
  request is `get_entity_states`, its answer holds them. The other stale entities are sent when
  the Remote subscribes them.
- Each `entity_change` of a select or sensor has its `state`, if the cache has one: the
  controller adds it from the cache (`add_cached_state`). The first attributes of an entity get
  no added `state`. The state tells only whether the device is connected. It changes seldom, so
  a Remote that lost that event gets the state with the next value.
- A `get_entity_states` request waits while a device that the Remote uses connects
  (`Controller::answer_states`). The actor sends `DeviceEvent::Settled` when a connect has ended
  while a connection is wanted, with or without a connection, after the states of that end. It
  also sends it when a missing protocol connects later. Then the request is answered, or after
  2 seconds at the latest (`STATES_WAIT`). While its request waits, the Remote gets no
  `entity_change` event for a change of a device that it waits for: the answer holds the states.
  A Remote without subscriptions uses no device: its request does not wait. A later request of
  the same Remote waits behind a held one, so that the answers keep their order. The limits are
  listed at `Controller::hold_states`.
- Lists of entity states (the states that the Remote reads, a new subscription and the missed
  states) go out in this order: media players, then remotes, then the other entities. In each
  group: devices in list order, then entity id.
