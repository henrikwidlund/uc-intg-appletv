#!/usr/bin/env bash
# Copyright (c) 2026 Henrik Widlund
# SPDX-License-Identifier: MPL-2.0
#
# Guided manual test with a real Remote and Apple TV. It has the steps that need a person, and the
# steps that tools/remote-sim does not check yet. Run remote-sim for the rest.
#
# The script shows one numbered step at a time: what to prepare, what to do and what to watch
# for. Enter runs the step command (if the step has one). You then type what happened. All
# answers are saved to a results file.
#
# The driver runs in one of three ways:
# - script: the script builds the driver, starts it and writes the log to a file.
# - IDE: the driver runs in RustRover (or another IDE). The script asks for the log file.
# - Remote: the driver is installed on the Remote. The script cannot start it or read its log:
#   the log steps name the texts to look for in the log of the Remote. The steps that change
#   the configuration file cannot run.
#
# Usage: tools/manual_test.sh [steps]
#   No steps: run all steps.
#   Steps: numbers and ranges, for example: 12 14-16 20
#   A number with + runs that step and all steps after it, for example: 30+

set -u

# Bash reads a script while it runs, so a change to the file breaks a running test.
# The braces make bash read the whole script first.
{

# The steps change the driver configuration, so a person must answer each prompt.
if [[ ! -t 0 ]]; then
    echo "No terminal on standard input: run this script in a terminal."
    exit 1
fi

cd "$(dirname "$0")/.." || exit 1

mkdir -p test-results || exit 1
RESULTS="$PWD/test-results/manual-test-results-$(date +%Y%m%d-%H%M%S).md"
BIN="$PWD/target/release/uc-intg-appletv"
DRIVER_PID=""
# Value of UC_PRESS_AND_HOLD for the driver that the script starts. Empty: not set, also when the
# caller has set it. Only the press-and-hold step sets it.
PRESS_AND_HOLD=""
SELECTION="$*"
STEP=0
# Debug lines of the driver show artwork, outputs, languages and the Siri mode.
DRIVER_LOG_LEVEL="info,uc_intg_appletv=debug"

echo "Where does the driver run?"
echo "  1 + Enter = this script builds and starts it"
echo "  2 + Enter = RustRover or another IDE"
echo "  3 + Enter = on the Remote (the package is installed there)"
read -r -p "Choice: " mode
ON_REMOTE=0
if [[ "$mode" = "3" ]]; then
    # As with an IDE, the script does not start the driver. It has no log file.
    IDE=1
    ON_REMOTE=1
    CONFIG_DIR="$PWD"
    LOG=""
    echo
    echo "The script cannot read the log of the Remote. Open it in the web configurator."
    echo "A step that shows the log prints the texts to look for instead."
elif [[ "$mode" = "2" ]]; then
    IDE=1
    echo
    echo "In the RustRover run configuration:"
    echo "  - Environment variables: RUST_LOG=$DRIVER_LOG_LEVEL"
    echo "    Do not set UC_PRESS_AND_HOLD: the step 'Held buttons and repeat' expects it off."
    echo "  - Logs tab: turn on 'Save console output to file' and choose a file."
    echo "  - The working directory is UC_CONFIG_HOME if it is not set."
    read -r -p "Config folder of the driver (UC_CONFIG_HOME), Enter = $PWD: " CONFIG_DIR
    CONFIG_DIR="${CONFIG_DIR:-$PWD}"
    read -r -p "Log file from 'Save console output to file', Enter = no file: " LOG
else
    IDE=0
    # Same default as the driver in RustRover, so both find the same pairing.
    read -r -p "Config folder of the driver (UC_CONFIG_HOME), Enter = ${UC_CONFIG_HOME:-$PWD}: " CONFIG_DIR
    CONFIG_DIR="${CONFIG_DIR:-${UC_CONFIG_HOME:-$PWD}}"
    LOG="$CONFIG_DIR/driver.log"
    mkdir -p "$CONFIG_DIR"
    touch "$LOG"
fi
# recent_log shows only lines written after this point.
LOG_START=0
if [[ -n "$LOG" ]] && [[ -f "$LOG" ]]; then
    LOG_START=$(wc -c <"$LOG" | tr -d ' ')
fi

# True if step $1 is in the selection.
selected() {
    local n="$1" s
    [[ -z "$SELECTION" ]] && return 0
    for s in $SELECTION; do
        case "$s" in
            *+) [[ "$n" -ge "${s%+}" ]] && return 0 ;;
            *-*) [[ "$n" -ge "${s%-*}" ]] && [[ "$n" -le "${s#*-}" ]] && return 0 ;;
            *) [[ "$n" -eq "$s" ]] && return 0 ;;
        esac
    done
    return 1
}

