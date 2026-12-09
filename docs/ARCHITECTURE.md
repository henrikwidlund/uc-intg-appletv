# Architecture

How the driver works. The diagrams show the main paths only. The code is the reference.

## Components

```mermaid
flowchart LR
    remote["Remote Two/3<br/>(core)"]
    subgraph driver["uc-intg-appletv"]
        ws["WebSocket server<br/>server/ws"]
        mdns["mDNS publish<br/>server/mdns.rs"]
        art["Artwork in memory<br/>server/artwork.rs"]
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
- `config.json` holds the devices and pairing keys, `settings.json` the setup options. A
  `cache_<device>.json` file per device holds the app list and the audio outputs.
- `config_store` writes the files on one background thread, so the actors do not wait for the
  disk. `logging` turns the debug log on and off from the setup. `RUST_LOG` overrides it.
- The artwork route serves images that have no URL. They are kept in memory only.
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
- Shuffle and repeat that the app does not list are refused before the result, while MRP is open,
  now playing is known and no other command waits or runs. When nothing plays after Home, there
  is no list: the command is accepted and the error is only logged.
- Voice commands answer through the controller with `DeviceEvent::Accepted`, so the result comes
  before the assistant events. One exception: when the device is removed before the answer, the
  error event of the voice session can come first.

## State changes

- ratv reports changes through watch channels and events. `AppleTvActor` updates its `Snapshot`
  and marks what changed with `Dirty` flags. `emit` builds the attributes of the entities that the
  flags touch and sends them as `DeviceEvent::Changes`.
- The actor also reads the lists of apps, accounts and AirPlay devices every 5 minutes, and reads
  the state again at a `Connect` while it is connected.
- The controller compares the attributes with its cache (`diff`), sends only the changed ones as
  `entity_change` and stores them in the cache (`apply_changes`). A position from the actor is
  always sent, also when it is equal to the cache, with `media_position_updated_at`: the Remote
  counts on from the last position while playing. A new item also makes the actor send the
  position, also when no position field changed.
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
