# remote-sim

`tools/remote-sim` tests the driver with a real Apple TV without a Remote. It starts the driver,
connects to it like a Remote and runs the checks. Run the commands from the root of the
repository.

Contents:

- [Pairings](#pairings)
- [What the tool changes on the Apple TV](#what-the-tool-changes-on-the-apple-tv)
- [Commands and options](#commands-and-options)
- [Build and start](#build-and-start)
- [AirPlay password](#airplay-password)
- [Checks](#checks)
- [Questions on the terminal](#questions-on-the-terminal)
- [Siri checks](#siri-checks)
- [Choose checks](#choose-checks)
- [Stop a run with Ctrl-C or another signal](#stop-a-run-with-ctrl-c-or-another-signal)
- [Results and log](#results-and-log)
- [Checks of the tool](#checks-of-the-tool)

## Pairings

The tool uses two pairings:

- The driver pairing in `config.json`, or in the file of `--config <path>`. `pair-driver` makes
  this file: it runs the setup of the driver and asks for the PIN. An old file is kept as
  `<file>.old-<time>`.
- A second connection with its own pairing in `remote-sim-credentials`, or in the file of
  `--credentials <path>`. It reads the values of the Apple TV to compare them with the driver.
  `pair` pairs it.

Each pairing command adds a paired device on the Apple TV. A run uses the same `--config` and
`--credentials` as the pairing commands.

```shell
cargo run --manifest-path tools/remote-sim/Cargo.toml -- pair-driver 192.168.1.20 # Makes the driver pairing. Asks for the PIN
cargo run --manifest-path tools/remote-sim/Cargo.toml -- pair 192.168.1.20 # Makes the pairing of the second connection. Asks for the PIN
cargo run --manifest-path tools/remote-sim/Cargo.toml -- 192.168.1.20 # Runs the checks
cargo run --manifest-path tools/remote-sim/Cargo.toml -- 192.168.1.20 --port 19191 # Runs the checks, the driver listens on port 19191
cargo run --manifest-path tools/remote-sim/Cargo.toml -- 192.168.1.20 --only quick_wake # Runs only the named check, see Choose checks
cargo run --manifest-path tools/remote-sim/Cargo.toml -- pin-retry 192.168.1.20 # Probes what tvOS does after a wrong PIN
```

`pair-driver --wrong-pin` sends the wrong PIN 0000 two times first. Each time, the PIN page must
show again with an error. Then the run asks for the new PIN that the Apple TV shows.

`pin-retry <address>` probes what tvOS does after a wrong PIN. It starts a pairing and asks for
the PIN that the Apple TV shows, but sends a wrong one. Then it asks what the Apple TV shows, and
starts a new pairing at once, again each second while the Apple TV refuses it, for up to 120 s.
It asks for the new PIN and sends it. The new pairing replaces the file of `--credentials`. The
results go to `test-results/pin-retry-<time>.txt`. For an Apple TV that announces
`Require Password`, it starts no pairing and ends with a text.

## What the tool changes on the Apple TV

- Each pairing command adds a paired device on the Apple TV.
- A run turns the Apple TV off and on, see `--no-power` in [Choose checks](#choose-checks). At
  the end it turns the Apple TV off again if it was off at the start.
- A run changes the playback, the playback speed, the audio language, the subtitles and the app
  in front, and it opens Siri. The volume stays one step lower after the run.
- `--siri-hold` can leave the Apple TV blocked, see [Siri checks](#siri-checks).
- `--wrong-password` sends wrong AirPlay passwords. The Apple TV locks its password check after 7
  wrong passwords, see [AirPlay password](#airplay-password).
- A run that a signal stops does not set back what the stopped check changed, see
  [Stop a run with Ctrl-C or another signal](#stop-a-run-with-ctrl-c-or-another-signal).

## Commands and options

Each command needs the address of the Apple TV.

| Command | What it does |
| --- | --- |
| `<address>` | Runs the checks, see [Checks](#checks). |
| `pair-driver <address>` | Makes the driver pairing in the file of `--config`. |
| `pair <address>` | Makes the pairing of the second connection in the file of `--credentials`. |
| `pin-retry <address>` | Probes what tvOS does after a wrong PIN. |

The column "Use with" names the commands that the usage text of the tool lists for the option.
"run" is the command with only the address.

| Option | Default | Use with | What it does |
| --- | --- | --- | --- |
| `--config <path>` | `config.json` | run, `pair-driver` | The file with the driver pairing. |
| `--credentials <path>` | `remote-sim-credentials` | run, `pair`, `pin-retry` | The file with the pairing of the second connection. |
| `--driver <path>` | not set | run, `pair-driver` | Starts that driver binary and does not build, see [Build and start](#build-and-start). |
| `--no-build` | off | run, `pair-driver` | Starts the driver binary of the repository as it is, see [Build and start](#build-and-start). |
| `--release` | off | run, `pair-driver` | Uses the release profile, see [Build and start](#build-and-start). |
| `--port <port>` | 19190 | run, `pair-driver` | The port that the driver listens on. |
| `--interface <address>` | 127.0.0.1 | run | The address that the driver listens on, see [Build and start](#build-and-start). |
| `--only a,b` | all default steps | run | Runs only these steps, see [Choose checks](#choose-checks). |
| `--skip a,b` | no step | run | Leaves out these steps, see [Choose checks](#choose-checks). |
| `--no-power` | off | run | Skips the checks that turn the Apple TV off, see [Choose checks](#choose-checks). |
| `--siri-hold` | off | run | Sends 1500 ms of silence after the speech instead of 300 ms. It can leave the Apple TV blocked, see [Siri checks](#siri-checks). |
| `--music-url <url>` | not set | run | The `music.apple.com` link that `open_url` opens on the Apple TV. |
| `--song-id <id>` | not set | run | The catalog song id that `apple_music_play` plays through the driver. |
| `--launch-ids a,b` | no id | run | Adds bundle ids to the ones that `launch_unlisted` tries. |
| `--play-pause-app <name>` | Music | run | The app that `play_pause_ways` and `play_pause_home` open, by its name in the source list. Without it they open Music. |
| `--search-address <address>` | not set | run | The address that `setup_search` types into the setup. |
| `--wrong-pin` | off | `pair-driver` | Sends the wrong PIN 0000 two times first. |
| `--wrong-password` | off | `pair-driver`, run with `--only airplay_password` | The only way to send a wrong AirPlay password on purpose, see [AirPlay password](#airplay-password). It cannot be used together with `--wrong-pin`. |

The environment variable `AIRPLAY_PASSWORD` has the AirPlay password of an Apple TV with
`Require Password` on, see [AirPlay password](#airplay-password).

## Build and start

Before each run and before `pair-driver`, remote-sim builds the driver with
`cargo build --locked` (the dev profile) and starts the binary that cargo names. This also works
when `CARGO_TARGET_DIR` is set. A failed build stops the run.

- `--release` builds with `cargo build --release --locked`. The release build takes much longer.
  Use it for a run before a release.
- `--no-build` starts `target/debug/uc-intg-appletv` of the repository as it is, or
  `target/release/uc-intg-appletv` with `--release`, also when `CARGO_TARGET_DIR` is set. If it is
  missing, remote-sim stops. With another target folder, use `--driver <path>`.
- With `--no-build`, or `--driver` with a binary in a target folder of a repository, remote-sim
  warns if the binary may be older than the source.
- `--driver <path>` starts that binary and does not build. It also wins over `--no-build` and
  `--release`. If the file is missing, remote-sim stops.
- If another process uses the port (19190, or `--port`), remote-sim stops before the build.
- `--interface <address>` makes the driver listen on that address instead of 127.0.0.1, and the
  tool connects to it there. For example, to test IPv6:
  `cargo run --manifest-path tools/remote-sim/Cargo.toml -- 192.168.1.20 --interface ::1`.

## AirPlay password

An Apple TV with `Require Password` on in its AirPlay settings shows no PIN: a pairing ends with
its AirPlay password. The tool reads the password from the environment variable
`AIRPLAY_PASSWORD` and never writes it to the terminal, a log or the results file. The driver
does not get the variable. Use a password that is not a common word: the tool searches its logs
for it.

The Apple TV locks its password check after 7 wrong passwords and shows nothing on its screen. So
the tool has guards:

- Only `--wrong-password` sends a wrong password on purpose. It needs `pair-driver` or
  `--only airplay_password`.
- After the first password error of the second connection, the second connection makes no MRP
  connect anymore in that run and uses Companion only. The tool prints a text that names
  `AIRPLAY_PASSWORD`.
- After each check, the tool reads the driver log. A line of a password that the Apple TV did
  not accept, of a locked password check, or of a wrong password in a pairing stops the run: no
  other check starts, the report gets a `STOP` line, and the run counts as failed. The end steps
  `restore_power` and `log` still run. The tool also does not start the driver again after such
  a line. So a wrong or old password in `AIRPLAY_PASSWORD` or in the pairing file costs at most 3
  wrong passwords in one run: 1 of the second connection, and 1 or 2 of the driver.
- In a run with `AIRPLAY_PASSWORD` set, the tool searches the driver log, `sim.log` and the
  results for the password and for the wrong password of `--wrong-password`. The report gets a
  `password_search` line. A found password fails the run, and it is replaced with `***` in the
  results file.
- In every run, the `log` step searches the driver log for each AirPlay password that the
  config files store. A short or common password, for example `1234`, can also be part of a time
  or a port number in the log. Then the step fails though no password was logged.

What the commands do with the password:

- `pair` ends its pairing with the password of `AIRPLAY_PASSWORD` when the Apple TV announces
  `Require Password`, and with the PIN from the terminal when not. Without the variable it
  starts no pairing. A password that the Apple TV does not accept is 1 wrong password.
- `pair-driver` and `wrong_creds` answer the password page, which the driver shows in place of
  the PIN page, with the password of `AIRPLAY_PASSWORD`. Without the variable they abort the
  setup and send nothing. When the password page shows again, the Apple TV did not accept the
  password: they abort the setup and send no other password.
- `pair-driver --wrong-pin` aborts the setup and sends nothing when the password page shows.
- `pair-driver --wrong-password` sends one wrong password first. The password page must show
  again with `The Apple TV did not accept the AirPlay password.`, and the driver log must have
  `wrong AirPlay password 1 of 3`. The tool prints that line, which has the error of the Apple
  TV. Then it sends the password of `AIRPLAY_PASSWORD`. When the Apple TV does not accept that
  one either, it aborts the setup and sends no third password. When the PIN page shows, it
  aborts the setup and sends nothing.

The device test, in this order. Set `AIRPLAY_PASSWORD` to the AirPlay password of the Apple TV
in the terminal first, in a way that keeps it out of the shell history. Turn `Require Password`
on for the first five commands.

```shell
cargo run --manifest-path tools/remote-sim/Cargo.toml -- pair 192.168.1.20 # Only without a valid pairing of the second connection. No PIN is asked. Watch for "Saved the pairing". Sends 0 wrong passwords
cargo run --manifest-path tools/remote-sim/Cargo.toml -- pair-driver 192.168.1.20 # No PIN is asked: the password page is answered. Watch for "Saved the driver pairing". Sends 0 wrong passwords
cargo run --manifest-path tools/remote-sim/Cargo.toml -- 192.168.1.20 --only airplay_password # Watch for PASS airplay_password with "MRP connects" and PASS password_search. Sends 0 wrong passwords
cargo run --manifest-path tools/remote-sim/Cargo.toml -- 192.168.1.20 --only airplay_password --wrong-password # Watch for PASS airplay_password with "the remove page marks the device". The driver sends 1 or 2 wrong passwords
cargo run --manifest-path tools/remote-sim/Cargo.toml -- pair-driver 192.168.1.20 --wrong-password # Watch for the line "wrong AirPlay password 1 of 3" with the error, then "Saved the driver pairing". Sends 1 wrong password
cargo run --manifest-path tools/remote-sim/Cargo.toml -- 192.168.1.20 --only airplay_password_setting # Start with Require Password off. Change the setting only on a cue. Watch for PASS with notes 1 to 8. Sends 0 wrong passwords
cargo run --manifest-path tools/remote-sim/Cargo.toml -- 192.168.1.20 --only home_only_access # Start with Allow Access on Everyone. Change the setting only on a cue. Watch for PASS with notes 1 to 6. Makes no pairing
```

These counts hold only when `AIRPLAY_PASSWORD` has the password of the Apple TV. Each pairing
command adds a paired device on the Apple TV.

## Checks

Before the run, start music with more than one song, for example an album in the Music app. The
checks up to `item_position` use it. Then the run asks once for a movie with chapters and more
than one audio or subtitle language in the Apple TV app.

### Steps in run order

The column "Runs" says when a step runs:

- default: in a run without `--only`, or when `--only` names it.
- base: in every run, also with `--only`, because the other checks need it.
- end: at the end of every run, also with `--only`.
- `--only`: only when `--only` names it.

`--skip` leaves out a step of each kind, see [Choose checks](#choose-checks).

The column "Person" says what a person does:

- asks: the step asks on the terminal, see [Questions on the terminal](#questions-on-the-terminal).
- asks when needed: the step asks only in some cases.
- prepare: a person starts the content before the run.
- no: no person is needed.
- An empty cell: this text does not say it.

| Step | Runs | Person | What it checks |
| --- | --- | --- | --- |
| `metadata` | default | | The driver gives its version and its metadata, with the driver id and a setup schema. |
| `setup_input` | default | | A text that is not an address on the address page of the setup shows the page again. |
| `setup` | base | | The first setup with the pairing of `--config`, through a restore. |
| `entities` | base | | The driver has the expected entities and no other, each with a valid id and a name. |
| `states` | base | | The media player gets available, and the second connection starts and does not push the driver out. |
| `position_sends` | default | | The number of position sends at the start and with no action. |
| `values` | default | | The values of the driver match the second connection. |
| `remote_ui` | default | | The remote entity has its features, simple commands, UI pages and button mapping. |
| `standby` | default | | A standby and a wake of the Remote, and a command while the Remote sleeps. |
| `remote_wake` | default | | A new Remote connection gets the states at once. |
| `quick_wake` | default | | Standby and wake events with short gaps end in one connect. |
| `remote_commands` | default | | `send_cmd` with repeat, delay and hold, the stop of a run, `send_cmd_sequence`, an unknown command and toggle. |
| `simple_commands` | default | | The navigation commands of the media player answer OK. |
| `app_select` | default | | The app select opens an app, and an unknown app is refused in the log. |
| `volume` | default | | volume_down lowers the volume. |
| `item_position` | default | asks when needed | Each new item comes with a position and a new position time. |
| `playback` | default | | Pause, play, play_pause, seek, skip back, fast forward and the speed, with a movie. |
| `languages` | default | | Each audio language and each subtitle option of the video can be chosen. |
| `artwork` | default | | The media player has an image for the video, and the image can be fetched. |
| `wake_command` | default | | play_pause right after a wake of the Remote runs once and does not clear now playing. |
| `wake_artwork` | default | | The image shows again after a standby and a wake. |
| `wake_flicker` | default | | A standby and a wake do not clear or change the item. |
| `screensaver_play` | default | | play_pause in the screensaver with a paused video. |
| `speed` | default | asks when needed | Playback speeds set on the Apple TV. |
| `unlisted` | default | asks when needed | Shuffle, repeat and rates that the playing app does not list. |
| `features` | default | | The media player lists only the features that the Apple TV reports. |
| `home_playing` | default | | Home while an app plays: the driver shows what the Apple TV shows after it. |
| `wake_home` | default | | No old item after a wake onto the Home Screen. |
| `sleep_clear` | default | | The driver clears the item after a sleep and a wake of the Apple TV. |
| `home_source` | default | | Home while an app plays clears the source, and Music plays after the check opens it. |
| `suspended_wake` | default | | A standby and a wake that the driver reads at once after it was stopped. |
| `third_party` | `--only` | asks | App and title of a YouTube video, and the source after a change to Settings. |
| `siri_wake` | default | asks | Siri at a wake of the Remote. |
| `siri_direct` | default | asks | The same Siri audio without the driver, to compare. |
| `siri_cases` | default | asks | Siri sessions that end in unusual ways. |
| `siri_suspended` | default | asks | Siri after a standby and a wake that the driver reads at once. |
| `siri_asleep` | default | asks | Siri on a sleeping Apple TV. |
| `power` | default | | `off`, on by Home, and `toggle` of the media player. |
| `browse` | default | | Browse of the top level, the apps and Up Next. |
| `abort_setup` | default | | Commands work during a setup and after its abort. |
| `configure` | default | | A change of the `global_volume` option is saved. |
| `backup_restore` | default | | A backup can be restored, and the entities stay the same. |
| `unsubscribe_all` | default | | The driver disconnects without subscriptions and connects again with one. |
| `driver_restart` | default | | The driver ends by itself after SIGTERM. |
| `debug_log` | default | | The log level setting of the setup. |
| `config_file` | default | | `config.json` has its fields and mode 600, and the cache file of the device is there. |
| `broken_config` | default | | With a `config.json` that it cannot read, the driver runs and moves the file away. |
| `atv_restart` | `--only` | asks | The reconnect after a restart of the Apple TV. |
| `conn_lost` | `--only` | asks | The loss of the network of the Apple TV. |
| `wrong_creds` | `--only` | asks | A wrong secret key, and a new pairing of the device. |
| `hold` | `--only` | asks | Press-and-hold on the Apple TV. |
| `hold_lost` | `--only` | asks | A hold while the network of this computer is cut. |
| `hold_media_player` | `--only` | | Press-and-hold over the media player. |
| `standby_run` | `--only` | asks | A standby of the Remote stops a long run of the remote entity. |
| `unreachable` | `--only` | asks | Commands while the network of this computer is cut. |
| `key_up_standby` | `--only` | no | Which lone ends of a key or seek hold wake the Apple TV. |
| `key_up_awake` | `--only` | asks | A lone key up of Menu and of Home on an awake Apple TV. |
| `hold_pace` | `--only` | | The pause after each skip of a held skip button. No pass rule. |
| `skip_ways` | `--only` | | Skips as the first command after a pause. No pass rule. |
| `open_url` | `--only` | asks | How the Companion `open_url` call can play an Apple Music album. No pass rule. |
| `captions_toggle` | `--only` | | `CAPTIONS_TOGGLE` changes the captions of the video. |
| `app_icons` | `--only` | | Each app with its image over the Companion app details call. |
| `icon_fallback` | `--only` | prepare | The app icon of the driver for an item without artwork. |
| `launch_unlisted` | `--only` | asks | Whether the Apple TV opens an app that its app list does not have. |
| `now_playing_fields` | `--only` | prepare | The now playing fields that the driver does not show. |
| `channel_fields` | `--only` | asks | All now playing fields of the channels of a live TV app. No pass rule. |
| `wake_image` | `--only` | prepare | Title and image of a paused item around a sleep of the Apple TV. |
| `play_pause_ways` | `--only` | prepare | `play_pause` and `PLAY_PAUSE_KEY` after a change of the app. No pass rule. |
| `play_pause_home` | `--only` | prepare | `PLAY_PAUSE_KEY` and `play_pause` on the Home Screen. No pass rule. |
| `play_pause_reconnect` | `--only` | prepare | What a new connection sees of a paused item. No pass rule. |
| `mute_key` | `--only` | asks | What the Mute key does. No pass rule. |
| `setup_search` | `--only` | | The setup search with a typed address. |
| `siri_remote_wake` | `--only` | asks | Siri like a voice button that wakes the Remote. |
| `airplay_password` | `--only` | | The driver with the stored AirPlay password, and with a wrong one only with `--wrong-password`. |
| `airplay_password_setting` | `--only` | asks | The driver follows the `Require Password` setting. |
| `home_only_access` | `--only` | asks | The driver follows the `Allow Access` setting. |
| `apple_music_play` | `--only` | asks | `play_media` with `am:song:<id>` plays one catalog song through the driver. |
| `restore_power` | end | | Turns the Apple TV off again if it was off at the start. |
| `log` | end | | The driver log has no secret key, no stored password, no ERROR line and no panic. |

### Rules for all checks

- When the second connection shows the Home Screen and nothing plays, the checks accept a cleared
  title and source on the driver. A cleared source is also accepted when the second connection
  has no title and does not play. `standby` requires more, see its entry.
- If MRP or Companion of the second connection is closed, checks that need content (`playback`,
  `item_position`, `languages`, `artwork`, `wake_command`, `wake_artwork`, `wake_flicker`,
  `screensaver_play`, `speed`, `unlisted`, `features`, `home_playing`, `wake_home`,
  `sleep_clear`, `home_source`) and `third_party` turn the Apple TV on and open the second
  connection again. If the new connection fails, `screensaver_play`, `speed`, `unlisted`,
  `features` and `third_party` skip, and the other checks add a note to the result and compare
  less. Other errors fail the check.
  `power`, `siri_wake` and `siri_direct` do not open the second connection again: they need its
  Companion connection, which stays open in standby.
- While MRP of the second connection is closed, a check does not compare the playback state, the
  rate, now playing and the volume with it. The result then has the note "the second connection
  has no MRP".
- A full connect of the driver means that Companion and MRP are open. A connect with one
  protocol does not count.

### Checks in detail

The entries are in run order. Not every step has an entry: for a step without one, see its row in
[Steps in run order](#steps-in-run-order).

- `position_sends` runs right after `states`. It counts the media player events with
  `media_position_updated_at` (position sends).
  - Start: from the driver start until 3 s after the driver log shows the full connect: at most
    3 sends, and at most 1 with nothing new. Without a full connect in 30 s, the step goes on and
    its result says so.
  - Then it listens 10 s with no action: at most 1 send while the media player does not play, at
    most 2 while it plays, and none with nothing new.
  - If the media player is `PLAYING` or `PAUSED`, it sends PAUSE or PLAY, waits 3 s and listens
    10 s more with the same limits for the other state. Then it sets the state back. With
    nothing playing, this part is skipped.
  - Nothing new: the same time and position as the send before it, or the same state and length
    and, while `PLAYING` with a length, the same start (time minus position, within 1 ms); else
    the same position, or while `PLAYING` the same start.
  - A failure lists each send with its time after the window start, position, time, state and
    length.
- `standby` sends a standby and a wake of the Remote. When the second connection shows the Home
  Screen and nothing plays, it requires title, image and source cleared. It also presses Home
  while the Remote sleeps: the driver must connect. Then it sends standby again and reports
  whether the connection closes within 5 s. This part never fails.
- `quick_wake` sends standby and wake events with gaps of 0 to 500 ms, so a standby comes while
  the driver connects and a wake comes while the old connection closes. After the last wake the
  driver must connect once, log no driver line at level WARN or ERROR and no closed connection,
  show the media player as available and agree with the second connection if there is one. A
  failed or partial connect logs at WARN. It also needs the driver line that it disconnects
  after the last standby of the burst.
- `volume` sends only volume_down, one time, so it cannot raise the volume. The driver must show
  a lower volume within 5 s. The volume stays one step lower after the run. volume_up is not
  tested. It skips without a command if the driver shows no volume control, if the volume is 0,
  or if the second connection shows that the Apple TV has no volume level (HDMI CEC).
- `item_position` sends `next` two times. Each `entity_change` of the media player with the new
  title must have `media_position` and a new `media_position_updated_at`, also when the position
  is the same as before, for example 0. If the playing app has no next item, it asks you to start
  music with more than one song. It skips if no new title shows within 15 s.
- `wake_flicker` sends standby and wake while the video plays and while it is paused. It fails
  if the driver clears the item or changes its fields, or if an `entity_change` in the 3 s after
  the connect sets `media_position` to 0 (position before the standby more than 5 s) or
  `media_duration` to 0 while a title shows. The result names the app that played. It also
  compares the position of the driver (position plus the time since its update) with the
  position of the second connection while the video plays, after the wake and after a wake with
  no standby before it. A difference over 1 s fails.
- `screensaver_play` pauses the video, sends SCREENSAVER and waits until the second connection
  sees the screensaver. Then it sends play_pause. The video must play on the driver and the Apple
  TV, still play 3 s later without the screensaver, and the driver must send play_pause once and
  must not clear now playing. It needs MRP and Companion of the second connection, and skips
  without them or if no screensaver shows within 5 s. If the screensaver still shows at the end,
  it presses BACK once.
- `unlisted` needs an app that lists commands, but not shuffle or not repeat. The Apple TV app on
  tvOS 27.2.1 is such an app. If the playing app lists both or no commands, it asks you to start a
  video in the Apple TV app. It sends the shuffle and repeat commands that the app does not list.
  The driver must answer OK in less than 500 ms and log "The app does not support shuffle" (or
  repeat), and the modes on the Apple TV must not change. If the app does not list rate 1.5, the
  second connection tries to set it: ratv must refuse it in less than 500 ms with `NotListed`,
  and the rate must not change.
- `features` checks that the media player lists only the volume, mute, shuffle and repeat
  features that the Apple TV reports. It needs music with a next item. It compares the features
  in the entity list with the volume state and the command list of the second connection: with
  volume control, `volume_up_down` and `mute_toggle`; `volume` only with the `ABSOLUTE`
  capability; `mute` and `unmute` only with `MUTE`; `shuffle` and `repeat` only when the app lists
  them. Without volume control, none of the five volume features. A value that is not known (no
  volume control state, no capabilities, an empty command list) is not compared: the driver keeps
  the feature then. It compares at the start, after a `next` that it sends, and after a sleep and
  a wake that it sends (`off`, then `on`, skipped with `--no-power`). Each compare waits up to 5 s
  for a match, 20 s after the wake. A second Remote connection gets the new definitions
  (`entity_available`). The result logs each command and each change of the features with its
  time, the number of definitions per item, and the number of `media player features` lines of
  the driver before and in the step.
- `wake_home` pauses the video and presses Home. Then it checks that the driver shows no old item
  after a wake onto the Home Screen.
- `sleep_clear` pauses the video, sends `off` and waits up to 180 s until the second connection
  shows the Apple TV asleep. Then it sends `on`. The driver must log the wake clear and the state
  read after the wake, clear the title and keep it cleared for 3 s. PLAY must bring the title
  back. Then it pauses the video and presses Home: with nothing playing on the Home Screen, the
  driver must show no artist and no album. At the end it opens the app again. It needs the
  Companion connection of the second connection, and skips with `--no-power`.
- `home_source` presses Home while an app plays. Within 10 s the driver must show no source and
  nothing playing, and the second connection must not keep an app without a title. An app that
  keeps playing or keeps a paused item with a title on the Home Screen skips the check. Then it
  opens Music and sends PLAY: the driver must show Music playing within 15 s. If Music does not
  play, that part is skipped. At the end it pauses and presses Home.
- `suspended_wake` stops the driver with SIGSTOP, like a Remote in standby. Unix only. The
  steps:
  1. It presses Home and waits 6 s after its last request, longer than the 5 s request timeout of
     ratv: a request that is open at the stop would end with a timeout when the driver runs
     again.
  2. It stops the driver with SIGSTOP and sends standby, wake and a `send_cmd` with `repeat`
     while the driver is stopped. The driver stays stopped for 8 s: the library closes a
     WebSocket connection after 40 s without data. The short stop keeps the connection to the
     Apple TV open; a long standby needs a real Remote.
  3. After SIGCONT the answer must be OK and the run must start and must not stop or fail.
  4. The driver must log that it found the standby with its end
     (`standby ended before it was seen, ending the runs that send`), or that it disconnects
     when it read the standby before the wake. Then it must keep the connection for the wake
     (`connect asked: reading the state again`, or `connect asked: a read of the state runs`),
     with no closed connection, no new connect and no line at level WARN or ERROR. The pass text
     says which of the two lines came.
  5. Then it starts a `send_cmd` with `repeat` of Right, stops the driver 1.5 s later, between
     two presses, and sends standby and wake with no command, because each new command stops a
     run.
  6. When the driver found the standby with its end, it must log `send_cmd stopped`.
- `third_party` asks you to open YouTube and start a video. It checks that the driver shows its
  app and title. Then it pauses the video, opens Settings and checks that the source stays
  Settings until 4.5 s after the command.
- `siri_wake` tests Siri at wake. Siri over MRP gave no answer on tvOS 27.2.1 in tests; the
  driver starts Siri over Companion.
- `siri_direct` sends the same audio to Siri through ratv directly, without the driver. This
  compares Siri with and without the driver.
- `siri_cases` runs Siri sessions that end in unusual ways: a long phrase, the end before the
  ready event, a second session start, a standby, and a closed Remote connection right after the
  audio. The audio has 300 ms of silence after the speech, also with `--siri-hold`. Then it asks
  once whether the TV is left in Siri.
- `siri_suspended` is `suspended_wake` with a `voice_start` in place of the command. The Siri
  session must go on to the end.
- `siri_asleep` tests Siri on a sleeping Apple TV. It sends `on` when the Apple TV is off, then
  `off`, and waits up to 180 s until the second connection shows the Apple TV asleep. Then it
  starts a voice session without a standby of the Remote, waits up to 30 s for `ready` and sends
  the same audio as `siri_wake`. `ready` must come before the Apple TV is awake, so the audio is
  sent while the Apple TV wakes. The driver must wake the Apple TV: the check fails when the
  driver log has no line `Apple TV is asleep, waking it`, or when `ready` comes after the line
  `Apple TV is awake after`. It writes each action with its time, and the result has the time to
  `ready`. It needs the Companion connection of the second connection, and skips with
  `--no-power`.
- `browse` browses the top level, the apps (also page 2 with 3 items) and Up Next. The top level
  has `Apple Music` only when `apple_music.json` is in the config folder of the driver. The
  run starts the driver with a new empty config folder, so the step expects the top level
  without it.
- `unsubscribe_all` ends all subscriptions: the driver must disconnect, and connect again after a
  new subscription.
- `driver_restart` stops the driver with SIGTERM: it must end by itself with exit code 0.
- `debug_log` starts the driver without `RUST_LOG`. The driver never gets `UC_LOG_LEVEL` of the
  caller. With _Change the log level_ in the setup it chooses _Debug for this driver only_ and
  checks that the driver and ratv write debug lines. At the end it sets `log_level.json` back,
  also after a failure, and starts the driver with `RUST_LOG` again.
- `atv_restart` asks you to restart the Apple TV and measures the reconnect. After the driver
  logs the closed connection, it presses Home: the answer must be OK and the driver must log that
  the Apple TV is not connected.
- `conn_lost` waits until the driver connection has been up for 32 s, so its loss counts as the
  loss of a stable connection. Then it asks you to cut the network of the Apple TV and keep it
  cut. It waits up to 90 s for the closed line and up to 30 s for the reconnect to fail, then
  asks you to connect the network again. No entity may be unavailable before a connect failed,
  and the driver must connect again with both protocols.
- `wrong_creds` starts the driver with a wrong secret key in its copy of `config.json`. The
  Apple TV must reject it: the driver logs that the pairing is not valid once, tries no new
  connect for 20 s, answers a command with code 503 and `DEVICE_UNAUTHORIZED`, and the remove
  page marks the device with `Pair again`. Then it pairs the device again through
  `Pair a device again`: type the PIN that the Apple TV shows. The device must connect with the
  same entities. After a failure it sets the file back. When the driver shows the password page
  in place of the PIN page, it sends the password of `AIRPLAY_PASSWORD`, see
  [AirPlay password](#airplay-password).
- `hold` tests press-and-hold on the Apple TV. It holds Back, the Play/Pause key, the arrows,
  Home and Select, and asks you whether Control Center and the context menu are open. Then it
  opens the app that played at the start again, holds skip forward, and holds fast forward into
  a standby of the Remote. At the start it asks you for an item that can skip, for example a
  movie in the Apple TV app or a song in the Music app, not live TV. It needs
  `UC_PRESS_AND_HOLD=1`.
- `hold_lost` holds Down and asks you to cut the network of this computer, and later to connect
  it again. With another remote you move the focus to the top and say whether it stays there. It
  needs `UC_PRESS_AND_HOLD=1`.
- `hold_media_player` tests press-and-hold over the media player. It holds Down, volume down
  and, while content plays, fast forward. The driver must run each hold once, and the Apple TV
  must not seek after the release. Volume up is not held, so the volume stays lower after the
  run. It needs `UC_PRESS_AND_HOLD=1`.
- `standby_run` sends the standby of the Remote while a long run of the remote entity is
  active: a `send_cmd` with `hold` of Down, a `send_cmd` with `repeat` and a `send_cmd_sequence`.
  The driver must stop each run within 1.5 s. After the hold it asks whether the focus stands
  still.
- `unreachable` asks you to cut the network of this computer and sends Up each few seconds. A
  command after the closed line must get the answer OK within 1 s, and the driver must log why it
  is not sent. Then it asks you to connect the network again: the command must work.
- `key_up_standby` turns the Apple TV off and sends a lone end of each key and seek hold over the
  second connection. Only the key ups of Menu and Home may wake the Apple TV. No person is
  needed. It skips with `--no-power`.
- `key_up_awake` sends a lone key up of Menu and of Home over the second connection, with Music
  paused and on the Home Screen. After each one it asks whether the screen stayed the same.
- `hold_pace` measures the pause after each skip of a held skip button. It does not need
  `UC_PRESS_AND_HOLD`: it sends the skips over its second connection. For each pause in
  `PACE_PAUSES_MS` it seeks to 30 s, waits until the position shows it and 4 s more, sends 6
  skips forward with that pause, and watches the position for 3 s. The note gives, for each
  pause, the skips the position shows, the time of the calls and the time of the last position
  jump after the last call. It needs a video of at least about 2 minutes and has no pass rule.
- `skip_ways` probes skips as the first command after a pause from playing. For each round it
  plays, pauses, tries the way, then sends one MRP skip. The rounds: an MRP skip, `SKIP_FORWARD`
  of the driver (it seeks while paused), 3 of them 200 ms apart like a held button, 10 MRP skips
  2 s apart and one 4 s later, and the driver skip again right after that. Each play logs the
  jump from the last paused position, which shows moves that the position report did not show.
  It starts where the video is, so it does not land in a promo before the show. It needs about
  7 minutes of video left with a 10 s skip, more with a longer skip. The second connection sends
  plain skips, also while paused; only the driver rounds seek. It has no pass rule.
- `open_url` checks how the Companion `open_url` call can play an Apple Music album
  ([ADR 0026](../../docs/adr/0026-the-driver-browses-the-apple-music-library-with-the-rest-api.md)).
  It sends the `--music-url` link over the second connection, for example the share link of an
  album from the Music app. Then it sends the Select key every 2 s, at most 4 times, until a new
  item plays. It logs each key and each change of the playback state, app and title, with the
  time. A Select before the page of the album shows can press another item on the screen. At the
  end it asks whether the album plays from track 1, then pauses. It has no pass rule. Without
  `--music-url` it skips.
- `captions_toggle` checks that `CAPTIONS_TOGGLE` of the remote entity changes the captions of
  the video that plays. It reads the caption state over the second connection, sends the command
  through the driver and waits up to 5 s for the other state. Then it sends the command again
  and waits for the first state. It logs each command with its time. It skips when the Apple TV
  reports no caption state.
- `app_icons` reads each app with its image over the Companion app details call of the second
  connection. It logs each call with its time and the bundle id, name, image size, type and
  genre of the app. It saves each image as `<bundle id>.png` in `test-results/app-icons/`. Then
  it notes the bundle ids that only this walk or only the app list of the driver has. It passes
  when at least one image came. It changes nothing on the Apple TV.
- `icon_fallback` checks the app icon of the driver. Start an item without artwork first, for
  example a live TV channel of an app that sends no image. It passes when the media player shows
  an image that the driver serves, the driver log names the app icon as the newest image, and a
  GET of the URL returns an image. It skips when nothing plays, the item has artwork on the
  Apple TV, or the second connection has no MRP. It changes nothing on the Apple TV.
- `launch_unlisted` shows whether the Apple TV opens an app that its app list does not have. For
  each of some bundle ids that may be system apps, and each id of `--launch-ids`, that is not in
  the app list, it sends the launch over the second connection, asks if an app opened, and
  presses Home. Its result names the ids that opened.
- `now_playing_fields` shows the now playing fields that the Apple TV gives and that the driver
  does not show, for example the radio station and the like state. It also shows the album
  artist and the composer, which the driver shows only for some items without an artist. Play an
  item in the app to check first, then run it. Run it again for each app. It reads now playing
  over the second connection one time. It logs one line for each field that is set, with the
  bundle id of the app and the title of the item, and one line with the fields that are not set.
  It passes when now playing has an item. It skips when nothing plays or the second connection
  has no MRP. It changes nothing on the Apple TV.
- `channel_fields` shows all now playing fields of the channels of a live TV app, to see what
  tells two programs with the same title apart. Open a channel in the app first, then run it. It
  takes commands from the terminal: `u` + Enter sends `channel_up` and `d` + Enter sends
  `channel_down` of the media player through the driver, Enter reads again, `q` + Enter ends the
  check. After each command it waits 3 s, reads now playing over the second connection and logs
  it, with the size of the image data in place of the data. It logs each command with its time.
  It has no pass rule.
- `wake_image` shows the title and the image of a paused item around a sleep of the Apple TV.
  Play an item with an image first, for example a song, then run it. It pauses the item, sends
  `off`, lets the Remote sleep and wake, sends `on`, and lets the Remote sleep and wake again.
  After each step it logs the state, the title and the image of the media player. It fails if
  the title of the item is shown at the end without an image. It skips with `--no-power`.
- `play_pause_ways` shows what `play_pause` of the media player (a media command) and
  `PLAY_PAUSE_KEY` of the remote entity (a key) do right after a change of the app, and on the
  Home Screen. Play something in an app other than Music first, then run it. For each of the two
  it opens that app, opens Music and sends the command up to 3 times until Music plays, then
  sends `PAUSE` and `HOME` and the command one more time. To see what `play_pause` does while
  nothing plays, close Music in the app switcher before the run. After each step it logs the
  state, the app and the title of the second connection. It has no pass rule.
- `play_pause_home` shows what `PLAY_PAUSE_KEY` and `play_pause` do on the Home Screen while
  nothing plays. Close Music in the app switcher and play something in another app first. It
  opens that app, opens Music and sends `HOME`. It skips when something plays after Music
  opened. Then it sends the key 3 times and the media command 3 times, and stops when something
  plays. It has no pass rule.
- `play_pause_reconnect` shows what a new connection sees of a paused item on the Home Screen.
  Play something first, for example in a third-party app. It sends `PAUSE` and `HOME`, opens a
  new second connection and starts the driver again. Then it sends `play_pause` and, if nothing
  plays after it, `PLAY_PAUSE_KEY`. After each step it logs the state, the app and the title of
  the second connection and of the media player. It has no pass rule.
- `mute_key` shows what the Mute key does, for example while HDMI-CEC controls the volume. Play
  an item with sound first. As a control, it sends `mute` and `unmute` of the media player
  through the driver. Then it sends `mute_toggle` two times through the driver, and presses the
  Mute key two times over the second connection. After each command it logs the volume state
  that the Apple TV reports, and asks whether the sound plays now: yes when it plays, no when it
  is off. Last, it checks the first `mute_toggle` on a new connection: it sends `enter_standby`,
  so the driver closes its connection, then `exit_standby` and `mute_toggle` at once, and one
  more `mute_toggle`. For both it logs the calls that the driver planned, and how long the
  driver waited for the volume capabilities, from the driver log, and asks about the sound. It
  logs each command with its time. It has no pass rule. It can leave the sound off: turn it on
  with your own remote then.
- `setup_search` checks the setup search with a typed address. It types the address of
  `--search-address <address>` into the setup, for example an IPv6 address of the Apple TV. The
  driver must find the Apple TV with a query to that address, without a scan of the network. It
  notes the time from the address to the next setup page, then aborts the setup. The next page
  can be the PIN page, so the Apple TV can show a PIN for a moment, or the page for the AirPlay
  password. It skips without `--search-address`.
- `siri_remote_wake` tests Siri like a voice button that wakes the Remote.
  The Apple TV sleeps, the Remote is in standby and the driver has no connection to the Apple
  TV. Each try starts 5 s after the driver closed its connection, when tvOS can ignore the first
  wake. Try 1 sends `exit_standby` and `voice_start` at once: the driver must connect, wake the
  Apple TV (`Apple TV is asleep, waking it`), send `ready` before the Apple TV is awake, and
  Siri must take the audio that is sent during the wake, as in `siri_asleep`. Try 2 has the same
  start and sends the end 1.5 s after `voice_start`, with no audio, like a button that is let go
  during the wake. Try 2 has no pass rule: the result has whether the Apple TV woke, the events
  and the driver lines of the session, and it asks you whether Siri is open. It writes each
  action with its time. It skips with `--no-power`. Run it again when try 1 ends with
  `Apple TV did not wake up in time for Siri` and the Apple TV wakes later: the driver waits for
  one more wake, and this run needed two.
- `airplay_password` starts the driver with the password of `AIRPLAY_PASSWORD` in its copy of
  `config.json`: MRP must connect, and the driver must log no password line. It makes no
  pairing. Only with `--wrong-password`, and only after that step passed, it starts the driver
  with a wrong password in that copy. The driver sends 1 wrong password, or 2 when one connect
  sends it twice; the start text names both numbers and the lock after 7. Then the driver must
  log one password error with `AirPlay password not accepted`: one line at WARN, or in the MRP
  join the WARN line `MRP did not connect` and one line at INFO. The media player must stay
  available, and the remove page must mark the device with `AirPlay password needed`. Then it
  sends a standby and a wake of the Remote: the driver must connect without MRP and log no new
  password line, and the mark must stay. At the end, also after a failure, it sets the file
  back. It logs each action with its time and skips without `AIRPLAY_PASSWORD`.
- `airplay_password_setting` checks that the driver follows the `Require Password` setting. It
  lets the driver connect without a password while the Apple TV requires one, and its start
  text says so. A person changes the setting on the Apple TV, only on a cue of the tool, because
  no command can do it. The tool sends each standby and wake of the Remote and each setup step
  itself, and logs each action with its time. It starts the driver with a copy of `config.json`
  without the password and sets the file back at the end, also after a failure. A run with
  `--only airplay_password_setting` also gives the driver no stored password in its start steps,
  so a run that starts with the setting on and another password sends no wrong one. The second
  connection uses Companion only from the start of this check to the end of the run. It sends no
  wrong password when the Apple TV gets the password of `AIRPLAY_PASSWORD` at each cue. The
  steps, each with a note in the result:
  1. Cue: the setting is off. The driver starts without a stored password: MRP must connect, and
     the device has no mark.
  2. Cue: turn the setting on, with the password of `AIRPLAY_PASSWORD`. The note says whether
     the open MRP connection stayed.
  3. A standby and a wake: the driver must log one line of a needed password
     (`AirPlay password needed`), stay connected without MRP, and the remove page must mark the
     device.
  4. Cue: turn the setting off. A standby and a wake: MRP must connect, and the mark must end.
  5. Cue: turn the setting on again, with the same password. A standby and a wake: as step 3.
  6. The tool stores the password with `Configure a device`: the page must have the password
     field and `The Apple TV asks for an AirPlay password.`, MRP must connect at once, and the
     mark must end.
  7. Cue: turn the setting off. The note says whether the open MRP connection stayed.
  8. A standby and a wake: MRP must connect again with the password stored.

  A note also says which kinds of characters the password has, not the password. It skips
  without a terminal or without `AIRPLAY_PASSWORD`. After a failure, check the setting on the
  Apple TV by hand.
- `home_only_access` checks that the driver follows the `Allow Access` setting. A person changes
  the setting on the Apple TV, only on a cue of the tool, because no command can do it. The tool
  sends each standby and wake of the Remote and each setup step itself, and logs each action
  with its time. It sends no PIN and no password, and makes no new pairing. The second
  connection uses Companion only from the start of this check to the end of the run. The steps,
  each with a note in the result:
  1. Cue: the setting is `Everyone`. A standby and a wake: MRP must connect, and the device has
     no mark.
  2. Cue: set `Only People Sharing This Home`. The note says whether the open MRP connection
     stayed.
  3. A standby and a wake: the driver must log one line of the refusal, stay connected without
     MRP, the remove page must mark the device with `Change Allow Access on the Apple TV`, and
     the page of `Configure a device` must have the text of the mark.
  4. A second standby and wake: as step 3.
  5. `Pair a device again`: the setup must end with `AUTHORIZATION_ERROR` and without a PIN page
     or a password page, and the driver must log that the pairing was not started.
  6. Cue: set `Everyone`. A standby and a wake: MRP must connect, and the mark must end.

  It skips without a terminal. After a failure, check the setting on the Apple TV by hand.
- `apple_music_play` checks that `play_media` with `am:song:<--song-id>` plays one catalog song
  through the driver, with no developer token. It sends the command, logs it and its answer with
  the time, and logs each change of the playback state, app and title until a new item plays,
  for up to 8 s. Then it asks whether the song plays with the same app on the screen, and pauses
  over the second connection. It fails when `play_media` does not answer with code 200, or when
  the owner answers No. Without `--song-id` it skips. It replaces the queue of the Music app, so
  it runs only with `--only`.
- `log` reads the whole driver log. It fails when:
  - the log has the secret key of a pairing in the `config.json` of the driver or in the file
    of `--config`. It searches for the first 24 characters of each key, and it also fails when
    it finds no key to search for.
  - the log has an AirPlay password that these files store, see
    [AirPlay password](#airplay-password).
  - the log has a line at level ERROR. The line of the file that `broken_config` makes the
    driver move does not count.
  - the driver panicked.

  It prints each line at level ERROR and WARN. Its result has the number of warnings.

## Questions on the terminal

Some checks ask on the terminal:

- To start music with a next item when nothing plays, before the first video check.
- To start the right video when it is missing.
- To choose a speed on the TV when tvOS does not take it from the second connection.
- To start a video in the Apple TV app when the playing app lists shuffle and repeat, or no
  commands.
- Whether Siri answered (`siri_wake`, `siri_direct`, `siri_suspended`, `siri_asleep`,
  `siri_remote_wake`).
- Whether Siri is open after the second try (`siri_remote_wake`).
- To open YouTube and start a video (`third_party`).
- To restart the Apple TV (`atv_restart`).
- To cut the network of the Apple TV and to connect it again (`conn_lost`).
- Whether the TV is left in Siri (`siri_cases`).
- Whether the screen stayed the same after a lone key up (`key_up_awake`).
- To start an item that can skip, and whether Control Center and the context menu are open
  after a held Home and Select (`hold`).
- To cut the network of this computer and connect it again, and whether the focus stays at the
  top (`hold_lost`).
- Whether the focus stands still after a held Down and a standby of the Remote (`standby_run`).
- To cut the network of this computer and to connect it again (`unreachable`).
- To choose 1x on the TV when the speed is still not 1x at the end of the `speed`
  check.
- Whether the sound plays after each mute command (`mute_key`).
- Whether the album plays from track 1 (`open_url`).
- Whether an app opened after each launch (`launch_unlisted`).
- For the commands of `channel_fields`.
- For the PIN that the Apple TV shows (`wrong_creds`).
- To turn `Require Password` on or off on the Apple TV (`airplay_password_setting`).
- To change `Allow Access` on the Apple TV (`home_only_access`).
- Whether the song plays with the same app on the screen (`apple_music_play`).

The prompt says what each key does. For the Siri question, s + Enter does not wait for the answer.
The results file has the questions and the answers.
The time of a step includes the time you need to answer.

- Without a terminal, the checks do not ask. The results then say "no terminal".
- On a terminal, remote-sim reads it from the start, so lines typed before a prompt are dropped.
- A run in the background with a terminal stdin stops. Use `< /dev/null` there.

## Siri checks

- The Siri checks use the macOS `say` command to speak "What time is it". The audio ends 300 ms
  after the speech. Without `say`, for example on Linux, the Siri checks are skipped.
- Siri answers some seconds after the audio. Closing the Apple TV connection earlier loses the
  answer. So the Siri checks keep the connections open until you answer, or for 20 s without a
  terminal. Then they close the answer with Back.
- Do not close the answer with Apple's Siri Remote during a run.
- If the TV stays dimmed after a Siri check, press Siri on a remote, then Back twice.
- `--siri-hold` sends 1500 ms of silence after the speech instead of 300 ms, like a user who holds
  the button past the end of listening. It is the only way to send the long silence. It shows that
  the driver ends Siri when the Apple TV stops listening: the note of the check then says
  `Siri ended the session after <ms> ms of <ms> ms of audio`. With the note
  `all <ms> ms of audio sent`, the audio ended first and the run does not show it. On tvOS 27.2.1 a
  Siri that is held past the end of listening can leave the dimmed Siri overlay on the Apple TV.
  The overlay blocks navigation until Siri and then Back twice are pressed.

## Choose checks

- `--only a,b` and `--skip a,b` choose the checks. Both can be given more than once. Spaces
  around a name are ignored. An unknown step name is refused, and the tool prints the list of all
  step names.
- For example, `--only quick_wake` runs the quick standby and wake test, and `--skip debug_log`
  leaves out the driver restarts of `debug_log`.
- `--only` also runs `setup`, `entities` and `states`, because the other checks need them. At the
  end it runs `restore_power` and `log`, unless `--skip` names them.
- If `setup`, `entities` or `states` fails, only `restore_power` and `log` run after it.
- With `--skip setup`, `entities` fails, because the driver has no device.
- `--no-power` skips the `power`, `sleep_clear`, `siri_asleep`, `key_up_standby`, `wake_image`
  and `siri_remote_wake` checks, the toggle part of `remote_commands` and the sleep and wake part
  of `features`. `restore_power` still turns the Apple TV off at the end if it was off at the
  start. To keep the Apple TV on, add `--skip restore_power`.

## Stop a run with Ctrl-C or another signal

- The first Ctrl-C stops the check that runs, at the point where it waits, and no other check
  starts. The tool says so on the terminal. The end steps `restore_power` and `log` still run,
  unless `--skip` names them.
- On macOS and Linux, SIGTERM, SIGHUP (for example a closed terminal) and SIGQUIT (`Ctrl-\`)
  count like Ctrl-C, from the first start of the driver on. The texts name the signal that came.
  After a closed terminal, the texts of the tool are lost; the results file has the report.
- On macOS and Linux the driver has its own process group, so Ctrl-C, `Ctrl-\` and a closed
  terminal go only to the tool, not to the driver. The tool stops the driver on each path.
- Before the end steps, the tool gets the driver ready. If a Siri check has a voice session open,
  it sends the end of the session first, so the driver releases Siri. Then it stops the driver,
  writes back the `config.json` that it read after the `states` step, starts the driver again and
  connects a new Remote, because the stopped check can leave the driver stopped or with another
  configuration.
- A stop before the end of `states` keeps `config.json` as it is. `restore_power` then does
  nothing if the stop came before `states` read the power.
- The report gets a `STOP` line for the stopped check, the summary ends with, for example,
  "stopped by Ctrl-C", and the results file is written. The exit code of a signal is 128 plus
  its number: 130 for Ctrl-C, 143 for SIGTERM, 129 for SIGHUP and 131 for SIGQUIT. The run ends
  with the exit code of this signal, unless another signal comes later (see below).
- The end steps only turn the Apple TV off if it was off at the start. An Apple TV that the
  stopped check turned off stays off. What the stopped check changed is not set back, for
  example the power, the playback, the playback speed, the app in front or a Siri answer on the
  TV. Check these by hand. If the TV stays dimmed after a stopped Siri check, press Siri on a
  remote, then Back twice.
- A first Ctrl-C or other signal while the end steps run does not stop them. The tool says so on
  the terminal, the end steps run to their end, the summary names the signal, for example
  "SIGTERM while the end steps ran", and the results file is written. The run ends with the exit
  code of this signal, unless another signal comes later (see below).
- A second signal that is Ctrl-C, SIGTERM or SIGQUIT ends the tool at once. It can come while
  the tool gets the driver ready or while the end steps run: the driver is stopped and the Apple
  TV may not be set back. Check the power by hand. The results file is written with the checks
  until then, a `STOP` line for the check that was stopped or that ran (no line if there is no
  such check), and a summary that starts with "NOT COMPLETE" and names the signal. The exit
  code is the code of the signal that ended the tool.
- SIGHUP counts only as the first signal of the tool. A SIGHUP after another signal (also after a
  SIGHUP) is ignored: it never ends the tool at once and does not change the exit code. So a
  terminal that closes cannot end the end steps, which set the Apple TV back. The tool says one
  time that it ignored a SIGHUP.
- The tool takes SIGHUP, SIGINT, SIGTERM and SIGQUIT also when the parent process set them to
  ignore. So `nohup` does not keep the checks running: a SIGHUP as the first signal stops the
  checks, and the end steps run.
- Signals of the same kind that come very close together can count as one. Send Ctrl-C, SIGTERM
  or SIGQUIT again if the tool does not end.
- From the start of the driver until the first check, and in `pair-driver`, a Ctrl-C, SIGTERM,
  SIGHUP or SIGQUIT stops the driver and ends the tool with the exit code of the signal. No
  results file is written then. In `pair-driver` the tool names the files: the pairing file can
  be the old or the new one, and after an accepted PIN the new pairing can be only in
  `<config>.tmp` or in the `config.json` of the driver folder. During the driver build and in
  `pair`, no driver runs and the tool does not take the signals: each of them ends the tool at
  once.
- A Ctrl-C, SIGTERM, SIGHUP or SIGQUIT after the last step does not stop the end of the run: the
  driver is stopped and the results file is written. If the signal comes before the second
  connection is closed, the tool does not wait for that close. If it comes before the driver is
  stopped, the summary names the signal, for example "Ctrl-C after the last step", and the exit
  code is the code of that signal. A signal while the results file is written is ignored. A
  SIGHUP counts here only as the first signal of the tool.
- If a run came to its end with two signals, the first before the end of the last step and the
  second after the last step, the exit code is the code of the second one.
- A signal that the tool cannot take, for example SIGKILL, leaves the driver running. Stop it by
  hand: it keeps the port.

## Results and log

The results are saved to `test-results/remote-sim-results-<time>.md` in the root of the
repository. If the file cannot be written, the tool prints the error.

| Exit code | When |
| --- | --- |
| 0 | No check failed and no signal stopped the run. |
| 1 | A check failed and no signal stopped the run. |
| 2 | The tool could not start the run. |
| 128 plus the signal number | A signal stopped or ended the run: 130 for Ctrl-C, 143 for SIGTERM, 129 for SIGHUP, 131 for SIGQUIT. See [Stop a run with Ctrl-C or another signal](#stop-a-run-with-ctrl-c-or-another-signal). |

`RUST_LOG` is added to the driver log filter, and its values win, for example
`RUST_LOG=ratv::mrp=trace`. The checks read debug lines of the driver, so a `RUST_LOG` must keep
`uc_intg_appletv` at debug or trace. Only `debug_log` starts the driver without `RUST_LOG`.

The driver gets the environment of the tool, but not `UC_LOG_LEVEL` and not `AIRPLAY_PASSWORD`.
With `UC_PRESS_AND_HOLD=1`,
the driver has press-and-hold on: `remote_commands` then expects that `stop_send` stops a run,
and it also holds a key.

The driver log is in the folder that the run prints. Checks read only the log lines after the last
driver start or after a point in their step. They look for texts only in lines of the driver itself,
not in lines of ratv. `debug_log` also counts the debug lines of ratv. The `log` step reads the
whole file.

With `RUST_LOG` set and not empty, the tool also writes the ratv log of its second connection,
which it uses to check the Apple TV, to `sim.log` in the same folder. `RUST_LOG` selects what is
logged, and the tool prints the path. `RUST_LOG` must turn on ratv logs (a `ratv` target or a
global level), or the file stays empty. A filter for only some ratv modules, for example
`ratv::mrp=trace`, leaves out the connection of each line: add `ratv=info` to it. If `RUST_LOG`
is not a valid filter, the tool prints "RUST_LOG not valid: {e}, no sim.log", where `{e}` is the
error, and writes no `sim.log`.

## Checks of the tool

CI checks the format of the tool, runs clippy, runs its unit tests and builds its docs, but does
not run the checks against an Apple TV. Run the same checks after you change the tool:

```shell
cargo fmt --all --check --manifest-path tools/remote-sim/Cargo.toml
tools/fmt-comments.sh --check
cargo clippy --locked --all-targets --manifest-path tools/remote-sim/Cargo.toml -- -D warnings
cargo test --locked --no-fail-fast --manifest-path tools/remote-sim/Cargo.toml
RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps --document-private-items \
  --manifest-path tools/remote-sim/Cargo.toml
```