stop_driver() {
    if [[ -n "$DRIVER_PID" ]] && kill -0 "$DRIVER_PID" 2>/dev/null; then
        kill "$DRIVER_PID"
        wait "$DRIVER_PID" 2>/dev/null
        echo "Driver stopped."
    fi
    DRIVER_PID=""
}

start_driver() {
    if [[ "$ON_REMOTE" = 1 ]]; then
        read -r -p "Restart the integration on the Remote now (or restart the Remote), then press Enter: " _
        return
    fi
    if [[ "$IDE" = 1 ]]; then
        read -r -p "Restart the driver in RustRover now, then press Enter: " _
        return
    fi
    stop_driver
    # A RUST_LOG of the caller is added after the default, so its values win. UC_PRESS_AND_HOLD of
    # the caller is not used: the script sets it.
    UC_CONFIG_HOME="$CONFIG_DIR" RUST_LOG="$DRIVER_LOG_LEVEL${RUST_LOG:+,$RUST_LOG}" \
        UC_PRESS_AND_HOLD="$PRESS_AND_HOLD" "$BIN" >>"$LOG" 2>&1 &
    DRIVER_PID=$!
    sleep 1
    if kill -0 "$DRIVER_PID" 2>/dev/null; then
        echo "Driver started (pid $DRIVER_PID). Log: $LOG"
        grep "Listening on" "$LOG" | tail -n 1
    else
        echo "Driver did not start. Last log lines:"
        tail -n 20 "$LOG"
        DRIVER_PID=""
    fi
}

fake_ids() {
    # Replace the stored device ids with ids that no device has, as after a tvOS update.
    if [[ "$ON_REMOTE" = 1 ]]; then
        echo "Not possible with the driver on the Remote: answer r and skip this step with s."
        return
    fi
    if [[ "$IDE" = 1 ]]; then
        read -r -p "Stop the driver in RustRover now, then press Enter: " _ || return
    else
        stop_driver
    fi
    # A config.json with the replaced ids is not copied: the backup keeps the real ids.
    if grep -q '00:00:00:00:00:01' "$CONFIG_DIR/config.json" && [[ -f "$CONFIG_DIR/config.json.before-link-test" ]]; then
        echo "config.json has the replaced ids already. The backup is kept."
    elif ! cp "$CONFIG_DIR/config.json" "$CONFIG_DIR/config.json.before-link-test"; then
        echo "Stored ids not replaced: no backup of config.json."
        start_driver
        return
    fi
    if ! python3 -I - "$CONFIG_DIR/config.json" <<'PY'
import json, sys
path = sys.argv[1]
with open(path) as f:
    devices = json.load(f)
for d in devices:
    d["id"] = "00:00:00:00:00:01"
    # The driver skips a device with a key that does not belong to its id.
    d["key"] = "000000000001"
    d["known_ids"] = ["00:00:00:00:00:01", "00000000-0000-0000-0000-000000000001"]
with open(path, "w") as f:
    json.dump(devices, f, indent=2)
PY
    then
        echo "Stored ids not replaced. Backup: $CONFIG_DIR/config.json.before-link-test"
    else
        echo "Stored ids replaced. Backup: $CONFIG_DIR/config.json.before-link-test"
        echo "To get the real ids back, stop the driver and run:"
        echo "  cp '$CONFIG_DIR/config.json.before-link-test' '$CONFIG_DIR/config.json'"
    fi
    start_driver
}

real_ids() {
    # Put the backup of fake_ids back. Does nothing if config.json does not have the replaced ids.
    grep -q '00:00:00:00:00:01' "$CONFIG_DIR/config.json" || return
    if [[ "$IDE" = 1 ]]; then
        read -r -p "Stop the driver in RustRover now, then press Enter: " _ || return
    else
        stop_driver
    fi
    if cp "$CONFIG_DIR/config.json.before-link-test" "$CONFIG_DIR/config.json"; then
        echo "The real ids are back in config.json."
    else
        echo "The real ids are not back. Stop the driver and run:"
        echo "  cp '$CONFIG_DIR/config.json.before-link-test' '$CONFIG_DIR/config.json'"
    fi
    start_driver
}

recent_log() {
    # Log lines of the driver from this run, without the Remote connect lines of the library.
    if [[ "$ON_REMOTE" = 1 ]]; then
        echo "Look in the log of the Remote for lines of the integration with: ${1:-any text}"
        return
    fi
    if [[ -z "$LOG" ]] || [[ ! -f "$LOG" ]]; then
        echo "No log file. Look in the RustRover console for lines with: ${1:-any text}"
        return
    fi
    tail -c "+$((LOG_START + 1))" "$LOG" | grep -vE ': Remote (dis)?connected' | grep -E "${1:-.}" | tail -n "${2:-15}"
}

