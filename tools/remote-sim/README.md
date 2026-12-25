# remote-sim

`tools/remote-sim` tests the driver with a real Apple TV without a Remote. It starts the driver,
connects to it like a Remote and runs the checks. Run the commands from the root of the
repository.

It uses two pairings:

- The driver pairing in `config.json`, or in the file of `--config <path>`. `pair-driver` makes
  this file: it runs the setup of the driver and asks for the PIN. An old file is kept as
  `<file>.old-<time>`.
- A second connection with its own pairing in `remote-sim-credentials`, or in the file of
  `--credentials <path>`. It reads the values of the Apple TV to compare them with the driver.
  `pair` pairs it.

Each pairing command adds a paired device on the Apple TV. A run uses the same `--config` and
`--credentials` as the pairing commands.

```shell
cargo build --manifest-path tools/remote-sim/Cargo.toml
tools/remote-sim/target/debug/remote-sim pair-driver 192.168.1.20
tools/remote-sim/target/debug/remote-sim pair 192.168.1.20
tools/remote-sim/target/debug/remote-sim 192.168.1.20
```

`pair-driver --wrong-pin` sends the wrong PIN 0000 two times first. Each time, the PIN page must
show again with an error. Then the run asks for the new PIN that the Apple TV shows.

`pin-retry <address>` probes what tvOS does after a wrong PIN. It starts a pairing and asks for
the PIN that the Apple TV shows, but sends a wrong one. Then it asks what the Apple TV shows, and
starts a new pairing at once, again each second while the Apple TV refuses it, for up to 120 s.
It asks for the new PIN and sends it. The new pairing replaces the file of `--credentials`. The
results go to `test-results/pin-retry-<time>.txt`.

Before each run and before `pair-driver`, remote-sim builds the driver with
`cargo build --release --locked` and starts the binary that cargo names. This also works when
`CARGO_TARGET_DIR` is set. A failed build stops the run.

- `--no-build` starts `target/release/uc-intg-appletv` of the repository as it is, also when
  `CARGO_TARGET_DIR` is set. If it is missing, remote-sim stops. With another target folder, use
  `--driver <path>`.
- With `--no-build`, or `--driver` with a binary in a target folder of a repository, remote-sim
  warns if the binary may be older than the source.
- `--driver <path>` starts that binary and does not build. It also wins over `--no-build`.
- If another process uses the port (19190, or `--port`), remote-sim stops before the build.
- `--interface <address>` makes the driver listen on that address instead of 127.0.0.1, and the
  tool connects to it there. For example, to test IPv6:
  `tools/remote-sim/target/debug/remote-sim 192.168.1.20 --interface ::1`.

Before the run, start music with more than one song, for example an album in the Music app. The
checks up to `item_position` use it. Then the run asks once for a movie with chapters and more
than one audio or subtitle language in the Apple TV app.

## Checks

The checks include:

- Commands, artwork and Siri right after a wake from standby.
- Play/pause in the screensaver with a paused video.
- Home while an app plays.
- Playback speeds set on the Apple TV.
- Shuffle, repeat and rates that the playing app does not list.

When the second connection shows the Home Screen and nothing plays, the checks accept a cleared
title and source on the driver. A cleared source is also accepted when the second connection has
no title and does not play. `standby` requires title, image and source cleared.

Some checks in detail:

- `screensaver_play` pauses the video, sends SCREENSAVER and waits until the second connection
  sees the screensaver. Then it sends play_pause. The video must play on the driver and the Apple
  TV, still play 3 s later without the screensaver, and the driver must send play_pause once and
  must not clear now playing. It needs MRP and Companion of the second connection, and skips
  without them or if no screensaver shows within 5 s. If the screensaver still shows at the end,
  it presses BACK once.
- `item_position` sends `next` two times. Each `entity_change` of the media player with the new
  title must have `media_position` and a new `media_position_updated_at`, also when the position
  is the same as before, for example 0. If the playing app has no next item, it asks you to start
  music with more than one song. It skips if no new title shows within 15 s.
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
- `wake_flicker` sends standby and wake while the video plays and while it is paused. It fails
  if the driver clears the item or changes its fields, or if an `entity_change` in the 3 s after
  the connect sets `media_position` to 0 (position before the standby more than 5 s) or
  `media_duration` to 0 while a title shows. The result names the app that played.
- `wake_home` pauses the video and presses Home. Then it checks that the driver shows no old item
  after a wake onto the Home Screen.