on_exit() {
    stop_driver
    if grep -q '00:00:00:00:00:01' "$CONFIG_DIR/config.json" 2>/dev/null; then
        echo "config.json still has the replaced ids. To get the real ids back, run:"
        echo "  cp '$CONFIG_DIR/config.json.before-link-test' '$CONFIG_DIR/config.json'"
    fi
}

trap on_exit EXIT

save() {
    printf '%s\n' "$@" >>"$RESULTS"
}

# step TITLE PREPARE DO WATCH [COMMAND]
step() {
    STEP=$((STEP + 1))
    local title="$1" prepare="$2" todo="$3" watch="$4" cmd="${5:-}"
    if ! selected "$STEP"; then
        return
    fi
    while true; do
        echo
        echo "================================================================"
        echo "Step $STEP: $title"
        echo "================================================================"
        echo "Prepare:"
        echo "$prepare" | sed 's/^/  /'
        echo "Do:"
        echo "$todo" | sed 's/^/  /'
        echo "Watch for:"
        echo "$watch" | sed 's/^/  /'
        if [[ -n "$cmd" ]]; then
            echo "Command:"
            echo "  $cmd"
        fi
        echo
        if [[ -n "$cmd" ]]; then
            read -r -p "Enter = run the command, s + Enter = skip this step, q + Enter = quit: " key || exit 1
        else
            read -r -p "Enter = start this step, s + Enter = skip this step, q + Enter = quit: " key || exit 1
        fi
        case "$key" in
            q | Q)
                save "" "Stopped at step $STEP."
                echo "Results: $RESULTS"
                exit 0
                ;;
            s | S)
                save "" "## $STEP. $title" "" "- Result: SKIPPED"
                return
                ;;
            *)
                # Enter or any other key: run the step.
                ;;
        esac
        if [[ -n "$cmd" ]]; then
            echo "----- command output -----"
            eval "$cmd"
            echo "--------------------------"
        fi
        echo
        read -r -p "Result: y + Enter = as expected, n + Enter = not as expected, r + Enter = run the step again: " answer
        case "$answer" in
            r | R) continue ;;
            y | Y)
                read -r -p "Note (optional), then Enter: " note
                save "" "## $STEP. $title" "" "- Result: OK"
                ;;
            *)
                read -r -p "What happened? Type it, then Enter: " note
                save "" "## $STEP. $title" "" "- Result: NOT OK"
                ;;
        esac
        if [[ -n "${note:-}" ]]; then
            save "- Note: $note"
        fi
        note=""
        return
    done
}

echo "Manual test of the Apple TV integration."
echo "Results are saved to: $RESULTS"
echo "Driver configuration: $CONFIG_DIR"
echo "Driver log: ${LOG:-RustRover console}"
echo
# The answers are kept for the next run. Enter keeps the last answer.
SETUP_FILE="$PWD/.manual-test-setup"
atv="" remote="" audio=""
if [[ -f "$SETUP_FILE" ]]; then
    { read -r atv; read -r remote; read -r audio; } <"$SETUP_FILE"
fi
read -r -p "Apple TV model and tvOS version, Enter = '${atv:-unknown}': " answer
atv="${answer:-${atv:-unknown}}"
read -r -p "Remote model and firmware version, Enter = '${remote:-unknown}': " answer
remote="${answer:-${remote:-unknown}}"
read -r -p "Audio setup (for example HDMI with CEC, HDMI without CEC, AirPlay speakers), Enter = '${audio:-unknown}': " answer
audio="${answer:-${audio:-unknown}}"
printf '%s\n' "$atv" "$remote" "$audio" >"$SETUP_FILE"

# The ratv rev that the driver builds with, from Cargo.lock.
ratv_rev=$(awk '/^name = "ratv"$/ { f = 1 } f && /^$/ { exit } f && /^source/ { sub(/.*#/, ""); sub(/"$/, ""); print; exit }' Cargo.lock 2>/dev/null)
save "# Manual test $(date '+%Y-%m-%d %H:%M')" "" \
    "- Driver: $(git describe --always --dirty 2>/dev/null || echo unknown)" \
    "- ratv: ${ratv_rev:-unknown}" \
    "- Apple TV: $atv" \
    "- Remote: $remote" \
    "- Audio: $audio"

# ---------------------------------------------------------------- driver and setup

# Step 1 starts the driver. When step 1 is not selected, start it here.
if [[ "$IDE" = 0 ]] && ! selected 1; then
    echo
    echo "Building and starting the driver..."
    cargo build --release && start_driver
fi

if [[ "$ON_REMOTE" = 1 ]]; then
    step "The driver on the Remote" \
"The Remote is on the same network as the Apple TV.
On the Apple TV: Settings > AirPlay and HomeKit > Allow Access = Anyone on the Same Network.
The package is installed on the Remote (Integrations > Add new > Install custom)." \
"Open the web configurator of the Remote and look at the integration 'Apple TV (Rust)'.
Write its version in the note." \
"The integration is listed and its driver runs." \
"recent_log 'Starting|Listening on|WARN|ERROR'"
elif [[ "$IDE" = 1 ]]; then
    step "Start the driver" \
"The Mac and the Remote are on the same network as the Apple TV.
On the Apple TV: Settings > AirPlay and HomeKit > Allow Access = Anyone on the Same Network." \
"Start the driver in RustRover with the run configuration from above." \
"The log shows 'Listening on: 0.0.0.0:9090' and 'advertising with mDNS'." \
"recent_log 'Listening on|mDNS|WARN|ERROR'"
else
    step "Build and start the driver" \
"The Mac and the Remote are on the same network as the Apple TV.
On the Apple TV: Settings > AirPlay and HomeKit > Allow Access = Anyone on the Same Network." \
"Press Enter. The script builds the driver and starts it in the background." \
"The build ends without errors.
The output shows 'Driver started' and 'Listening on: 0.0.0.0:9090'." \
"cargo build --release && start_driver"
fi

step "Find the driver on the Remote" \
"Open the web configurator of the Remote." \
"Integrations > Add new > look for 'Apple TV (Rust)'." \
"The driver is listed. If it is not listed, the mDNS publish failed: check the log." \
"recent_log 'mDNS|WARN|ERROR'"

step "Setup: discovery and pairing" \
"The Apple TV is on (not sleeping). You can see the TV." \
"Select 'Apple TV (Rust)' and start the setup. On the first page, leave 'Advanced setup' off.
Press Next.
Select the Apple TV. Press Next.
Enter the PIN shown on the TV. Press Next.
On the page 'Apple TV settings': keep 'Change volume on all connected devices' on. Press Next." \
"A page 'Choose your Apple TV' with the Apple TV in a dropdown: name and IP address.
A PIN shows on the TV after Next.
After the page 'Apple TV settings', the setup ends with success.
The log shows 'paired with' and then 'connected'." \
"recent_log 'discovering|not found|pairing|paired|connected|WARN|ERROR' 20"

step "Add the entities" \
"Setup is done." \
"Add all entities of the Apple TV: media player, remote, Siri, selects and sensors.
Open the media player and the remote on the Remote." \
"The entities show on the Remote pages. The media player shows a state (for example On,
Standby or Playing)." \
"recent_log 'missing|not connected|WARN|ERROR'"

# ---------------------------------------------------------------- buttons

step "Buttons and commands on the TV" \
"Apple TV on the Home Screen, an app icon selected. For the swipes: the focus in the middle of
the app grid (3 rows down and 2 columns right). At the end of a list, a swipe moves a bit and then
goes back: that is normal." \
"Press up, down, left, right, the middle button (OK), BACK and HOME on the Remote.
Press the MENU button on the Remote (context menu). Press BACK.
Run the Control Center command from the remote entity page (or media player 'menu'). Press BACK.
Remote entity, Main page: press App Switcher. Press BACK. Press Screensaver. Press BACK.
Press Guide in an app with a guide (for example the TV app with live TV).
Press HOME. Move the focus 3 rows down and 2 columns right in the app grid.
Run SWIPE_UP, SWIPE_DOWN, SWIPE_LEFT and SWIPE_RIGHT (simple commands of the media player)." \
"Each press moves once or selects. BACK goes back. HOME goes to the Home Screen.
MENU opens the context menu of the app icon (like holding Select for 1 s).
Control Center opens. App Switcher shows the open apps. The screensaver starts.
Guide opens the guide in the app, or does nothing in apps without a guide.
Each swipe moves the focus in its direction, and the focus stays there.
All four directions move about the same distance."

step "Held buttons and repeat" \
"Apple TV on the Home Screen with many apps." \
"Hold DPAD down for about 3 s. Then hold DPAD right for about 3 s." \
"The cursor moves step by step while the button is held.
It does not jump 4 steps at a time."

# ---------------------------------------------------------------- now playing

step "Now playing: Music" \
"Start a song in the Apple Music app." \
"Look at the media player on the Remote for 30 s." \
"Artist, album and cover art are shown.
The position moves forward without jumps. Duration is correct."

step "Now playing: TV show" \
"Start an episode of a TV show in the TV app. Then repeat with an episode in another app
(for example Disney+ or HBO Max)." \
"Look at the media player and these sensors (added in step 'Add the entities'):
'<device name> Episode' (sensor.<key>.episode), '<device name> Genre',
'<device name> Content rating' and '<device name> Audio format'." \
"Title is the episode, artist is the show name, media type is TV show.
The Episode sensor shows for example 'Show - S2E5'.
TV app: Genre and Content rating show a value. Audio format is only sent by Music.
Other apps: the sensors show a value if the app sends one, else they are empty.
Then play a movie in the TV app: title is the movie, Genre and Content rating show a value.
In the note: for each app, the title shown, and if it is not the episode title, what it is."