- `home_source` presses Home while an app plays. Within 10 s the driver must show no source and
  nothing playing, and the second connection must not keep an app without a title. An app that
  keeps playing or keeps a paused item with a title on the Home Screen skips the check. Then it
  opens Music and sends PLAY: the driver must show Music playing within 15 s. If Music does not
  play, that part is skipped. At the end it pauses and presses Home.
- `sleep_clear` pauses the video, sends `off` and waits up to 180 s until the second connection
  shows the Apple TV asleep. Then it sends `on`. The driver must log the wake clear and the state
  read after the wake, clear the title and keep it cleared for 3 s. PLAY must bring the title
  back. Then it pauses the video and presses Home: with nothing playing on the Home Screen, the
  driver must show no artist and no album. At the end it opens the app again. It needs the
  Companion connection of the second connection, and skips with `--no-power`.
- `siri_wake` tests Siri at wake in the _Auto_ mode. Siri over MRP gave no answer on tvOS 27.2.1
  in tests, so the check does not use it.
- `siri_direct` sends the same audio to Siri through ratv directly, without the driver. This
  compares Siri with and without the driver.
- `siri_asleep` tests Siri on a sleeping Apple TV in the _Auto_ mode. It sends `on` when the
  Apple TV is off, then `off`, and waits up to 180 s until the second connection shows the Apple
  TV asleep. Then it starts a voice session without a standby of the Remote, waits up to 30 s for
  `ready` and sends the same audio as `siri_wake`. The driver must wake the Apple TV: the check
  fails when the driver log has no line `Apple TV is asleep, waking it`. It writes each action
  with its time, and the result has the time to `ready`. It needs the Companion connection of the
  second connection, and skips with `--no-power`.
- `third_party` asks you to open YouTube and start a video. It checks that the driver shows its app
  and title. Then it pauses the video, opens Settings and checks that the source stays Settings
  until 4.5 s after the command. It runs only with `--only third_party`.
- `quick_wake` sends standby and wake events with gaps of 0 to 500 ms, so a standby comes while
  the driver connects and a wake comes while the old connection closes. After the last wake the
  driver must connect once, log no driver line at level WARN or ERROR and no closed connection,
  show the media player as available and agree with the second connection if there is one. A
  failed or partial connect logs at WARN.
- `suspended_wake` stops the driver with SIGSTOP, like a Remote in standby, and sends
  standby, wake and a `send_cmd` with `repeat` while it is stopped. After SIGCONT the answer must
  be OK and the run must not stop or fail. The driver must log that it found the standby with its
  end (`standby ended before it was seen, ending the runs that send`), or that it disconnects when
  it read the standby before the wake. Then it must keep the connection for the wake
  (`connect asked: reading the state again`), with no closed connection, no new connect and no
  line at level WARN or ERROR. The pass text says which of the two lines came. The driver stays
  stopped for 8 s: the library closes a WebSocket connection after 40 s without data. The short
  stop keeps the connection to the Apple TV open; a long standby needs a real Remote. Unix only.
- `siri_suspended` is `suspended_wake` with a `voice_start` in place of the command, in the
  _Auto_ mode. The Siri session must go on to the end.
- `debug_log` starts the driver without `RUST_LOG`. The driver never gets `UC_LOG_LEVEL` of the
  caller. With _Change the log level_ in the setup it chooses _Debug for this driver only_ and
  checks that the driver and ratv write debug lines. At the end it sets `log_level.json` back,
  also after a failure, and starts the driver with `RUST_LOG` again.
- `unlisted` needs an app that lists commands, but not shuffle or not repeat. The Apple TV app on
  tvOS 27.2.1 is such an app. If the playing app lists both or no commands, it asks you to start a
  video in the Apple TV app. It sends the shuffle and repeat commands that the app does not list.
  The driver must answer in less than 500 ms with error 501 and "The app does not support shuffle"
  (or repeat), and the modes on the Apple TV must not change. If the app does not list rate 1.5, the
  second connection tries to set it: ratv must refuse it in less than 500 ms with `NotListed`,
  and the rate must not change.
- If MRP or Companion of the second connection is closed, checks that need content (`playback`,
  `item_position`, `languages`, `artwork`, `wake_command`, `wake_artwork`, `wake_flicker`,
  `screensaver_play`, `speed`, `unlisted`, `home_playing`, `wake_home`, `sleep_clear`,
  `home_source`) and `third_party` turn the Apple TV on and open the second connection again. If
  the new connection fails, `screensaver_play`, `speed`, `unlisted` and `third_party` skip, and
  the other checks add a note to the result and compare less. Other errors fail the check.
  `power`, `siri_wake` and `siri_direct` do not open the second connection again: they need its
  Companion connection, which stays open in standby.