step "Artwork without URL" \
"Start content in an app that sends only image data (many third party apps).
The log needs debug lines (RUST_LOG from the start of the script)." \
"Look at the cover art on the Remote for 30 s. Then go back and open the media player again." \
"Cover art is shown and stays. When the program changes (live TV), the new image is shown.
Telia: change between channels, also back to a channel seen before. Each channel shows its image.
A channel without an image shows no image, not the image of the last channel.
The log shows 'artwork url' (the image has a URL), or 'from Companion' (the image came with now playing)
or 'fetching artwork', and then 'artwork image'.
The image name stays the same for the same image.
Telia: a channel seen before with a logo shows the logo again, also when the TV sends none
(log: 'using the cached image').
If the image goes black: copy the artwork lines and the lines around them into the note." \
"recent_log 'artwork' 20"

step "Live content" \
"Start a live stream (for example a live channel in Disney+ or the TV app)." \
"Look at the media player and the binary sensor '<device name> Live' (sensor.<key>.is_live)." \
"No wrong duration (a duration of 0 is not shown as a full program).
The Live sensor is on (apps that do not report live: on when there is no duration).
Then play a movie: the Live sensor is off."

# ---------------------------------------------------------------- playback

step "Next, previous and stop" \
"Music is playing in Apple Music." \
"Media player: next, previous, stop." \
"Each command works once. Next and previous change the song.
Stop stops or pauses playback."

step "Play/pause from the screensaver" \
"Pause a video, then start the screensaver (Screensaver command)." \
"Press play/pause on the Remote." \
"The screensaver closes and the video plays again."

step "Skip forward and backward" \
"Play a video in the TV app. Then repeat in Disney+ or Netflix." \
"Run SKIP_FORWARD and SKIP_BACKWARD (simple commands)." \
"The video moves by the skip time of the app (for example 10 s or 15 s), in both apps."

step "Fast forward and rewind with the NEXT and PREV buttons" \
"Play a video in the TV app. Open the remote entity (not the media player)." \
"Press NEXT one time. Wait 3 s. Press play/pause.
Press PREV one time. Wait 3 s. Press play/pause." \
"NEXT starts fast forward, PREV starts rewind. Play/pause ends it.
The Remote sends no event when a button is released, so holding a button is not tested."

step "Fast forward until stop" \
"Play a video in the TV app." \
"Media player: press fast forward one time. Wait 5 s. Press play/pause." \
"Fast forward continues until play/pause. Play/pause ends fast forward."

step "Fast forward in apps without fast forward" \
"Play a video in Disney+, Netflix or HBO Max." \
"Media player: press fast forward one time, then rewind one time." \
"Fast forward skips forward one time, rewind skips back one time.
No continuous fast forward or rewind."

step "Seek" \
"Play a video." \
"Open the media player on the Remote. Drag the position bar to the middle.
If the bar cannot be moved, also try with the Python Apple TV integration." \
"The bar can be moved. The position on the Remote matches the TV.
In the note: does the bar move at all, and does the Python integration allow it?" \
"recent_log 'seek|WARN|ERROR'"

# ---------------------------------------------------------------- volume

step "Volume" \
"Note your audio setup. With HDMI without CEC, the volume controls stay but return an error." \
"Press VOLUME UP, VOLUME DOWN and MUTE on the Remote. Move the volume slider of the media player." \
"With volume control: the volume changes, mute toggles, the slider sets the level.
Without volume control: the Volume control sensor is off. The volume controls stay. A command shows
'Volume control is not available on this Apple TV'." \
"recent_log 'volume|WARN|ERROR'"

step "Volume with AirPlay speakers" \
"Group the Apple TV with an AirPlay speaker on the TV (Control Center > AirPlay)." \
"Move the volume slider of the media player." \
"With 'Change volume on all connected devices' on: all outputs change.
The volume shown is the average of the outputs."

# ---------------------------------------------------------------- selects and browse

step "App select and source list" \
"Apple TV on the Home Screen." \
"Media player: open the source list (the 'Source' input of the media player) and choose an app.
Use select next and select previous on the App select." \
"Each choice opens the app. The media player source shows it.
Pause a video and press Home: after about 2 s the app, image and media info are empty.
Open the same app again: the paused video shows again.
Play music and press Home: music info stays.
Pause in an app, skip forward: nothing is cleared."

step "Audio language and subtitles" \
"Play a movie with more than one audio language and subtitles (for example in the TV app)." \
"Media player: run audio track and subtitle commands. Look at the Audio language sensor." \
"The TV changes the audio and subtitles. The sensor shows the current audio language.
The subtitle command goes through all subtitles, then Off.
If the app has automatic subtitles, the Subtitles select has 'Auto' and marks it when it is on.
If a select or the sensor shows the wrong option: copy the 'audio:' log lines into the note." \
"recent_log 'audio:' 10"

step "Chapters" \
"Play a movie with chapters." \
"Chapter select: choose a later chapter. Then use NEXT_CHAPTER and PREVIOUS_CHAPTER." \
"The video moves to the chapter. The select shows the current chapter, also when the
video plays into the next chapter by itself."

step "Up Next and browse" \
"Play an album in Apple Music, so Up Next has items." \
"Up Next select: choose an item. Then browse the media player: open Apps and Up Next,
play an item from Up Next, and launch an app from Apps." \
"The chosen item plays. Browse shows Apps and Up Next. Play works from browse."

step "Shuffle and repeat" \
"Play an album in Apple Music." \
"Media player: turn shuffle on and off, set repeat to all, one and off.
Then use the Shuffle and Repeat selects." \
"The TV changes the mode. The media player, selects and sensors show the new mode."

step "Accounts" \
"The Apple TV has more than one user account." \
"Account select: choose another account." \
"The Apple TV changes the user. The select shows the chosen account."

step "Audio output" \
"An AirPlay speaker, or a Mac with AirPlay Receiver on, is on the network.
Wait 1 min after the driver connects, so the output scan is done." \
"Audio output select: choose the speaker, then the Apple TV alone." \
"Audio goes to the chosen output. The select shows the current output combination.
Each option starts with the Apple TV name, for example 'Apple TV 4K, MacBook Pro'.
If not: copy the 'outputs:' and 'SetOutputs' log lines into the note." \
"recent_log 'outputs:|SetOutputs|AirPlay|WARN|ERROR' 20"

# ---------------------------------------------------------------- Siri

step "Siri" \
"Apple TV on the Home Screen. The Siri entity is added to the Remote." \
"Hold the voice button on the Remote and say 'What is the weather today'. Release." \
"Siri shows on the TV and answers.
The Remote shows that the voice command ended (no error).
The log shows 'mode Auto (Companion, else MRP)', then 'chunks', and no 'Siri failed' or WARN line." \
"recent_log 'Siri|voice|WARN|ERROR'"

step "Siri on a sleeping Apple TV" \
"Two tries. Before each try: press the power button of the Remote or of Apple's remote, so the Apple TV sleeps.
Wait until the TV is dark and the screen of the Remote is off (the Remote sleeps)." \
"Try 1: hold the voice button on the Remote. When the Remote shows that it listens, say 'What is the weather today'. Release.
Try 2: get the Apple TV asleep again as above. Hold the voice button and let it go after about 2 s, before the Remote shows that it listens. Say nothing." \
"Try 1: the TV wakes, Siri shows and answers. Note the seconds until the Remote shows that it listens, and what the Remote shows while it waits.
The log shows 'Apple TV is asleep, waking it' and 'Apple TV is awake after'. If these lines are missing, note it: the driver then did not wake the Apple TV.
Try 2: note whether the TV wakes, whether Siri opens on the TV, what the Remote shows, and the last 'Siri' lines of the log (how the session ends)." \
"recent_log 'Siri|voice|asleep|awake|WARN|ERROR'"

step "Siri off on the Apple TV" \
"Turn Siri off on the Apple TV: Settings > General > Siri." \
"Hold the voice button on the Remote and say something. Release.
Then turn Siri on again on the Apple TV." \
"The Remote shows an error right away: 'Siri is off on the Apple TV'. No listening animation stays.
The log shows 'Siri is off' when you turn it off, and 'Siri failed: Siri is off on the device'." \
"recent_log 'Siri|voice|WARN|ERROR'"

step "Siri with MRP only" \
"Run the setup again with 'Advanced setup' ticked, choose 'Configure a device' for the Apple TV and set 'Siri protocol' to 'MRP only'." \
"Hold the voice button on the Remote and say 'What is the weather today'. Release.
Then run the setup again with 'Advanced setup' ticked, choose 'Configure a device' for the Apple TV and set 'Siri protocol' back to Auto." \
"The log shows 'mode MRP only'. Note in the answer if Siri answered on the TV.
On tvOS 27 this can fail: Siri records but does not answer." \
"recent_log 'Siri|voice|WARN|ERROR'"

# ---------------------------------------------------------------- connection