- While MRP of the second connection is closed, a check does not compare the playback state, the
  rate, now playing and the volume with it. The result then has the note "the second connection
  has no MRP".
- `volume` sends only volume_down, one time, so it cannot raise the volume. The driver must show
  a lower volume within 5 s. The volume stays one step lower after the run. volume_up is not
  tested. It skips without a command if the driver shows no volume control, if the volume is 0, or
  if the second connection shows that the Apple TV has no volume level (HDMI CEC).
- A full connect of the driver means that Companion and MRP are open. A connect with one
  protocol does not count.
- `atv_restart` asks you to restart the Apple TV and measures the reconnect. After the driver
  logs the closed connection, it presses Home: the answer must be OK and the driver must log that
  the Apple TV is not connected. It runs only with `--only atv_restart`.
- `conn_lost` waits until the driver connection has been up for 32 s, so its loss counts as the
  loss of a stable connection. Then it asks you to cut the network of the Apple TV and keep it
  cut. It waits up to 90 s for the closed line and up to 30 s for the reconnect to fail, then
  asks you to connect the network again. No entity may be unavailable before a connect failed,
  and the driver must connect again with both protocols. It runs only with `--only conn_lost`.
- `wrong_creds` starts the driver with a wrong secret key in its copy of `config.json`. The
  Apple TV must reject it: the driver logs that the pairing is not valid once, tries no new
  connect for 20 s, answers a command with code 503 and `DEVICE_UNAUTHORIZED`, and the remove
  page marks the device with `Pair again`. Then it pairs the device again through
  `Pair a device again`: type the PIN that the Apple TV shows. The device must connect with the
  same entities. After a failure it sets the file back. It runs only with `--only wrong_creds`.
- `key_up_awake` sends a lone key up of Menu and of Home over the second connection, with Music
  paused and on the Home Screen. After each one it asks whether the screen stayed the same. It
  runs only with `--only key_up_awake`.
- `hold` tests press-and-hold on the Apple TV. It holds Back, the Play/Pause key, the arrows,
  Home and Select, and asks you whether Control Center and the context menu are open. Then it
  holds skip forward, and holds fast forward into a standby of the Remote. It needs
  `UC_PRESS_AND_HOLD=1` and runs only with `--only hold`.
- `hold_lost` holds Down and asks you to cut the network of this computer, and later to connect
  it again. With another remote you move the focus to the top and say whether it stays there. It
  needs `UC_PRESS_AND_HOLD=1` and runs only with `--only hold_lost`.
- `hold_media_player` tests press-and-hold over the media player. It holds Down, volume down
  and, while content plays, fast forward. The driver must run each hold once, and the Apple TV
  must not seek after the release. Volume up is not held, so the volume stays lower after the
  run. It needs `UC_PRESS_AND_HOLD=1` and runs only with `--only hold_media_player`.
- `standby_run` sends the standby of the Remote while a long run of the remote entity is
  active: a `send_cmd` with `hold` of Down, a `send_cmd` with `repeat` and a `send_cmd_sequence`.
  The driver must stop each run within 1.5 s. After the hold it asks whether the focus stands
  still. It runs only with `--only standby_run`.
- `unreachable` asks you to cut the network of this computer and sends Up each few seconds. A
  command after the closed line must get the answer OK within 1 s, and the driver must log why it
  is not sent. Then it asks you to connect the network again: the command must work. It runs only
  with `--only unreachable`.
- `key_up_standby` turns the Apple TV off and sends a lone end of each key and seek hold over the
  second connection. Only the key ups of Menu and Home may wake the Apple TV. No person is
  needed. It runs only with `--only key_up_standby` and skips with `--no-power`.
- `standby` also presses Home while the Remote sleeps: the driver must connect. Then it sends
  standby again and reports whether the connection closes within 5 s. This part never fails.
- `quick_wake` also needs the driver line that it disconnects after the last standby of the
  burst.
- `wake_flicker` compares the position of the driver (position plus the time since its update)
  with the position of the second connection while the video plays, after the wake and after a
  wake with no standby before it. A difference over 1 s fails.