step "Apple TV restart and reconnect" \
"Media player state is shown. The Apple TV is connected." \
"Restart the Apple TV: Settings > System > Restart (or unplug it). Wait until it is on again
(about 1 min). Then press Enter here to show the log." \
"Entities become unavailable. They are available again within about 10 s after the Apple TV
has started.
After a connection of 30 s or more, the log shows 'reconnecting at once' first. Then it shows
'reconnect in' while the Apple TV is off, then 'connected'. The waits grow to at most 5000 ms.
The first ones can be 50 ms: the time of a long try counts as part of the wait." \
"recent_log 'reconnect|connected|closed|not found|WARN|ERROR' 25"

# ---------------------------------------------------------------- reconfigure

step "Reconfigure: pair again" \
"Look at the TV." \
"Reconfigure with 'Advanced setup' ticked, choose 'Pair a device again' and the device. Press Next.
When the PIN page shows, type one space as the PIN and press Next.
Then enter the PIN from the TV and press Next.
Then press Enter here to show the log." \
"A PIN shows on the TV. The space (an empty PIN) shows the PIN page again with an error.
The real PIN ends the setup with success. The log shows 'connected' after it.
The entities keep their ids (activities still work).
If no PIN shows: copy the log lines into the note." \
"recent_log 'pairing|paired|not found|discovery|invalid setup input|connected|WARN|ERROR' 20"

step "Wrong credentials" \
"On the Apple TV: Settings > Remotes and Devices > Remote App and Devices: remove this driver
(the name shown is the host name of the Mac)." \
"Restart the Apple TV or wait until the connection drops." \
"The driver stops reconnecting. The log shows 'pairing is not valid anymore'.
Then pair again now (repeat step 'Reconfigure: pair again'). The next steps need the connection." \
"recent_log 'pairing|auth|WARN|ERROR' 20"

# ---------------------------------------------------------------- identity

step "Link: the device ids change" \
"The driver runs and the Apple TV is connected." \
"Press Enter. The script stops the driver, replaces the stored device ids with ids that no
device has (as after a tvOS update), and starts the driver again. Wait 30 s." \
"The entities become unavailable. The log shows 'not found on the network'.
The driver has other entity ids until the step 'Link: choose the device again' is done." \
"fake_ids; sleep 30; recent_log 'not found|connected|WARN|ERROR'"

step "Link: choose the device again" \
"Step 'Link: the device ids change' is done." \
"Start the setup of the integration again (reconfigure). Choose
'Configure a device'. Press Next.
In 'Apple TV on the network', choose the Apple TV. Press Next.
Then press Enter here. The script shows the log, stops the driver, puts the real device ids
back and starts the driver again." \
"Setup ends with success. The log shows 'linked to' and then 'connected'.
With the real ids back, the entities are available again (activities still work)." \
"recent_log 'linked to|configuration changed|connected|not found|WARN|ERROR' 20; real_ids"

# ---------------------------------------------------------------- more

step "Siri two times in a row" \
"The Apple TV is on." \
"Hold the voice button and say: What is the weather. Release it.
Right away, hold it again and say: Open Settings. Release it.
Then press Enter here to show the log." \
"Both commands work. The log has no 'Siri failed' line (for example SiriActive)." \
"recent_log 'Siri|WARN|ERROR'"

step "Chapter select during playback" \
"A video with chapters plays (for example a movie in the Apple TV app)." \
"Watch the chapter select in the web configurator while the video plays.
Seek over a chapter start." \
"The current chapter changes at the chapter start and after the seek.
The chapter list stays the same." \
"recent_log 'WARN|ERROR'"

# ---------------------------------------------------------------- setup paths

step "Wrong PIN and cancel at the PIN page" \
"Look at the TV." \
"Start 'Pair a device again' ('Advanced setup' ticked) and choose the device. Press Next.
On the PIN page, enter 4 digits that are not the PIN on the TV. Press Next.
When the PIN page shows again, close the setup with the X (do not enter a PIN).
Wait 10 s. Then press Enter here to show the log." \
"The wrong PIN shows an error and a PIN page again. The setup does not hang.
After the cancel, the PIN goes away on the TV within some seconds.
The Apple TV is still connected with the pairing from before: the media player shows its
state and a button on the remote entity works." \
"recent_log 'pairing|paired|abort|invalid setup input|connected|WARN|ERROR' 20"

# ---------------------------------------------------------------- log level

step "Log level: debug for this driver only" \
"The Apple TV is connected." \
"Start the setup again with 'Advanced setup' ticked. Choose 'Change the log level' and then
'Debug for this driver only'. Finish the setup.
Press Play/Pause on the Remote two times.
Then press Enter here: the script restarts the driver and shows the newest debug lines." \
"The setup ends with success and the devices stay.
After the restart, the log still shows DEBUG lines of the driver (uc_intg_appletv) and of ratv
with a time after the restart." \
"start_driver; sleep 8; recent_log 'DEBUG' 6"

# ---------------------------------------------------------------- on the Remote

step "Portrait cover on the Remote" \
"A movie in the Apple TV app that has a poster (a tall image), for example from the Store tab." \
"Start the movie. Open the media player on the Remote and look at the cover for 20 s.
Then start a song in Music and look at the cover again. Then press Enter here to show the log." \
"The poster is shown whole and not stretched: it keeps its tall shape.
The cover changes to the square cover of the song, without the poster staying behind it." \
"recent_log 'artwork' 15"

step "Remote standby and Remote restart" \
"Something plays on the Apple TV. The media player is open on the Remote." \
"Put the Remote on the table until its screen is off, wait 1 minute, then pick it up.
Look at the media player.
Then restart the Remote from its power menu. When it is up again, open the media player.
Then press Enter here to show the log." \
"After the standby and after the restart: the media player shows the right state, title and
cover within some seconds. No entity stays unavailable. Play/Pause works at once." \
"recent_log 'subscribe|standby|connected|WARN|ERROR' 20"

if [[ "$ON_REMOTE" = 1 ]]; then
    step "Log export of the Remote" \
"The log level 'Debug for this driver only' is set (step 'Log level: debug for this driver only')." \
"In the web configurator, open the logs of the Remote and export them to a file.
Put the file in the folder of this repository. Its name starts with UCR3_logs." \
"The file has lines of the integration from this test run. The Remote shows the levels one
step higher: info lines of the driver as NOTICE, debug lines as INFO.
There are INFO lines of uc_intg_appletv and of ratv from after the change of the log level."
else
    # Keep the step numbers the same in all modes. The export of the Remote has driver lines only
    # when the driver runs on the Remote.
    STEP=$((STEP + 1))
    if [[ -n "$SELECTION" ]] && selected "$STEP"; then
        echo "Step $STEP (Log export of the Remote) is used only when the driver runs on the Remote."
    fi
fi

# ---------------------------------------------------------------- press-and-hold

if [[ "$ON_REMOTE" != 1 ]]; then
    hold_log="read -r -p 'Do the steps above, then press Enter to show the log: ' _"
    hold_log+=" && recent_log 'Press-and-hold|KeyDown|KeyUp|volume_down|WARN|ERROR' 30"
    if [[ "$IDE" = 1 ]]; then
        hold_prepare="In RustRover, add UC_PRESS_AND_HOLD=1 to the environment variables of the run
configuration and restart the driver. Remove it again after this step. Press Enter, do the steps
below, and press Enter again to show the log."
        hold_command="$hold_log"
    else
        hold_prepare="Press Enter: the script starts the driver again with UC_PRESS_AND_HOLD=1. Then do
the steps below, and press Enter again to show the log."
        hold_command="PRESS_AND_HOLD=1 && start_driver && $hold_log"
    fi
    step "Press-and-hold (optional)" \
"Apple TV on the Home Screen with many apps. The volume is not low. Optional: s + Enter skips it.
It needs a Remote firmware newer than 2.15.0.
$hold_prepare" \
"Wait until the entities are available again. Open the remote entity.
Cursor: hold DPAD down for about 2 seconds, then release it.
Volume: hold the physical volume down button for about 2 seconds, then release it.
Media player: open the media player entity and hold the physical volume down button once more for
about 2 seconds, then release it." \
"The focus moves down fast while DPAD down is held, as with a long press on the Apple TV remote,
and stops at the release.
The volume only goes down, never up, and stops at the release.
At the press of a physical button the Remote sends one tap before the hold: one extra step at the
press is expected.
With the media player open, the volume goes down in the same way as with the remote entity open.
The log shows 'Press-and-hold is on', one KeyDown(Down) for the cursor hold, and no WARN or ERROR
line." \
"$hold_command"
else
    # Keep the step numbers the same in all modes. The driver on the Remote cannot get the variable.
    STEP=$((STEP + 1))
    if [[ -n "$SELECTION" ]] && selected "$STEP"; then
        echo "Step $STEP (Press-and-hold) is not used when the driver is installed on the Remote."
    fi
fi

# ---------------------------------------------------------------- end

step "Check the log for errors" \
"The steps above are done." \
"Press Enter to show warnings and errors from the driver log." \
"Each WARN or ERROR line is about a step above where something did not work.
Steps 'Apple TV restart and reconnect', 'Wrong credentials', 'Siri off on the Apple TV' and
'Wrong PIN and cancel at the PIN page' can cause WARN lines on purpose.
In the note: copy lines that you cannot connect to a step." \
"recent_log 'WARN|ERROR' 40"

save "" "Done."
echo
echo "All steps done. Results: $RESULTS"
exit
}