- `siri_cases` runs Siri sessions that end in unusual ways: a long phrase, the end before the
  ready event, a second session start, a standby, and a closed Remote connection right after the
  audio. The audio has 300 ms of silence after the speech, also with `--siri-hold`. Then it asks
  once whether the TV is left in Siri.
- `browse` browses the top level, the apps (also page 2 with 3 items) and Up Next.
- `unsubscribe_all` ends all subscriptions: the driver must disconnect, and connect again after a
  new subscription.
- `driver_restart` stops the driver with SIGTERM: it must end by itself with exit code 0.

## Questions on the terminal

Some checks ask on the terminal:

- To start music with a next item when nothing plays, before the first video check.
- To start the right video when it is missing.
- To choose a speed on the TV when tvOS does not take it from the second connection.
- To start a video in the Apple TV app when the playing app lists shuffle and repeat, or no
  commands.
- Whether Siri answered (`siri_wake`, `siri_direct`, `siri_suspended`, `siri_asleep`).
- To open YouTube and start a video (`third_party`).
- To restart the Apple TV (`atv_restart`).
- To cut the network of the Apple TV and to connect it again (`conn_lost`).
- Whether the TV is left in Siri (`siri_cases`).
- Whether the screen stayed the same after a lone key up (`key_up_awake`).
- Whether Control Center and the context menu are open after a held Home and Select (`hold`).
- To cut the network of this computer and connect it again, and whether the focus stays at the
  top (`hold_lost`).
- Whether the focus stands still after a held Down and a standby of the Remote (`standby_run`).
- To cut the network of this computer and to connect it again (`unreachable`).
- To choose 1x on the TV when the speed is still not 1x at the end of the `speed`
  check.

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
- `--music-url <url>` is the `music.apple.com` link that `open_url` opens on the Apple TV.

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
- `--no-power` skips the `power`, `sleep_clear`, `siri_asleep` and `key_up_standby` checks and the
  toggle part of `remote_commands`. `restore_power` still turns the Apple TV off at the end if it
  was off at the start. To keep the Apple TV on, add `--skip restore_power`.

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

Without a signal, the exit code is 0 if no check failed, 1 if a check failed and 2 if the tool
could not start the run.

`RUST_LOG` is added to the driver log filter, and its values win, for example
`RUST_LOG=ratv::mrp=trace`. The checks read debug lines of the driver, so a `RUST_LOG` must keep
`uc_intg_appletv` at debug or trace. Only `debug_log` starts the driver without `RUST_LOG`.

The driver gets the environment of the tool, but not `UC_LOG_LEVEL`. With `UC_PRESS_AND_HOLD=1`,
the driver has press-and-hold on: `remote_commands` then expects that `stop_send` stops a run,
and it also holds a key.

`hold_pace` measures the pause after each skip of a held skip button. It does not need
`UC_PRESS_AND_HOLD`: it sends the skips over its second connection. For each pause in
`PACE_PAUSES_MS` it seeks to 30 s, waits until the position shows it and 4 s more, sends 6 skips
forward with that pause, and watches the position for 3 s. The note gives, for each pause, the
skips the position shows, the time of the calls and the time of the last position jump after the
last call. It needs a video of at least about 2 minutes and has no pass rule. It runs only with
`--only hold_pace`.

`skip_ways` probes skips as the first command after a pause from playing. For each round it
plays, pauses, tries the way, then sends one MRP skip. The rounds: an MRP skip, `SKIP_FORWARD`
of the driver (it seeks while paused), 3 of them 200 ms apart like a held button, 10 MRP skips
2 s apart and one 4 s later, and the driver skip again right after that. Each play logs the jump
from the last paused position, which shows moves that the position report did not show. It starts
where the video is, so it does not land in a promo before the show. It needs about 7 minutes of
video left with a 10 s skip, more with a longer skip. The second connection sends plain skips,
also while paused; only the driver rounds seek. It has no pass rule and runs only with `--only
skip_ways`.

`open_url` checks how the Companion `open_url` call can play an Apple Music album (ADR 0026). It
sends the `--music-url` link over the second connection, for example the share link of an album
from the Music app. Then it sends the Select key every 2 s, at most 4 times, until a new item plays.
It logs each key and each change of the playback state, app and title, with the time. A Select
before the page of the album shows can press another item on the screen. At the end it asks whether
the album plays from track 1, then pauses. It has no pass rule and runs only with `--only
open_url`. Without `--music-url` it skips.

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
