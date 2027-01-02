// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Test program that acts as the Remote. It starts the driver, sets it up with a real Apple TV
//! and runs the checks over the WebSocket. Some checks ask the owner on the terminal, for example
//! to start the right video. Without a terminal they skip the question. `third_party`,
//! `atv_restart`, `conn_lost`, `wrong_creds`, `hold`, `hold_lost`, `hold_media_player`,
//! `standby_run`, `unreachable`, `key_up_standby`, `key_up_awake`, `hold_pace`, `skip_ways`,
//! `open_url`, `captions_toggle`, `app_icons`, `icon_fallback`, `launch_unlisted`,
//! `now_playing_fields`, `channel_fields`, `wake_image`, `play_pause_ways`, `play_pause_home`,
//! `play_pause_reconnect`, `mute_key`, `setup_search`, `siri_remote_wake`, `airplay_password`,
//! `airplay_password_setting`, `home_only_access` and `apple_music_play` run only when `--only`
//! names them.
//!
//! The driver pairing comes from a `config.json` of the driver: the setup restores it as a
//! backup. Values are compared with a second connection that has its own pairing, see
//! [`oracle`].
//!
//! Before the driver starts, it is built with [`build_args`], unless `--no-build` or `--driver`
//! is given. The build uses the dev profile, or the release profile with `--release`.
//!
//! Usage:
//! - `remote-sim pair <address> [--credentials <path>]`: pair the second connection one time.
//! - `remote-sim pair-driver <address> [--config <path>] [--driver <path>] [--no-build] [--release]
//!   [--port <port>] [--wrong-pin] [--wrong-password]`: pair the driver through its setup flow and
//!   save its `config.json` as `--config`. An old file is kept as `<config>.old-<unix time>`. With
//!   `--wrong-pin` it first sends the wrong PIN 0000 two times and expects the PIN page again each
//!   time. With `--wrong-password` it first sends one wrong AirPlay password and expects the
//!   password page again.
//! - `remote-sim pin-retry <address> [--credentials <path>]`: probe what tvOS does after a wrong
//!   PIN, see the README.
//! - `remote-sim <address> [--config <path>] [--driver <path>] [--credentials <path>] [--only a,b]
//!   [--skip a,b] [--no-power] [--no-build] [--release] [--port <port>] [--siri-hold] [--music-url
//!   <url>] [--interface <address>] [--search-address <address>] [--launch-ids a,b]
//!   [--play-pause-app <name>] [--song-id <id>] [--wrong-password]`
//!
//! For an Apple TV with `Require Password` on, the environment variable `AIRPLAY_PASSWORD` has
//! its AirPlay password, see [`oracle::PASSWORD_VAR`]. The tool never logs it. `--wrong-password`
//! is the only way to send a wrong AirPlay password: the Apple TV locks its password check after
//! 7 wrong passwords. It needs `pair-driver` or `--only airplay_password`.
//!
//! `--siri-hold` sends 1500 ms of silence after the speech instead of 300 ms, like a user who
//! holds the button past the end of listening. On tvOS 27.2.1 this leaves the dimmed Siri
//! overlay on the Apple TV, which blocks navigation until Siri and then Back twice are pressed.
//! It is for testing that.
//!
//! `--music-url` is the `music.apple.com` link that `open_url` opens on the Apple TV.
//!
//! `--song-id` is the catalog song id that `apple_music_play` plays through the driver.
//!
//! `--launch-ids a,b` adds bundle ids to the ones that `launch_unlisted` tries.
//! `--play-pause-app <name>` is the app that `play_pause_ways` and `play_pause_home` open, by its
//! name in the source list. Without it they open Music.

#![deny(clippy::print_stdout, clippy::print_stderr)]

mod checks;
mod driver;
mod oracle;
mod ws;

use driver::Driver;
use std::fmt::{self, Display};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use ws::Client;

/// All steps in the order of [`run`].
const STEPS: [&str; 79] = [
    "metadata",
    "setup_input",
    "setup",
    "entities",
    "states",
    "position_sends",
    "values",
    "remote_ui",
    "standby",
    "remote_wake",
    "quick_wake",
    "remote_commands",
    "simple_commands",
    "app_select",
    "volume",
    "item_position",
    "playback",
    "languages",
    "artwork",
    "wake_command",
    "wake_artwork",
    "wake_flicker",
    "screensaver_play",
    "speed",
    "unlisted",
    "features",
    "home_playing",
    "wake_home",
    "sleep_clear",
    "home_source",
    "suspended_wake",
    "third_party",
    "siri_wake",
    "siri_direct",
    "siri_cases",
    "siri_suspended",
    "siri_asleep",
    "power",
    "browse",
    "abort_setup",
    "configure",
    "backup_restore",
    "unsubscribe_all",
    "driver_restart",
    "debug_log",
    "config_file",
    "broken_config",
    "atv_restart",
    "conn_lost",
    "wrong_creds",
    "hold",
    "hold_lost",
    "hold_media_player",
    "standby_run",
    "unreachable",
    "key_up_standby",
    "key_up_awake",
    "hold_pace",
    "skip_ways",
    "open_url",
    "captions_toggle",
    "app_icons",
    "icon_fallback",
    "launch_unlisted",
    "now_playing_fields",
    "channel_fields",
    "wake_image",
    "play_pause_ways",
    "play_pause_home",
    "play_pause_reconnect",
    "mute_key",
    "setup_search",
    "siri_remote_wake",
    "airplay_password",
    "airplay_password_setting",
    "home_only_access",
    "apple_music_play",
    "restore_power",
    "log",
];
/// Steps that set up the driver and connect it. The other checks need them.
const BASE_STEPS: [&str; 3] = ["setup", "entities", "states"];
/// Steps at the end that set the Apple TV back and check the driver log. They also run after a
/// stop with a signal, see [`run`].
const END_STEPS: [&str; 2] = ["restore_power", "log"];

/// Steps that run only when `--only` names them.
const OPT_IN_STEPS: [&str; 31] = [
    "third_party",
    "atv_restart",
    "conn_lost",
    "wrong_creds",
    "hold",
    "hold_lost",
    "hold_media_player",
    "standby_run",
    "unreachable",
    "key_up_standby",
    "key_up_awake",
    "hold_pace",
    "skip_ways",
    "open_url",
    "captions_toggle",
    "app_icons",
    "icon_fallback",
    "launch_unlisted",
    "now_playing_fields",
    "channel_fields",
    "wake_image",
    "play_pause_ways",
    "play_pause_home",
    "play_pause_reconnect",
    "mute_key",
    "setup_search",
    "siri_remote_wake",
    "airplay_password",
    "airplay_password_setting",
    "home_only_access",
    "apple_music_play",
];

/// A step runs if `--only` is empty or names it, or if it is in [`BASE_STEPS`] or
/// [`END_STEPS`]. A step of [`OPT_IN_STEPS`] runs only if `--only` names it. `--skip` wins.
fn selected(only: &[String], skip: &[String], name: &str) -> bool {
    let named = only.iter().any(|n| n == name);
    let runs = if OPT_IN_STEPS.contains(&name) {
        named
    } else {
        only.is_empty() || BASE_STEPS.contains(&name) || END_STEPS.contains(&name) || named
    };
    runs && !skip.iter().any(|n| n == name)
}

/// If the step `name` runs. After a stop of the checks with a signal (`stopped`), only the
/// [`END_STEPS`] that [`selected`] allows run. Else [`selected`] tells.
fn runs(only: &[String], skip: &[String], stopped: bool, name: &str) -> bool {
    selected(only, skip, name) && (!stopped || END_STEPS.contains(&name))
}

const USAGE: &str = "Usage:
  remote-sim pair <address> [--credentials <path>]
  remote-sim pin-retry <address> [--credentials <path>]
  remote-sim pair-driver <address> [--config <path>] [--driver <path>] [--no-build]
             [--release] [--port <port>] [--wrong-pin] [--wrong-password]
  remote-sim <address> [--config <path>] [--driver <path>] [--credentials <path>]
             [--only a,b] [--skip a,b] [--no-power] [--no-build] [--release] [--port <port>]
             [--siri-hold] [--music-url <url>] [--interface <address>]
             [--search-address <address>] [--launch-ids a,b] [--play-pause-app <name>]
             [--song-id <id>] [--wrong-password]
  AIRPLAY_PASSWORD: the AirPlay password of an Apple TV with Require Password on";

/// The repository folder of the driver.
fn repo_root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("tools/remote-sim is in the repository")
}

/// Arguments of `cargo` that build the driver: the dev profile, or the release profile with
/// `release`.
const fn build_args(release: bool) -> &'static [&'static str] {
    if release {
        &["build", "--release", "--locked"]
    } else {
        &["build", "--locked"]
    }
}

/// Argument of `cargo` that writes the build messages as JSON lines to stdout. The diagnostics and
/// the progress go to stderr as text.
const MESSAGE_ARG: &str = "--message-format=json-render-diagnostics";

/// Name of the driver binary.
const BIN_NAME: &str = "uc-intg-appletv";

/// Build the driver with [`build_args`] and return the path of the binary that cargo gives. It
/// is in the target folder of cargo, for example from `CARGO_TARGET_DIR`. The diagnostics and the
/// progress of cargo go to the terminal.
async fn build_driver(release: bool) -> Result<PathBuf, String> {
    let manifest = repo_root().join("Cargo.toml");
    let build_args = build_args(release);
    out(format_args!(
        "Building the driver: cargo {} --manifest-path {}",
        build_args.join(" "),
        manifest.display()
    ));
    let build = tokio::task::spawn_blocking(move || -> std::io::Result<_> {
        use std::io::BufRead;
        let mut child = std::process::Command::new("cargo")
            .args(build_args)
            .arg(MESSAGE_ARG)
            .arg("--manifest-path")
            .arg(&manifest)
            .current_dir(repo_root())
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .spawn()?;
        let mut bin = None;
        if let Some(stdout) = child.stdout.take() {
            // All output is read, so cargo never waits on a full pipe. Bytes that are not UTF-8
            // become U+FFFD.
            for line in std::io::BufReader::new(stdout).split(b'\n') {
                let line = match line {
                    Ok(line) => line,
                    Err(e) => {
                        // Without the output, the build result is not known: stop cargo.
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(e);
                    }
                };
                if let Some(path) = artifact_executable(&String::from_utf8_lossy(&line)) {
                    bin = Some(path);
                }
            }
        }
        Ok((child.wait()?, bin))
    });
    let (status, bin) = build
        .await
        .map_err(|e| e.to_string())
        .and_then(|r| r.map_err(|e| e.to_string()))
        .map_err(|e| {
            format!(
                "cannot run cargo to build the driver: {e}. Use --no-build to start the driver as \
                 it is"
            )
        })?;
    if !status.success() {
        return Err(format!(
            "the driver build failed ({status}). Fix the build, or use --no-build to start the \
             driver as it is"
        ));
    }
    bin.ok_or_else(|| {
        format!("cargo did not name the {BIN_NAME} binary. Use --driver <path> to start it")
    })
}

/// The path of the driver binary in a JSON message of cargo. `None` for other messages.
fn artifact_executable(line: &str) -> Option<PathBuf> {
    // Most messages have no binary: they are not parsed.
    if !line.contains("\"executable\":\"") {
        return None;
    }
    let message: serde_json::Value = serde_json::from_str(line).ok()?;
    let is_bin = message["reason"] == "compiler-artifact"
        && message["target"]["name"] == BIN_NAME
        && message["target"]["kind"]
            .as_array()
            .is_some_and(|kinds| kinds.iter().any(|k| k == "bin"));
    is_bin
        .then(|| message["executable"].as_str().map(PathBuf::from))
        .flatten()
}

/// A failed or skipped check.
pub struct Fail {
    pub msg: String,
    pub skip: bool,
}

impl Fail {
    pub fn new(msg: impl Into<String>) -> Self {
        Self {
            msg: msg.into(),
            skip: false,
        }
    }

    pub fn skip(msg: impl Into<String>) -> Self {
        Self {
            msg: msg.into(),
            skip: true,
        }
    }
}

impl<E: std::error::Error> From<E> for Fail {
    fn from(e: E) -> Self {
        Self::new(e.to_string())
    }
}

impl Display for Fail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.msg)
    }
}

/// Result of a check: a note for the report.
pub type Check = Result<String, Fail>;

/// Where the driver binary comes from.
#[derive(Debug, PartialEq, Eq)]
pub enum Build {
    /// Built with [`build_args`] before the start.
    Cargo,
    /// `--no-build`: [`repo_bin`] as it is.
    Repo,
    /// `--driver <path>`: that binary as it is. It wins over `--no-build` and `--release`.
    Custom(PathBuf),
}

/// The binary of the driver in the target folder of the repository: of the dev profile, or of
/// the release profile with `release`.
fn repo_bin(release: bool) -> PathBuf {
    let profile = if release { "release" } else { "debug" };
    repo_root().join("target").join(profile).join(BIN_NAME)
}

pub struct Options {
    pub pair: bool,
    pub pin_retry: bool,
    pub pair_driver: bool,
    pub address: Option<IpAddr>,
    /// `config.json` of the driver with the pairing to use.
    pub config: PathBuf,
    /// Where the driver binary comes from.
    pub build: Build,
    /// `--release`: the build and `--no-build` use the release profile, not the dev profile.
    pub release: bool,
    /// Pairing of the second connection.
    pub credentials: PathBuf,
    pub only: Vec<String>,
    pub skip: Vec<String>,
    pub no_power: bool,
    /// 1500 ms of silence after the speech instead of 300 ms. On tvOS 27.2.1 this leaves the
    /// dimmed Siri overlay on the Apple TV, which blocks navigation until Siri and then Back
    /// twice are pressed. It is for testing that.
    pub siri_hold: bool,
    /// The `music.apple.com` link that the `open_url` step opens.
    pub music_url: Option<String>,
    /// The catalog song id that the `apple_music_play` step plays through the driver.
    pub song_id: Option<u64>,
    /// Address that the `setup_search` step types into the setup.
    pub search_address: Option<IpAddr>,
    /// More bundle ids for the `launch_unlisted` step.
    pub launch_ids: Vec<String>,
    /// The app that `play_pause_ways` and `play_pause_home` open, by its name in the source
    /// list. Music without it.
    pub play_pause_app: Option<String>,
    /// `pair-driver` sends the wrong PIN 0000 two times first and expects the PIN page again each
    /// time.
    pub wrong_pin: bool,
    /// The only way to send a wrong AirPlay password: the Apple TV locks its password check
    /// after 7 wrong passwords. `pair-driver` sends one wrong password first and expects the
    /// password page again. The `airplay_password` step starts the driver with a wrong password
    /// after its step with the right one passed: the driver sends it 1 or 2 times.
    pub wrong_password: bool,
    pub port: u16,
    /// The address that the driver listens on and the tool connects to.
    pub interface: IpAddr,
}

pub struct Ctx {
    pub opt: Options,
    pub client: Client,
    pub driver: Driver,
    /// The second connection to the Apple TV.
    pub oracle: Option<oracle::Oracle>,
    /// Device key in the entity ids.
    pub key: String,
    /// The Apple TV was on at the start.
    pub was_on: bool,
    /// Questions to the owner in the current step and the answers, for the report.
    pub answers: Vec<String>,
    /// Notes of the current step, for the report.
    pub notes: Vec<String>,
    /// Set when the current step left out a compare with the second connection, because its MRP
    /// is closed. The step result then gets the [`NO_MRP_NOTE`].
    pub no_mrp_compare: std::cell::Cell<bool>,
    /// Speech for the Siri checks, 16 kHz mono 16 bit PCM with the silence. Made once.
    pub siri_pcm: Option<Vec<u8>>,
    /// Lines of the terminal, from [`checks::stdin_lines`].
    pub stdin: Option<tokio::sync::mpsc::UnboundedReceiver<String>>,
    /// The least content that was not started: the owner skipped, or there was no terminal to
    /// ask. With the reason. Checks that need it or more skip without asking.
    pub declined: Option<(oracle::Content, String)>,
    /// The app that last had the state Playing (or a paused movie that a check accepted), seen
    /// when the second connection started or when a check found its content. A check opens it
    /// again when nothing plays or the item has no title.
    pub played_app: Option<String>,
    /// A check found a video or a movie. Later prompts for any playback ask for a video.
    pub video_seen: bool,
    /// The device key and the configuration file after the base steps, for
    /// [`checks::after_stop`]. `None` before that.
    pub good: Option<checks::Good>,
    /// Session id of a voice session that can be open on the driver: a Siri check sent
    /// `voice_start` and no end message after it. `None` when the end message was sent, also
    /// after a failed `voice_start`. After another error that returns before the end message, it
    /// stays set, so [`checks::after_stop`] still sends the end message.
    pub voice_session: Option<u32>,
    /// How many driver log lines of an AirPlay password that the Apple TV did not accept are
    /// expected, because the `airplay_password` step sent a wrong password on purpose. One line
    /// more stops the checks, see [`Ctx::stop_on_password_line`].
    pub wrong_lines: usize,
    /// The driver log has a line of an AirPlay password that the Apple TV did not accept, and
    /// no check expects it. Only the [`END_STEPS`] run from then on.
    password_stop: bool,
    /// The results file of this run.
    results: PathBuf,
    /// The step that runs, and its start.
    running: Option<(&'static str, Instant)>,
    /// The first signal, if it came before the end of the last step, see [`run`].
    first: Option<First>,
    report: Vec<String>,
    failed: usize,
    skipped: usize,
}

/// Note in a step result when a compare with the second connection was left out.
const NO_MRP_NOTE: &str = "the second connection has no MRP: the playback state, the rate, now \
                           playing and the volume are not compared with it";

impl Ctx {
    pub fn mp(&self) -> String {
        format!("media_player.{}", self.key)
    }

    pub fn remote(&self) -> String {
        format!("remote.{}", self.key)
    }

    pub fn voice(&self) -> String {
        format!("voice_assistant.{}", self.key)
    }

    pub fn select(&self, kind: &str) -> String {
        format!("select.{}.{kind}", self.key)
    }

    pub fn sensor(&self, kind: &str) -> String {
        format!("sensor.{}.{kind}", self.key)
    }

    /// Connect a new Remote, like a Remote that wakes up. The checks send the `connect` event
    /// after the subscription, as the Remote does.
    pub async fn reconnect(&mut self) -> Result<(), Fail> {
        self.client = Client::connect(self.driver.addr()).await?;
        Ok(())
    }

    fn runs(&self, name: &str) -> bool {
        runs(&self.opt.only, &self.opt.skip, self.stopped(), name)
    }

    /// Run a check and print the result. Returns false for a failure.
    async fn step(
        &mut self,
        name: &'static str,
        check: impl AsyncFnOnce(&mut Self) -> Check,
    ) -> bool {
        if !self.runs(name) || (self.password_stop && !END_STEPS.contains(&name)) {
            return true;
        }
        checks::reopen_mrp(self).await;
        let start = Instant::now();
        self.running = Some((name, start));
        let result = check(self).await;
        self.running = None;
        let ms = start.elapsed().as_millis();
        let (tag, note) = match result {
            Ok(note) => ("PASS", note),
            Err(f) if f.skip => {
                self.skipped += 1;
                ("SKIP", f.msg)
            }
            Err(f) => {
                self.failed += 1;
                ("FAIL", f.msg)
            }
        };
        let line = if note.is_empty() {
            format!("{tag}  {name} ({ms} ms)")
        } else {
            format!("{tag}  {name} ({ms} ms): {note}")
        };
        self.finish_line(line);
        self.stop_on_password_line();
        tag != "FAIL"
    }

    /// The guard against a lock of the password check of the Apple TV, after each step: when the
    /// driver log has a line of an AirPlay password that the Apple TV did not accept and no
    /// check expects it, see [`checks::refused_line`], no other check starts. Only the
    /// [`END_STEPS`] still run: they do not start the driver, so the driver sends the password
    /// no more. The report gets a `STOP` line, and the run counts as failed.
    fn stop_on_password_line(&mut self) {
        if self.password_stop {
            return;
        }
        let Some(line) = checks::refused_line(self) else {
            return;
        };
        self.password_stop = true;
        self.failed += 1;
        self.finish_line(password_stop_text(&self.opt.config, &line));
    }

    /// Add the owner answers and the notes of the current step to `line`, show the line and add
    /// it to the report. The answers and notes are then empty for the next step.
    fn finish_line(&mut self, mut line: String) {
        if !self.answers.is_empty() {
            line.push_str(" [owner: ");
            line.push_str(&self.answers.join("; "));
            line.push(']');
            self.answers.clear();
        }
        if self.no_mrp_compare.take() {
            self.notes.push(NO_MRP_NOTE.to_owned());
        }
        if !self.notes.is_empty() {
            line.push_str(" [note: ");
            line.push_str(&self.notes.join("; "));
            line.push(']');
            self.notes.clear();
        }
        out(&line);
        self.report.push(line);
    }

    /// Mark the checks as stopped by the signal `stop`, so that only the [`END_STEPS`] run from
    /// here on. Returns the step that was running and the time it ran.
    fn stop(&mut self, stop: Stop) -> Option<(&'static str, Duration)> {
        self.first = Some(First::Stopped(stop));
        self.take_running()
    }

    /// A signal stopped the checks.
    const fn stopped(&self) -> bool {
        checks_stopped(self.first)
    }

    /// The summary line of this run, see [`summary_text`].
    fn summary(&self, end: End) -> String {
        summary_text(self.failed, self.skipped, self.first, end)
    }

    /// The step that runs and the time it ran. The step counts as not running after this.
    fn take_running(&mut self) -> Option<(&'static str, Duration)> {
        self.running
            .take()
            .map(|(name, start)| (name, start.elapsed()))
    }

    /// Add the `STOP` line for the step `running` of [`Ctx::stop`], which the signal `stop`
    /// stopped. `ready` is the result of [`checks::after_stop`]. The answers and notes of the
    /// stopped step go into the line.
    fn stop_line(
        &mut self,
        running: Option<(&'static str, Duration)>,
        stop: Stop,
        ready: Result<(), Fail>,
    ) {
        let ready = ready.as_ref().map_err(|e| e.msg.as_str()).copied();
        self.finish_line(stop_text(running, stop, ready));
    }
}

/// The `STOP` line of the report after the signal `stop`. `running` is the stopped step and the
/// time it ran, `None` between two steps. `ready` has the error of [`checks::after_stop`].
fn stop_text(running: Option<(&str, Duration)>, stop: Stop, ready: Result<(), &str>) -> String {
    let stop = stop.name();
    let mut line = match running {
        Some((name, ran)) => format!(
            "STOP  {name} ({} ms): stopped by {stop}. {STOP_LEFT}",
            ran.as_millis()
        ),
        None => format!("STOP  stopped by {stop} between two steps"),
    };
    if let Err(e) = ready {
        line.push_str(". The driver is not ready for the end steps: ");
        line.push_str(e);
    }
    line
}

/// The `STOP` line of the report when the driver log has `line`, a line of an AirPlay password
/// that the Apple TV did not accept. `config` is the pairing file of `--config`.
fn password_stop_text(config: &Path, line: &str) -> String {
    format!(
        "STOP  the driver log has a line of an AirPlay password that the Apple TV did not \
         accept. No other check starts, because the Apple TV locks its password check after 7 \
         wrong passwords. Check {var} and the password in {config}; `pair-driver` stores the \
         password of {var} there. Line: {line}",
        var = oracle::PASSWORD_VAR,
        config = config.display()
    )
}

/// The `STOP` line of the report for the step `name`, which ran for `ran`, when the signal `stop`
/// ends the tool at once. `first`: this signal stopped the step before, and `stop` came before
/// the end steps. The end steps do not run to their end, so the line does not have
/// [`STOP_LEFT`].
fn hard_stop_text(name: &str, ran: Duration, stop: Stop, first: Option<Stop>) -> String {
    let ms = ran.as_millis();
    let stop = stop.name();
    match first {
        Some(first) => format!(
            "STOP  {name} ({ms} ms): stopped by {}, then {stop} came before the end steps",
            first.name()
        ),
        None => format!("STOP  {name} ({ms} ms): stopped by {stop}"),
    }
}

/// What the end steps do not set back after a stop in the middle of a step.
const STOP_LEFT: &str = "The end steps only turn the Apple TV off if it was off at the start: \
    an Apple TV that this step turned off stays off. Check by hand what this step changes, for \
    example the power, the playback, the app in front or a Siri answer on the TV";

/// The end of the summary after a stop signal that came after the last step. The name of the
/// signal comes before it.
const LATE_STOP_TEXT: &str = " after the last step";

/// The part of the summary after a first stop signal that came while the end steps ran. The name
/// of the signal comes before it.
const NOTED_SUMMARY_TEXT: &str = " while the end steps ran";

/// The text after the first stop signal while the base or middle steps run. The name of the
/// signal comes before it, [`SECOND_STOP_TEXT`] after it.
const STOP_TEXT: &str = "the checks stop. The end steps restore_power and log still run, unless \
    --skip names them, with a new start of the driver";

/// The text after a first stop signal that comes while the end steps run. The name of the signal
/// comes before it, [`SECOND_STOP_TEXT`] after it.
const NOTED_STOP_TEXT: &str = "the end steps run to their end, then the tool ends";

/// What a second stop signal does. It comes after [`STOP_TEXT`] and [`NOTED_STOP_TEXT`].
const SECOND_STOP_TEXT: &str = "Press Ctrl-C to end the tool at once. SIGTERM and SIGQUIT do the \
    same, a SIGHUP is ignored";

/// The text for the first SIGHUP that does not count, see [`Stops`].
const HANGUP_LEFT_OUT_TEXT: &str = "SIGHUP: ignored, it came after another signal";

/// The text after a second stop signal that is not SIGHUP. It ends the tool while
/// [`checks::after_stop`] or the end steps run. The name of the signal comes before it.
const HARD_STOP_TEXT: &str = "the tool ends at once. The Apple TV may not be set back: check \
    the power by hand. The results file has the checks until now and is not complete";

/// The text after a stop signal before the first check.
const EARLY_STOP_TEXT: &str = "the tool ends before the first check";

/// The text after a stop signal in `pair-driver`. `config` is the pairing file of `--config`,
/// `driver_config` the configuration file of the driver in its folder.
fn pair_stop_text(config: &Path, driver_config: &Path) -> String {
    format!(
        "the driver pairing is stopped. {config} can be the old or the new pairing file. If the \
         PIN was accepted, the new pairing can be only in {config}.tmp or in {driver_config}",
        config = config.display(),
        driver_config = driver_config.display()
    )
}

/// A signal that stops the tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(unix),
    allow(dead_code, reason = "only the unix signals make all variants")
)]
enum Stop {
    /// Ctrl-C on the terminal (SIGINT).
    CtrlC,
    /// SIGTERM.
    Terminate,
    /// SIGHUP, for example when the terminal closes.
    Hangup,
    /// SIGQUIT, for example Ctrl-\ on the terminal.
    Quit,
}

impl Stop {
    /// Exit code of the tool for this signal: 128 plus the signal number.
    const fn exit_code(self) -> i32 {
        match self {
            Self::CtrlC => 130,
            Self::Terminate => 143,
            Self::Hangup => 129,
            Self::Quit => 131,
        }
    }

    /// Name of the signal in the texts.
    const fn name(self) -> &'static str {
        match self {
            Self::CtrlC => "Ctrl-C",
            Self::Terminate => "SIGTERM",
            Self::Hangup => "SIGHUP",
            Self::Quit => "SIGQUIT",
        }
    }
}

/// The stop signals of the process. `main` makes one before the first start of the driver and
/// uses it until the process ends: the driver has its own process group and gets no signal of
/// the terminal, so each signal must end with a stopped driver. One task listens from
/// [`Stops::listen`] on, so a signal between two waits is kept.
///
/// A SIGHUP counts only as the first signal. After another signal (also a SIGHUP) it is left
/// out, so it never ends the tool at once: a terminal that closes must not end the end steps,
/// which set the Apple TV back.
struct Stops {
    signals: tokio::sync::mpsc::UnboundedReceiver<Stop>,
    /// A signal came.
    seen: bool,
    /// A SIGHUP was left out, and [`HANGUP_LEFT_OUT_TEXT`] was shown.
    left_out: bool,
}

impl Stops {
    /// Start to listen. On unix, SIGINT, SIGTERM, SIGHUP and SIGQUIT are taken when this
    /// returns: from then on they do not end the process by themselves. On other systems only
    /// Ctrl-C is taken, at the first run of the task, which is at the next wait of the caller.
    /// On unix, a signal that cannot be taken keeps its default action, and a line on stderr
    /// says so.
    fn listen() -> Self {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        #[cfg(unix)]
        {
            use tokio::signal::unix::{Signal, SignalKind, signal};
            let take = |kind, stop: Stop| {
                signal(kind)
                    .inspect_err(|e| say(format_args!("cannot listen for {}: {e}", stop.name())))
                    .ok()
            };
            // The next signal of `signal`. `None` if the signal was not taken.
            async fn recv(signal: &mut Option<Signal>) -> Option<()> {
                signal.as_mut()?.recv().await
            }
            let mut interrupt = take(SignalKind::interrupt(), Stop::CtrlC);
            let mut terminate = take(SignalKind::terminate(), Stop::Terminate);
            let mut quit = take(SignalKind::quit(), Stop::Quit);
            let mut hangup = take(SignalKind::hangup(), Stop::Hangup);
            tokio::spawn(async move {
                loop {
                    // SIGHUP is last: if it waits together with another signal, the other
                    // signal is sent first, so the SIGHUP does not count as the first signal.
                    let stop = tokio::select! {
                        biased;
                        Some(()) = recv(&mut interrupt) => Stop::CtrlC,
                        Some(()) = recv(&mut terminate) => Stop::Terminate,
                        Some(()) = recv(&mut quit) => Stop::Quit,
                        Some(()) = recv(&mut hangup) => Stop::Hangup,
                        else => break,
                    };
                    if tx.send(stop).is_err() {
                        break;
                    }
                }
            });
        }
        #[cfg(not(unix))]
        tokio::spawn(async move {
            while tokio::signal::ctrl_c().await.is_ok() && tx.send(Stop::CtrlC).is_ok() {}
        });
        Self::new(rx)
    }

    /// The stop signals that come out of `signals`.
    const fn new(signals: tokio::sync::mpsc::UnboundedReceiver<Stop>) -> Self {
        Self {
            signals,
            seen: false,
            left_out: false,
        }
    }

    /// True if `stop` counts: each signal but a SIGHUP that comes after another signal. The
    /// first SIGHUP that is left out gets a line on stderr.
    fn counts(&mut self, stop: Stop) -> bool {
        if !std::mem::replace(&mut self.seen, true) || stop != Stop::Hangup {
            return true;
        }
        if !std::mem::replace(&mut self.left_out, true) {
            say(HANGUP_LEFT_OUT_TEXT);
        }
        false
    }

    /// Wait for the next signal that counts. Never ends if no signal can be read.
    async fn next(&mut self) -> Stop {
        loop {
            match self.signals.recv().await {
                Some(stop) if self.counts(stop) => return stop,
                Some(_) => {}
                None => return std::future::pending().await,
            }
        }
    }

    /// A signal that waits and counts, if there is one. It takes that signal.
    fn try_next(&mut self) -> Option<Stop> {
        loop {
            let stop = self.signals.try_recv().ok()?;
            if self.counts(stop) {
                return Some(stop);
            }
        }
    }
}

/// The result of `work`, or the stop signal that came before `work` ended. `work` is dropped
/// where it waits when a signal comes. A signal that waits wins over `work`.
async fn until_stop<T>(stops: &mut Stops, work: impl Future<Output = T>) -> Result<T, Stop> {
    tokio::select! {
        biased;
        stop = stops.next() => Err(stop),
        done = work => Ok(done),
    }
}

/// Run `work`, the end steps, and return its result, or the signal that ends the tool at once.
/// `work` is then dropped where it waits. With `stopped` (a signal stopped the checks before),
/// each signal ends the tool and the second value is `None`. Else the first signal does not stop
/// `work`: [`NOTED_STOP_TEXT`] is shown and the signal is returned as the second value, and only
/// a second signal ends the tool.
/// A SIGHUP after another signal does not come out of `stops`, so it never ends the tool.
async fn to_end<T>(
    stops: &mut Stops,
    stopped: bool,
    work: impl Future<Output = T>,
) -> (Result<T, Stop>, Option<Stop>) {
    let mut work = std::pin::pin!(work);
    let mut noted = None;
    loop {
        match until_stop(stops, work.as_mut()).await {
            Ok(done) => return (Ok(done), noted),
            Err(stop) if stopped || noted.is_some() => return (Err(stop), noted),
            Err(stop) => {
                say(format_args!(
                    "\n{}: {NOTED_STOP_TEXT}. {SECOND_STOP_TEXT}",
                    stop.name()
                ));
                noted = Some(stop);
            }
        }
    }
}

/// Write `text` as a line to stderr. An error is ignored: after SIGHUP the terminal can be gone,
/// and `eprintln` would panic. All texts of the tool use this or [`out`], so a closed terminal or
/// pipe cannot end the tool before the end steps ran and the driver is stopped.
pub fn say(text: impl Display) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "{text}");
}

/// Write `text` as a line to stdout. An error is ignored, as in [`say`]: `println` would panic.
pub fn out(text: impl Display) {
    use std::io::Write;
    let _ = writeln!(std::io::stdout(), "{text}");
}

/// End the process at once after the signal `stop`, with `text` on stderr. The driver is stopped
/// first: the exit runs no drop.
async fn end_now(driver: &mut Driver, stop: Stop, text: &str) -> ! {
    say(format_args!("\n{}: {text}", stop.name()));
    driver.stop().await;
    std::process::exit(stop.exit_code());
}

/// End the process at once after the signal `stop`, which came while [`checks::after_stop`] or
/// the end steps ran. `stop` is a second signal and never a SIGHUP, see [`Stops`]. The driver is
/// stopped first: the exit runs no drop. Then the results file is written with the report until
/// now, a `STOP` line from [`hard_stop_text`] (with the owner answers and notes of the step,
/// also shown on the terminal), and a summary that says that the run is not complete. The
/// `STOP` line is for `cut`, the step that the first signal stopped, or else for the step that
/// runs. A failed write does not stop the exit.
async fn hard_stop(ctx: &mut Ctx, stop: Stop, cut: Option<(&'static str, Duration)>) -> ! {
    say(format_args!("\n{}: {HARD_STOP_TEXT}", stop.name()));
    ctx.driver.stop().await;
    let running = ctx.take_running();
    if let Some((name, ran)) = cut.or(running) {
        let first = cut_by(ctx.first, cut.is_some());
        ctx.finish_line(hard_stop_text(name, ran, stop, first));
    }
    password_search(ctx);
    let summary = ctx.summary(End::Hard(stop));
    show_results(&ctx.results, &ctx.report, &summary);
    std::process::exit(stop.exit_code());
}

/// In a run with [`oracle::PASSWORD_VAR`] set: search the driver log, the log of the tool
/// (`sim.log`) and the report for the AirPlay password and for the wrong password of
/// `--wrong-password`. Neither may be there. The report gets a line with the result, and a
/// place with a password counts as a failed check. A password in the report is replaced with
/// `***` first, so it is not written to the results file. Call it after the driver stopped,
/// before the results file is written. Returns false if a place has a password.
fn password_search(ctx: &mut Ctx) -> bool {
    use ratv::ExposeSecret;
    let Some(password) = oracle::airplay_password() else {
        return true;
    };
    let password = password.expose_secret();
    let secrets = [password.to_owned(), oracle::wrong_password(password)];
    let has_secret = |text: &str| secrets.iter().any(|s| text.contains(s.as_str()));
    let driver_log = driver::log::RawLog::whole(&ctx.driver);
    // Without `RUST_LOG` there is no `sim.log`.
    let sim_log = std::fs::read(ctx.driver.dir.join(SIM_LOG)).unwrap_or_default();
    let mut found = Vec::new();
    if secrets.iter().any(|s| driver_log.contains_anywhere(s)) {
        found.push("the driver log");
    }
    if has_secret(&String::from_utf8_lossy(&sim_log)) {
        found.push("the log of the tool");
    }
    if ctx.report.iter().any(|line| has_secret(line)) {
        found.push("the results");
    }
    for line in &mut ctx.report {
        for secret in &secrets {
            if line.contains(secret.as_str()) {
                *line = line.replace(secret.as_str(), "***");
            }
        }
    }
    let var = oracle::PASSWORD_VAR;
    if found.is_empty() {
        ctx.finish_line(format!(
            "PASS  password_search: the driver log, the log of the tool and the results do not \
             have the password of {var} or the wrong password"
        ));
    } else {
        ctx.failed += 1;
        ctx.finish_line(format!(
            "FAIL  password_search: {} has the password of {var} or the wrong password",
            found.join(" and ")
        ));
    }
    found.is_empty()
}

/// How a run ended, for [`summary_text`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    /// The run came to its end: no signal ended the tool at once and no signal came after the
    /// last step.
    Complete,
    /// The run came to its end, and this signal came after the last step.
    Late(Stop),
    /// This second signal ended the tool at once while [`checks::after_stop`] or the end steps
    /// ran.
    Hard(Stop),
}

/// The start of the summary after a signal that ended the tool at once.
const NOT_COMPLETE: &str = "NOT COMPLETE: the run was ended at once by ";

/// The first signal of a run, if it came before the end of the last step. It does not end the
/// tool at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum First {
    /// This signal stopped the checks.
    Stopped(Stop),
    /// This signal came while the end steps ran. It stopped no step.
    Noted(Stop),
}

impl First {
    /// The signal.
    const fn stop(self) -> Stop {
        match self {
            Self::Stopped(stop) | Self::Noted(stop) => stop,
        }
    }
}

/// True if the first signal `first` stopped the checks.
const fn checks_stopped(first: Option<First>) -> bool {
    matches!(first, Some(First::Stopped(_)))
}

/// The signal that stopped a step before the signal of [`hard_stop`] came, for
/// [`hard_stop_text`]. `cut`: [`hard_stop`] got the stopped step. `None` if `first` stopped no
/// step or if there is no stopped step.
const fn cut_by(first: Option<First>, cut: bool) -> Option<Stop> {
    match first {
        Some(First::Stopped(stop)) if cut => Some(stop),
        _ => None,
    }
}

/// The signal for the exit code of a run that came to its end: `late`, the signal after the last
/// step, else the signal of `first`.
fn exit_stop(first: Option<First>, late: Option<Stop>) -> Option<Stop> {
    late.or(first.map(First::stop))
}

/// The summary line of a run with the first signal `first`.
fn summary_text(failed: usize, skipped: usize, first: Option<First>, end: End) -> String {
    use fmt::Write;
    let mut summary = String::new();
    if let End::Hard(stop) = end {
        summary.push_str(NOT_COMPLETE);
        summary.push_str(stop.name());
        summary.push_str(", the Apple TV may not be set back. Until then: ");
    }
    let _ = write!(summary, "{failed} checks failed, {skipped} skipped");
    match first {
        Some(First::Stopped(stop)) => {
            summary.push_str(", stopped by ");
            summary.push_str(stop.name());
        }
        Some(First::Noted(stop)) => {
            summary.push_str(", ");
            summary.push_str(stop.name());
            summary.push_str(NOTED_SUMMARY_TEXT);
        }
        None => {}
    }
    if let End::Late(stop) = end {
        summary.push_str(", ");
        summary.push_str(stop.name());
        summary.push_str(LATE_STOP_TEXT);
    }
    summary
}

/// The text of the results file: the report lines, an empty line and the summary.
fn results_text(report: &[String], summary: &str) -> String {
    let mut text = report.join("\n");
    if !report.is_empty() {
        text.push('\n');
    }
    text.push('\n');
    text.push_str(summary);
    text.push('\n');
    text
}

/// Write the results file `file` with [`results_text`], then show the summary and the path of
/// the file, or the error of the write. Texts that cannot be shown are left out.
fn show_results(file: &Path, report: &[String], summary: &str) {
    let written = file
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(file, results_text(report, summary)));
    out(format_args!("\n{summary}"));
    match written {
        Ok(()) => out(format_args!("Results: {}", file.display())),
        Err(e) => say(format_args!("cannot write {}: {e}", file.display())),
    }
}

/// The exit code of a run that came to its end: the code of `stop`, the signal of
/// [`exit_stop`], else 1 if a check failed.
fn exit_code(failed: usize, stop: Option<Stop>) -> i32 {
    stop.map_or_else(|| i32::from(failed > 0), Stop::exit_code)
}

fn parse() -> Result<Options, String> {
    parse_from(std::env::args().skip(1))
}

/// Parses the arguments without the program name.
fn parse_from(args: impl Iterator<Item = String>) -> Result<Options, String> {
    let mut args = args.peekable();
    let mut opt = Options {
        pair: false,
        pin_retry: false,
        pair_driver: false,
        address: None,
        config: PathBuf::from("config.json"),
        build: Build::Cargo,
        release: false,
        credentials: PathBuf::from("remote-sim-credentials"),
        only: Vec::new(),
        skip: Vec::new(),
        no_power: false,
        siri_hold: false,
        music_url: None,
        song_id: None,
        search_address: None,
        launch_ids: Vec::new(),
        play_pause_app: None,
        wrong_pin: false,
        wrong_password: false,
        port: 19190,
        interface: IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
    };
    match args.peek().map(String::as_str) {
        Some("pair") => opt.pair = true,
        Some("pin-retry") => opt.pin_retry = true,
        Some("pair-driver") => opt.pair_driver = true,
        _ => {}
    }
    if opt.pair || opt.pin_retry || opt.pair_driver {
        args.next();
    }
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--config" => opt.config = args.next().ok_or("--config needs a path")?.into(),
            "--driver" => {
                opt.build = Build::Custom(args.next().ok_or("--driver needs a path")?.into());
            }
            "--credentials" => {
                opt.credentials = args.next().ok_or("--credentials needs a path")?.into();
            }
            "--only" => opt.only.extend(step_list("--only", args.next())?),
            "--skip" => opt.skip.extend(step_list("--skip", args.next())?),
            "--no-power" => opt.no_power = true,
            "--no-build" => {
                if opt.build == Build::Cargo {
                    opt.build = Build::Repo;
                }
            }
            "--release" => opt.release = true,
            "--siri-hold" => opt.siri_hold = true,
            "--music-url" => opt.music_url = Some(args.next().ok_or("--music-url needs a link")?),
            "--song-id" => {
                let id = args.next().ok_or("--song-id needs a catalog song id")?;
                opt.song_id = Some(id.parse().map_err(|_| "--song-id needs digits")?);
            }
            "--search-address" => {
                opt.search_address = Some(
                    args.next()
                        .and_then(|a| a.parse().ok())
                        .ok_or("--search-address needs an IP address")?,
                );
            }
            "--launch-ids" => {
                let ids = args.next().ok_or("--launch-ids needs bundle ids")?;
                opt.launch_ids = ids.split(',').map(str::to_owned).collect();
            }
            "--play-pause-app" => {
                opt.play_pause_app = Some(args.next().ok_or("--play-pause-app needs a name")?);
            }
            "--wrong-pin" => opt.wrong_pin = true,
            "--wrong-password" => opt.wrong_password = true,
            "--port" => {
                opt.port = args
                    .next()
                    .and_then(|p| p.parse().ok())
                    .ok_or("--port needs a number")?;
            }
            "--interface" => {
                opt.interface = args
                    .next()
                    .and_then(|a| a.parse().ok())
                    .ok_or("--interface needs an IP address")?;
            }
            other if other.starts_with('-') => return Err(format!("unknown option {other}")),
            other => {
                if let Some(first) = opt.address {
                    return Err(format!(
                        "more than one Apple TV address: {first} and {other}"
                    ));
                }
                opt.address = Some(
                    other
                        .parse()
                        .map_err(|_| format!("{other} is not an IP address"))?,
                );
            }
        }
    }
    if opt.address.is_none() {
        return Err("the Apple TV address is missing".into());
    }
    // A wrong password is sent only where a step is made for it.
    if opt.wrong_password {
        if opt.wrong_pin {
            return Err("--wrong-pin and --wrong-password cannot be used together".into());
        }
        let step = !opt.pair
            && !opt.pin_retry
            && !opt.pair_driver
            && opt.only.iter().any(|n| n == "airplay_password");
        if !opt.pair_driver && !step {
            return Err("--wrong-password needs pair-driver or --only airplay_password".into());
        }
    }
    Ok(opt)
}

/// Step names of `--only` or `--skip`, separated by commas. Spaces around a name are removed.
/// Refuses a missing value and unknown or empty names.
fn step_list(flag: &str, value: Option<String>) -> Result<Vec<String>, String> {
    let value = value.ok_or_else(|| format!("{flag} needs step names"))?;
    value
        .split(',')
        .map(str::trim)
        .map(|name| {
            if STEPS.contains(&name) {
                Ok(name.to_owned())
            } else {
                Err(format!(
                    "{flag}: unknown step {name:?}. Steps: {}",
                    STEPS.join(", ")
                ))
            }
        })
        .collect()
}

fn exit(message: impl Display) -> ! {
    say(message);
    std::process::exit(2);
}

/// Name of the file with the ratv log of the second connection, see [`start_log`].
const SIM_LOG: &str = "sim.log";

/// Writes the ratv log of the second connection to `sim.log` in `dir`. Only if `RUST_LOG` is set
/// and not empty; it selects what is logged.
fn start_log(dir: &Path) {
    if std::env::var_os("RUST_LOG").is_none_or(|v| v.is_empty()) {
        return;
    }
    let filter = match tracing_subscriber::EnvFilter::try_from_default_env() {
        Ok(filter) => filter,
        Err(e) => {
            say(format_args!("RUST_LOG not valid: {e}, no sim.log"));
            return;
        }
    };
    let path = dir.join(SIM_LOG);
    match std::fs::File::create(&path) {
        Ok(file) => {
            tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_writer(std::sync::Mutex::new(file))
                .with_ansi(false)
                .init();
            out(format_args!("Log of the tool: {}", path.display()));
        }
        Err(e) => say(format_args!("cannot create {}: {e}", path.display())),
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let opt = parse().unwrap_or_else(|e| exit(format_args!("{e}\n{USAGE}")));
    let Some(address) = opt.address else {
        exit(USAGE)
    };
    if opt.pair {
        if let Err(e) = oracle::pair(address, &opt.credentials).await {
            exit(format_args!("pairing failed: {e}"));
        }
        return;
    }
    if opt.pin_retry {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let results = repo_root().join(format!("test-results/pin-retry-{stamp}.txt"));
        if let Err(e) = oracle::pin_retry(address, &opt.credentials, &results).await {
            exit(format_args!("pin-retry failed: {e}"));
        }
        return;
    }
    // A busy port stops the run before the build.
    let driver_addr = std::net::SocketAddr::new(opt.interface, opt.port);
    if let Err(e) = driver::check_port_free(driver_addr).await {
        exit(&e.msg);
    }
    // Before the Apple TV is contacted: a failed build stops the run.
    let bin = driver_bin(&opt.build, opt.release)
        .await
        .unwrap_or_else(|e| exit(&e));
    if opt.build != Build::Cargo
        && let Some(text) = old_driver(&bin, &opt.build)
    {
        out(text);
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let dir = std::env::temp_dir().join(format!("remote-sim-{stamp}"));
    if let Err(e) = tokio::fs::create_dir_all(&dir).await {
        exit(format_args!("cannot create {}: {e}", dir.display()));
    }
    start_log(&dir);
    // Before the first start of the driver, so each stop signal ends with a stopped driver.
    let mut stops = Stops::listen();
    let mut driver = Driver::new(&bin, &dir, opt.port).with_interface(opt.interface);
    // `exit` skips drop, so the driver process is stopped first. Else it keeps the port.
    match until_stop(&mut stops, driver.start()).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            driver.stop().await;
            exit(&e.msg);
        }
        Err(stop) => end_now(&mut driver, stop, EARLY_STOP_TEXT).await,
    }
    let client = match until_stop(&mut stops, Client::connect(driver_addr)).await {
        Ok(Ok(client)) => client,
        Ok(Err(e)) => {
            driver.stop().await;
            exit(&e.msg);
        }
        Err(stop) => end_now(&mut driver, stop, EARLY_STOP_TEXT).await,
    };
    out(format_args!(
        "Driver log and configuration: {}",
        dir.display()
    ));
    let mut ctx = Ctx {
        opt,
        client,
        driver,
        oracle: None,
        key: String::new(),
        was_on: true,
        answers: Vec::new(),
        notes: Vec::new(),
        no_mrp_compare: std::cell::Cell::new(false),
        declined: None,
        played_app: None,
        video_seen: false,
        good: None,
        voice_session: None,
        wrong_lines: 0,
        password_stop: false,
        results: repo_root()
            .join("test-results")
            .join(format!("remote-sim-results-{stamp}.md")),
        running: None,
        first: None,
        siri_pcm: None,
        // Started at once on a terminal, so lines typed before a prompt are dropped. A run in the
        // background with a terminal stdin stops; use `< /dev/null` there.
        stdin: checks::terminal().then(checks::stdin_lines),
        report: Vec::new(),
        failed: 0,
        skipped: 0,
    };
    if ctx.opt.pair_driver {
        match until_stop(&mut stops, pair_driver(&mut ctx, stamp)).await {
            Ok(result) => {
                ctx.driver.stop().await;
                let clean = password_search(&mut ctx);
                if let Err(e) = result {
                    exit(format_args!("driver pairing failed: {e}"));
                }
                if !clean {
                    exit("the driver is paired, but a log has an AirPlay password");
                }
                return;
            }
            Err(stop) => {
                let text = pair_stop_text(&ctx.opt.config, &ctx.driver.config_file());
                end_now(&mut ctx.driver, stop, &text).await
            }
        }
    }
    run(&mut ctx, &mut stops).await;
    // A stop signal from here on: the close of the second connection is not awaited, the driver
    // is still stopped and the results file is still written. The file is written before the
    // summary is shown.
    let mut late = None;
    if let Some(oracle) = &ctx.oracle {
        late = until_stop(&mut stops, oracle.close()).await.err();
    }
    ctx.driver.stop().await;
    // Let the signal task run, so a signal that it took but did not send yet is seen.
    tokio::task::yield_now().await;
    late = late.or_else(|| stops.try_next());
    let end = late.map_or(End::Complete, End::Late);
    password_search(&mut ctx);
    let summary = ctx.summary(end);
    show_results(&ctx.results, &ctx.report, &summary);
    // A signal while the results file is written is ignored.
    let stop = exit_stop(ctx.first, late);
    std::process::exit(exit_code(ctx.failed, stop));
}

/// The driver binary for `build`. [`Build::Cargo`] builds it first. `release` chooses the
/// profile of [`Build::Cargo`] and of [`Build::Repo`]. A missing file of [`Build::Custom`] is an
/// error.
async fn driver_bin(build: &Build, release: bool) -> Result<PathBuf, String> {
    match build {
        Build::Cargo => build_driver(release).await,
        Build::Repo => existing_repo_bin(repo_bin(release)),
        Build::Custom(bin) if bin.is_file() => Ok(bin.clone()),
        Build::Custom(bin) => Err(format!("--driver: {} not found", bin.display())),
    }
}

/// `bin` for [`Build::Repo`], or an error if the file is missing.
fn existing_repo_bin(bin: PathBuf) -> Result<PathBuf, String> {
    if bin.is_file() {
        Ok(bin)
    } else {
        Err(format!(
            "{} not found. Build it or leave out --no-build, or use --driver <path>",
            bin.display()
        ))
    }
}

/// A warning if the driver binary is older than a file in `src` or `resources`, or than
/// `Cargo.toml`, `Cargo.lock` or `build.rs` of its repo. The repo is the folder above
/// `target/<profile>/` with a `Cargo.toml`. `None` if it is not older or not in a repo. For
/// [`Build::Repo`] the hint names the [`build_args`] of the profile and says to leave out
/// `--no-build`.
fn old_driver(bin: &std::path::Path, build: &Build) -> Option<String> {
    let built = std::fs::metadata(bin).ok()?.modified().ok()?;
    let profile = bin.parent()?.file_name()?.to_str()?;
    let root = bin.ancestors().nth(3)?;
    let root = if root.as_os_str().is_empty() {
        std::path::Path::new(".")
    } else {
        root
    };
    if !root.join("Cargo.toml").is_file() {
        return None;
    }
    let hint = match profile {
        _ if *build == Build::Repo => {
            let build_args = build_args(profile == "release").join(" ");
            format!("cargo {build_args} or leave out --no-build")
        }
        "debug" => "cargo build".to_owned(),
        "release" => "cargo build --release".to_owned(),
        other => format!("cargo build --profile {other}"),
    };
    let modified = |f: &str| std::fs::metadata(root.join(f)).ok()?.modified().ok();
    let newest = ["src", "resources"]
        .iter()
        .filter_map(|d| newest_file(&root.join(d)))
        .chain(
            ["Cargo.toml", "Cargo.lock", "build.rs"]
                .into_iter()
                .filter_map(modified),
        )
        .max()?;
    (newest > built).then(|| {
        format!(
            "WARNING: the driver binary {} may be older than the source: run {hint} \
             (ignore this if it has nothing to build)",
            bin.display()
        )
    })
}

/// Time of the newest file in `dir` and its subfolders.
fn newest_file(dir: &std::path::Path) -> Option<std::time::SystemTime> {
    let mut newest = None;
    for entry in std::fs::read_dir(dir).ok()?.filter_map(Result::ok) {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let time = if kind.is_dir() {
            newest_file(&entry.path())
        } else {
            entry.metadata().ok().and_then(|m| m.modified().ok())
        };
        newest = newest.max(time);
    }
    newest
}

/// Pair the driver and save its `config.json` as `--config`.
async fn pair_driver(ctx: &mut Ctx, stamp: u64) -> Result<(), Fail> {
    checks::pair_driver(ctx).await?;
    let source = ctx.driver.config_file();
    let text = tokio::fs::read_to_string(&source).await?;
    let target = &ctx.opt.config;
    // Write the new file first, so a failed write keeps the old pairing in place.
    let mut tmp = target.clone().into_os_string();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    // `write_private` sets mode 600, also for a file that is there.
    oracle::write_private(&tmp, &text).map_err(|e| {
        Fail::new(format!(
            "{}: {e}. The new pairing is in {}",
            tmp.display(),
            source.display()
        ))
    })?;
    // Copy the old file away and replace it in one step, so a file is always in place.
    let kept = |e: std::io::Error, path: &std::path::Path| {
        Fail::new(format!(
            "{}: {e}. The new pairing is in {}",
            path.display(),
            tmp.display()
        ))
    };
    if tokio::fs::try_exists(target)
        .await
        .map_err(|e| kept(e, target))?
    {
        let mut old = target.clone().into_os_string();
        old.push(format!(".old-{stamp}"));
        let old = PathBuf::from(old);
        tokio::fs::copy(target, &old)
            .await
            .map_err(|e| kept(e, &old))?;
        out(format_args!("Old pairing kept in {}", old.display()));
    }
    tokio::fs::rename(&tmp, target)
        .await
        .map_err(|e| Fail::new(format!("{} -> {}: {e}", tmp.display(), target.display())))?;
    out(format_args!(
        "Saved the driver pairing to {}",
        target.display()
    ));
    Ok(())
}

/// Run the steps. The first stop signal (Ctrl-C and, on unix, SIGTERM, SIGHUP or SIGQUIT) stops
/// the base and middle steps: the step that runs is dropped where it waits,
/// [`checks::after_stop`] gets the driver ready, and the end steps still run. A second signal
/// that is not SIGHUP ends the process at once, see [`hard_stop`]; a SIGHUP after another signal
/// is left out, see [`Stops`]. A first signal that comes while the end steps run does not stop
/// them: it is kept in [`Ctx::first`] for the summary and the exit code, see [`to_end`].
async fn run(ctx: &mut Ctx, stops: &mut Stops) {
    if let Err(stop) = until_stop(stops, first_steps(ctx)).await {
        say(format_args!(
            "\n{}: {STOP_TEXT}. {SECOND_STOP_TEXT}",
            stop.name()
        ));
        let running = ctx.stop(stop);
        match until_stop(stops, checks::after_stop(ctx)).await {
            Ok(ready) => ctx.stop_line(running, stop, ready),
            Err(second) => hard_stop(ctx, second, running).await,
        }
    }
    let (done, noted) = to_end(stops, ctx.stopped(), end_steps(ctx)).await;
    if let Some(noted) = noted {
        ctx.first = Some(First::Noted(noted));
    }
    if let Err(stop) = done {
        hard_stop(ctx, stop, None).await;
    }
}

/// The steps before the base steps, the base steps and, if they pass, the middle steps.
async fn first_steps(ctx: &mut Ctx) {
    ctx.step("metadata", checks::metadata).await;
    ctx.step("setup_input", checks::setup_input).await;
    // A failed setup or connect makes the other checks fail, so only the end steps run then.
    if ctx.step("setup", checks::setup_restore).await
        && ctx.step("entities", checks::entities).await
        && ctx.step("states", checks::states).await
    {
        ctx.good = checks::Good::read(ctx).await;
        middle_steps(ctx).await;
    }
}

/// The steps of [`END_STEPS`].
async fn end_steps(ctx: &mut Ctx) {
    ctx.step("restore_power", checks::restore_power).await;
    ctx.step("log", checks::log).await;
}

/// The checks between the base steps and the end steps.
async fn middle_steps(ctx: &mut Ctx) {
    // Right after `states`: it counts the sends of the driver start.
    ctx.step("position_sends", checks::position_sends).await;
    ctx.step("values", checks::values).await;
    ctx.step("remote_ui", checks::remote_ui).await;
    ctx.step("standby", checks::standby).await;
    ctx.step("remote_wake", checks::remote_wake).await;
    ctx.step("quick_wake", checks::quick_wake).await;
    ctx.step("remote_commands", checks::remote_commands).await;
    ctx.step("simple_commands", checks::simple_commands).await;
    ctx.step("app_select", checks::app_select).await;
    ctx.step("volume", checks::volume).await;
    // Needs content with a next item. Before `playback`, which asks for the movie again.
    ctx.step("item_position", checks::item_position).await;
    ctx.step("playback", checks::playback).await;
    ctx.step("languages", checks::languages).await;
    ctx.step("artwork", checks::artwork).await;
    ctx.step("wake_command", checks::wake_command).await;
    ctx.step("wake_artwork", checks::wake_artwork).await;
    ctx.step("wake_flicker", checks::wake_flicker).await;
    ctx.step("screensaver_play", checks::screensaver_play).await;
    ctx.step("speed", checks::speed).await;
    ctx.step("unlisted", checks::unlisted).await;
    ctx.step("features", checks::features).await;
    ctx.step("home_playing", checks::home_playing).await;
    ctx.step("wake_home", checks::wake_home).await;
    ctx.step("sleep_clear", checks::sleep_clear).await;
    // Ends on the Home Screen with nothing playing: the last check that needs playback.
    ctx.step("home_source", checks::home_source).await;
    // Presses Home and Right: after the checks that need playback.
    ctx.step("suspended_wake", checks::suspended_wake).await;
    // Needs a person, so only with `--only third_party`.
    ctx.step("third_party", checks::third_party).await;
    // Siri can cover the video, so it runs after the other checks that need playback.
    ctx.step("siri_wake", checks::siri_wake).await;
    // The same audio through the second connection, without the driver, to compare.
    ctx.step("siri_direct", checks::siri_direct).await;
    // Siri sessions that end in unusual ways. Asks the owner once at the end.
    ctx.step("siri_cases", checks::siri_cases).await;
    // A voice press that wakes the Remote while the driver is stopped.
    ctx.step("siri_suspended", checks::siri_suspended).await;
    // Turns the Apple TV off and lets the driver wake it for Siri. Asks the owner.
    ctx.step("siri_asleep", checks::siri_asleep).await;
    // After the checks that need playback: power stops the video.
    ctx.step("power", checks::power).await;
    ctx.step("browse", checks::browse).await;
    ctx.step("abort_setup", checks::abort_setup).await;
    ctx.step("configure", checks::configure).await;
    ctx.step("backup_restore", checks::backup_restore).await;
    ctx.step("unsubscribe_all", checks::unsubscribe_all).await;
    ctx.step("driver_restart", checks::driver_restart).await;
    // Starts the driver without RUST_LOG, then again with it.
    ctx.step("debug_log", checks::debug_log).await;
    ctx.step("config_file", checks::config_file).await;
    ctx.step("broken_config", checks::broken_config).await;
    // Needs a person, so only with `--only atv_restart`.
    ctx.step("atv_restart", checks::atv_restart).await;
    // The owner cuts the network of the Apple TV, so only with `--only conn_lost`.
    ctx.step("conn_lost", checks::conn_lost).await;
    // Pairs the driver again with a PIN from the owner, so only with `--only wrong_creds`.
    ctx.step("wrong_creds", checks::wrong_creds).await;
    // Need `UC_PRESS_AND_HOLD=1` and a person, so only with `--only hold` or `--only hold_lost`.
    ctx.step("hold", checks::hold).await;
    ctx.step("hold_lost", checks::hold_lost).await;
    // Needs `UC_PRESS_AND_HOLD=1`, so only with `--only hold_media_player`.
    ctx.step("hold_media_player", checks::hold_media_player)
        .await;
    // Needs a person to watch the screen, so only with `--only standby_run`.
    ctx.step("standby_run", checks::standby_run).await;
    ctx.step("unreachable", checks::unreachable).await;
    // Turns the Apple TV off, so only with `--only key_up_standby`.
    ctx.step("key_up_standby", checks::key_up_standby).await;
    // Needs a person to watch the screen, so only with `--only key_up_awake`.
    ctx.step("key_up_awake", checks::key_up_awake).await;
    // Seeks in the video and takes about a minute, so only with `--only hold_pace`.
    ctx.step("hold_pace", checks::hold_pace).await;
    // Pauses and seeks in the video, so only with `--only skip_ways`.
    ctx.step("skip_ways", checks::skip_ways).await;
    // Starts music on the Apple TV, so only with `--only open_url`.
    ctx.step("open_url", checks::open_url).await;
    // Changes the captions of the video, so only with `--only captions_toggle`.
    ctx.step("captions_toggle", checks::captions_toggle).await;
    // Fetches the image of each app, so only with `--only app_icons`.
    ctx.step("app_icons", checks::app_icons).await;
    // Needs an item without artwork, so only with `--only icon_fallback`.
    ctx.step("icon_fallback", checks::icon_fallback).await;
    // Opens apps on the Apple TV, so only with `--only launch_unlisted`.
    ctx.step("launch_unlisted", checks::launch_unlisted).await;
    // Dumps fields for a person to read, so only with `--only now_playing_fields`.
    ctx.step("now_playing_fields", checks::now_playing_fields)
        .await;
    // Changes the channel, so only with `--only channel_fields`.
    ctx.step("channel_fields", checks::channel_fields).await;
    // Needs a paused item with an image, so only with `--only wake_image`.
    ctx.step("wake_image", checks::wake_image).await;
    // Opens apps and starts playback, so only with `--only play_pause_ways`.
    ctx.step("play_pause_ways", checks::play_pause_ways).await;
    // Open apps, press Home and start the driver again, so only with `--only`.
    ctx.step("play_pause_home", checks::play_pause_home).await;
    ctx.step("play_pause_reconnect", checks::play_pause_reconnect)
        .await;
    // Can leave the sound off, so only with `--only mute_key`.
    ctx.step("mute_key", checks::mute_key).await;
    // Starts a pairing on the Apple TV, so only with `--only setup_search`.
    ctx.step("setup_search", checks::setup_search).await;
    // Sleeps and wakes the Apple TV two times, so only with `--only siri_remote_wake`.
    ctx.step("siri_remote_wake", checks::siri_remote_wake).await;
    // Starts the driver with another AirPlay password, so only with `--only airplay_password`.
    ctx.step("airplay_password", checks::airplay_password).await;
    // A person changes `Require Password` on the Apple TV, and the second connection has no MRP
    // after it, so only with `--only airplay_password_setting` and after the checks that need it.
    ctx.step("airplay_password_setting", checks::airplay_password_setting)
        .await;
    // A person changes `Allow Access` on the Apple TV, so only with `--only home_only_access`.
    ctx.step("home_only_access", checks::home_only_access).await;
    // Replaces the queue of the Music app, so only with `--only apple_music_play`.
    ctx.step("apple_music_play", checks::apple_music_play).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(line: &str) -> impl Iterator<Item = String> {
        line.split_whitespace().map(String::from)
    }

    #[test]
    fn music_url_option() {
        assert_eq!(None, parse_from(args("10.0.0.1")).unwrap().music_url);
        let opt = parse_from(args("10.0.0.1 --music-url https://music.apple.com/a")).unwrap();
        assert_eq!(Some("https://music.apple.com/a"), opt.music_url.as_deref());
        assert!(parse_from(args("10.0.0.1 --music-url")).is_err());
    }

    #[test]
    fn song_id_option() {
        assert_eq!(None, parse_from(args("10.0.0.1")).unwrap().song_id);
        let opt = parse_from(args("10.0.0.1 --song-id 1440857781")).unwrap();
        assert_eq!(Some(1_440_857_781), opt.song_id);
        assert!(parse_from(args("10.0.0.1 --song-id")).is_err());
        assert!(parse_from(args("10.0.0.1 --song-id l.1")).is_err());
    }

    #[test]
    fn siri_hold_option() {
        assert!(!parse_from(args("10.0.0.1")).unwrap().siri_hold);
        assert!(parse_from(args("10.0.0.1 --siri-hold")).unwrap().siri_hold);
    }

    /// A wrong AirPlay password is sent only by `pair-driver` and by the `airplay_password` step.
    #[test]
    fn wrong_password_option() {
        let opt = |line: &str| parse_from(args(line));
        assert!(!opt("10.0.0.1").unwrap().wrong_password);
        let pair_driver = opt("pair-driver 10.0.0.1 --wrong-password").unwrap();
        assert!(pair_driver.wrong_password);
        let step = opt("10.0.0.1 --only airplay_password --wrong-password").unwrap();
        assert!(step.wrong_password);
        assert!(opt("10.0.0.1 --wrong-password").is_err(), "a full run");
        let other = "10.0.0.1 --only airplay_password_setting --wrong-password";
        assert!(opt(other).is_err(), "another step");
        assert!(opt("pair 10.0.0.1 --wrong-password").is_err());
        assert!(opt("pin-retry 10.0.0.1 --wrong-password").is_err());
        let both = "pair-driver 10.0.0.1 --wrong-pin --wrong-password";
        assert!(opt(both).is_err(), "two wrong secrets");
    }

    #[test]
    fn the_password_stop_line_names_the_variable_and_the_line() {
        let text = password_stop_text(Path::new("config.json"), "the line");
        assert!(text.starts_with("STOP  "), "{text}");
        assert!(text.contains("AIRPLAY_PASSWORD"), "{text}");
        assert!(text.ends_with("Line: the line"), "{text}");
    }

    #[test]
    fn no_build_option() {
        let build = |line: &str| parse_from(args(line)).unwrap().build;
        assert_eq!(Build::Cargo, build("10.0.0.1"));
        assert_eq!(Build::Repo, build("10.0.0.1 --no-build"));
        assert_eq!(Build::Repo, build("pair-driver 10.0.0.1 --no-build"));
        let custom = Build::Custom(PathBuf::from("/bin/driver"));
        assert_eq!(custom, build("10.0.0.1 --driver /bin/driver"));
        assert_eq!(custom, build("10.0.0.1 --driver /bin/driver --no-build"));
        assert_eq!(custom, build("10.0.0.1 --no-build --driver /bin/driver"));
        assert!(parse_from(args("10.0.0.1 --driver")).is_err(), "no path");
        assert_eq!(
            repo_root().join("target/debug/uc-intg-appletv"),
            repo_bin(false)
        );
        assert_eq!(
            repo_root().join("target/release/uc-intg-appletv"),
            repo_bin(true)
        );
        assert!(
            repo_root().join("Cargo.toml").is_file(),
            "driver repository"
        );
    }

    #[test]
    fn release_option() {
        let opt = |line: &str| parse_from(args(line)).unwrap();
        assert!(!opt("10.0.0.1").release);
        assert!(!opt("10.0.0.1 --no-build").release);
        assert!(opt("10.0.0.1 --release").release);
        assert!(opt("pair-driver 10.0.0.1 --release").release);
        let repo = opt("10.0.0.1 --no-build --release");
        assert_eq!((&Build::Repo, true), (&repo.build, repo.release));
        assert_eq!(["build", "--locked"], build_args(false));
        assert_eq!(["build", "--release", "--locked"], build_args(true));
    }

    #[test]
    fn the_driver_binary_is_taken_from_the_cargo_messages() {
        let bin = r#"{"reason":"compiler-artifact","target":{"kind":["bin"],"name":"uc-intg-appletv"},"executable":"/t/release/uc-intg-appletv","fresh":true}"#;
        assert_eq!(
            Some(PathBuf::from("/t/release/uc-intg-appletv")),
            artifact_executable(bin)
        );
        let other = r#"{"reason":"compiler-artifact","target":{"kind":["bin"],"name":"other"},"executable":"/t/release/other"}"#;
        assert_eq!(None, artifact_executable(other));
        let lib = r#"{"reason":"compiler-artifact","target":{"kind":["lib"],"name":"uc-intg-appletv"},"executable":null}"#;
        assert_eq!(None, artifact_executable(lib));
        let test = r#"{"reason":"compiler-artifact","target":{"kind":["test"],"name":"uc-intg-appletv"},"executable":"/t/release/deps/uc_intg_appletv-1"}"#;
        assert_eq!(None, artifact_executable(test));
        assert_eq!(
            None,
            artifact_executable(r#"{"reason":"build-finished","success":true}"#)
        );
        assert_eq!(None, artifact_executable("not json \"executable\":\""));
    }

    #[test]
    fn step_selection() {
        let names = |v: &[&str]| v.iter().map(|&n| n.to_owned()).collect::<Vec<_>>();
        assert!(selected(&[], &[], "playback"), "no --only runs all");
        let only = names(&["playback"]);
        for name in [
            "playback",
            "setup",
            "entities",
            "states",
            "restore_power",
            "log",
        ] {
            assert!(selected(&only, &[], name), "{name}");
        }
        assert!(!selected(&only, &[], "languages"));
        assert!(!selected(&only, &names(&["setup"]), "setup"), "--skip wins");
        assert!(!selected(&[], &names(&["log"]), "log"));
        for name in OPT_IN_STEPS {
            assert!(STEPS.contains(&name), "{name}");
            assert!(!selected(&[], &[], name), "{name} without --only");
            assert!(!selected(&only, &[], name), "{name} with another --only");
            let named = names(&[name]);
            assert!(selected(&named, &[], name), "{name}");
            assert!(!selected(&named, &named, name), "{name}: --skip wins");
        }
    }

    /// Body of the fn that starts with `head`.
    fn body<'a>(src: &'a str, head: &str) -> &'a str {
        let start = src.find(head).unwrap_or_else(|| panic!("{head}"));
        let len = src[start..].find("\n}\n").expect("end of fn");
        &src[start..start + len]
    }

    /// `STEPS` has the steps of `first_steps`, `middle_steps` and `end_steps` in the order they
    /// run.
    #[test]
    fn steps_match_run() {
        let src = include_str!("main.rs");
        let middle = body(src, "async fn middle_steps(");
        let first = body(src, "async fn first_steps(");
        let end = body(src, "async fn end_steps(");
        // The end steps also run when a base step fails or the checks are stopped, so they have
        // their own fn, which `run` calls after the other steps.
        let run_fn = body(src, "async fn run(");
        let first_at = run_fn.find("first_steps(ctx)").expect("first_steps in run");
        let end_at = run_fn.find("end_steps(ctx)").expect("end_steps in run");
        assert!(end_at > first_at, "end_steps not after first_steps");
        assert!(!run_fn.contains("ctx.step("), "a step in run itself");
        assert_eq!(
            END_STEPS.len(),
            end.matches("ctx.step(\"").count(),
            "end_steps has other steps"
        );
        for name in END_STEPS {
            let call = format!("ctx.step(\"{name}\"");
            assert!(!middle.contains(&call), "{name} in middle_steps");
            assert!(!first.contains(&call), "{name} in first_steps");
            assert!(end.contains(&call), "{name} not in end_steps");
        }
        let run = first.replace("middle_steps(ctx).await", middle) + end;
        let mut last = 0;
        for name in STEPS {
            let at = run
                .find(&format!("ctx.step(\"{name}\""))
                .unwrap_or_else(|| panic!("{name} not in run"));
            assert!(at > last, "{name} out of order");
            last = at;
        }
        let in_run = run.matches("ctx.step(\"").count();
        assert_eq!(STEPS.len(), in_run, "a step of run is not in STEPS");
        // The base steps run before the middle steps; the end steps run last.
        let middle_at = run.find("async fn middle_steps(").expect("middle_steps");
        for name in BASE_STEPS {
            let at = run.find(&format!("ctx.step(\"{name}\"")).expect(name);
            assert!(at < middle_at, "{name} is not a base step");
        }
        assert!(STEPS.ends_with(&END_STEPS), "end steps are not last");
    }

    #[test]
    fn only_end_steps_run_after_a_stop() {
        let none: [String; 0] = [];
        for name in STEPS {
            assert_eq!(
                selected(&none, &none, name),
                runs(&none, &none, false, name),
                "{name} without a stop"
            );
            assert_eq!(
                END_STEPS.contains(&name),
                runs(&none, &none, true, name),
                "{name} after a stop"
            );
        }
        // `--only` and `--skip` count for the end steps as without a stop.
        let only = ["power".to_owned()];
        assert!(runs(&only, &none, true, "restore_power"));
        assert!(!runs(&only, &none, true, "power"));
        let skip = ["restore_power".to_owned()];
        assert!(!runs(&none, &skip, true, "restore_power"));
        assert!(runs(&none, &skip, true, "log"));
    }

    #[test]
    fn stop_exit_code_wins() {
        assert_eq!(0, exit_code(0, None));
        assert_eq!(1, exit_code(2, None));
        assert_eq!(130, exit_code(0, Some(Stop::CtrlC)));
        assert_eq!(130, exit_code(2, Some(Stop::CtrlC)));
        assert_eq!(143, exit_code(2, Some(Stop::Terminate)));
        assert_eq!(129, exit_code(0, Some(Stop::Hangup)));
        assert_eq!(131, exit_code(1, Some(Stop::Quit)));
        // A signal after the last step wins, else the first signal counts.
        let code = |first: Option<First>, late: Option<Stop>| exit_code(1, exit_stop(first, late));
        assert_eq!(1, code(None, None));
        for (stop, want) in [
            (Stop::CtrlC, 130),
            (Stop::Terminate, 143),
            (Stop::Hangup, 129),
            (Stop::Quit, 131),
        ] {
            let stopped = Some(First::Stopped(stop));
            let noted = Some(First::Noted(stop));
            assert_eq!(want, code(stopped, None), "stopped the checks");
            assert_eq!(want, code(noted, None), "in the end steps");
            assert_eq!(want, code(None, Some(stop)), "after the last step");
            assert_eq!(130, code(stopped, Some(Stop::CtrlC)), "late wins");
            assert_eq!(131, code(noted, Some(Stop::Quit)), "late wins");
        }
        // `main` takes the signal for the exit code from `exit_stop`.
        let main_fn = body(include_str!("main.rs"), "async fn main(");
        assert!(main_fn.contains("exit_code(ctx.failed, stop)"));
        assert!(main_fn.contains("let stop = exit_stop(ctx.first, late);"));
    }

    /// Index of the one `text` in `src`.
    fn at(src: &str, text: &str) -> usize {
        assert_eq!(1, src.matches(text).count(), "{text}");
        src.find(text).expect("counted")
    }

    #[test]
    fn run_and_main_keep_the_order_of_the_signal_steps() {
        let src = include_str!("main.rs");
        let run_fn = body(src, "async fn run(");
        // The noted signal is stored before the hard stop that shows it in the summary.
        let stored = at(run_fn, "ctx.first = Some(First::Noted(noted));");
        let last_hard = run_fn.rfind("hard_stop(").expect("hard_stop in run");
        assert!(stored < last_hard, "the noted signal is stored too late");
        assert!(
            stored > at(run_fn, "to_end("),
            "stored before the end steps"
        );
        // The notice of the first signal goes to stderr.
        assert!(!run_fn.contains("out("), "run writes to stdout");
        assert_eq!(1, run_fn.matches("say(").count());
        // The signal task runs before the last look for a signal.
        let main_fn = body(src, "async fn main(");
        let yields = at(main_fn, "tokio::task::yield_now().await;");
        let last_look = at(main_fn, "stops.try_next()");
        assert!(yields < last_look, "no yield before the last try_next");
        let last_stop = main_fn
            .rfind("ctx.driver.stop().await;")
            .expect("driver stop in main");
        assert!(yields > last_stop, "yield before the driver is stopped");
    }

    #[tokio::test]
    async fn a_waiting_stop_signal_wins_over_the_work() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut stops = Stops::new(rx);
        assert_eq!(Ok(1), until_stop(&mut stops, async { 1 }).await);
        assert_eq!(None, stops.try_next());
        tx.send(Stop::CtrlC).expect("send");
        tx.send(Stop::Quit).expect("send");
        assert_eq!(Err(Stop::CtrlC), until_stop(&mut stops, async { 1 }).await);
        assert_eq!(Some(Stop::Quit), stops.try_next());
        // The work that waits is dropped at a signal.
        let work = std::future::pending::<()>();
        tx.send(Stop::Terminate).expect("send");
        assert_eq!(Err(Stop::Terminate), until_stop(&mut stops, work).await);
        // Without a sender, only the work counts.
        drop(tx);
        assert_eq!(Ok(2), until_stop(&mut stops, async { 2 }).await);
    }

    const ALL_STOPS: [Stop; 4] = [Stop::CtrlC, Stop::Terminate, Stop::Hangup, Stop::Quit];

    /// The signal `stop` stopped the checks.
    const fn stopped(stop: Stop) -> Option<First> {
        Some(First::Stopped(stop))
    }

    /// The signal `stop` came while the end steps ran.
    const fn noted(stop: Stop) -> Option<First> {
        Some(First::Noted(stop))
    }

    /// Each signal as the first signal comes out of [`until_stop`] and drops the work that waits,
    /// and the `STOP` line and the summary name it. `run` treats each signal the same way.
    #[tokio::test]
    async fn each_first_signal_stops_only_the_checks() {
        for stop in ALL_STOPS {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            let mut stops = Stops::new(rx);
            tx.send(stop).expect("send");
            let work = std::future::pending::<()>();
            assert_eq!(Err(stop), until_stop(&mut stops, work).await);
            let name = stop.name();
            assert_eq!(
                format!("STOP  stopped by {name} between two steps"),
                stop_text(None, stop, Ok(()))
            );
            assert_eq!(
                format!("0 checks failed, 0 skipped, stopped by {name}"),
                summary_text(0, 0, stopped(stop), End::Complete)
            );
        }
        // `run` has no path for one signal only.
        let run_fn = body(include_str!("main.rs"), "async fn run(");
        assert!(!run_fn.contains("Stop::"), "run names a signal");
    }

    #[test]
    fn the_first_signal_tells_what_was_stopped() {
        for stop in ALL_STOPS {
            assert!(checks_stopped(stopped(stop)));
            assert!(!checks_stopped(noted(stop)));
            assert_eq!(Some(stop), cut_by(stopped(stop), true));
            assert_eq!(None, cut_by(stopped(stop), false));
            assert_eq!(None, cut_by(noted(stop), true));
            assert_eq!(None, cut_by(noted(stop), false));
        }
        assert!(!checks_stopped(None));
        assert_eq!(None, cut_by(None, true));
        assert_eq!(None, cut_by(None, false));
    }

    /// The signal paths that no test can run call the tested functions with the right values.
    #[test]
    fn the_signal_paths_use_the_tested_functions() {
        let src = include_str!("main.rs");
        let ctx_fns = body(src, "impl Ctx {");
        at(ctx_fns, "self.first = Some(First::Stopped(stop));");
        at(ctx_fns, "checks_stopped(self.first)");
        at(
            ctx_fns,
            "runs(&self.opt.only, &self.opt.skip, self.stopped(), name)",
        );
        at(
            ctx_fns,
            "summary_text(self.failed, self.skipped, self.first, end)",
        );
        at(
            ctx_fns,
            "self.finish_line(stop_text(running, stop, ready));",
        );

        let run_fn = body(src, "async fn run(");
        at(run_fn, "\"\\n{}: {STOP_TEXT}. {SECOND_STOP_TEXT}\",");
        let marked = at(run_fn, "let running = ctx.stop(stop);");
        let ready = at(run_fn, "until_stop(stops, checks::after_stop(ctx))");
        assert!(marked < ready, "after_stop before the stop is marked");
        at(run_fn, "Ok(ready) => ctx.stop_line(running, stop, ready),");
        at(
            run_fn,
            "Err(second) => hard_stop(ctx, second, running).await,",
        );
        at(run_fn, "to_end(stops, ctx.stopped(), end_steps(ctx))");
        at(run_fn, "hard_stop(ctx, stop, None).await;");

        let to_end_fn = body(src, "async fn to_end<T>(");
        at(
            to_end_fn,
            "\"\\n{}: {NOTED_STOP_TEXT}. {SECOND_STOP_TEXT}\",",
        );

        // The notices go to stderr.
        assert!(!to_end_fn.contains("out("), "to_end writes to stdout");
        assert_eq!(1, to_end_fn.matches("say(").count());
        let counts_fn = body(src, "fn counts(&mut self, stop: Stop)");
        at(counts_fn, "say(HANGUP_LEFT_OUT_TEXT);");

        let hard = body(src, "async fn hard_stop(");
        at(
            hard,
            "say(format_args!(\"\\n{}: {HARD_STOP_TEXT}\", stop.name()));",
        );
        at(hard, "if let Some((name, ran)) = cut.or(running) {");
        at(hard, "let first = cut_by(ctx.first, cut.is_some());");
        at(hard, "hard_stop_text(name, ran, stop, first)");
        at(hard, "ctx.summary(End::Hard(stop))");
        // The driver is stopped and the results are written before the exit.
        let stopped = at(hard, "ctx.driver.stop().await;");
        let shown = at(hard, "show_results(&ctx.results, &ctx.report, &summary);");
        let exit = at(hard, "std::process::exit(stop.exit_code());");
        assert!(stopped < shown, "results before the driver stop");
        assert!(shown < exit, "exit before the results");

        let now = body(src, "async fn end_now(");
        at(now, "say(format_args!(\"\\n{}: {text}\", stop.name()));");
        let stopped = at(now, "driver.stop().await;");
        let exit = at(now, "std::process::exit(stop.exit_code());");
        assert!(stopped < exit, "exit before the driver stop");

        let main_fn = body(src, "async fn main(");
        let early = "Err(stop) => end_now(&mut driver, stop, EARLY_STOP_TEXT).await,";
        assert_eq!(2, main_fn.matches(early).count());
        at(main_fn, "end_now(&mut ctx.driver, stop, &text).await");
        at(
            main_fn,
            "late = until_stop(&mut stops, oracle.close()).await.err();",
        );
        at(main_fn, "late = late.or_else(|| stops.try_next());");
        at(main_fn, "let end = late.map_or(End::Complete, End::Late);");
        at(main_fn, "let summary = ctx.summary(end);");
        let last_stop = main_fn
            .rfind("ctx.driver.stop().await;")
            .expect("driver stop in main");
        let shown = at(
            main_fn,
            "show_results(&ctx.results, &ctx.report, &summary);",
        );
        assert!(last_stop < shown, "results before the driver stop");
    }

    #[tokio::test]
    async fn a_hangup_counts_only_as_the_first_signal() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut stops = Stops::new(rx);
        for stop in [Stop::Hangup, Stop::Hangup, Stop::CtrlC, Stop::Hangup] {
            tx.send(stop).expect("send");
        }
        assert_eq!(Stop::Hangup, stops.next().await);
        assert_eq!(
            Stop::CtrlC,
            stops.next().await,
            "the second SIGHUP is left out"
        );
        assert_eq!(None, stops.try_next(), "the third SIGHUP is left out");
        // The end steps are not stopped by a SIGHUP that follows the first.
        tx.send(Stop::Hangup).expect("send");
        assert_eq!(Ok(1), until_stop(&mut stops, async { 1 }).await);
        tx.send(Stop::CtrlC).expect("send");
        tx.send(Stop::CtrlC).expect("send");
        assert_eq!(Some(Stop::CtrlC), stops.try_next());
        assert_eq!(Some(Stop::CtrlC), stops.try_next(), "each Ctrl-C counts");
        // A SIGHUP after each other signal is left out.
        for first in [Stop::CtrlC, Stop::Terminate, Stop::Quit] {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            let mut stops = Stops::new(rx);
            tx.send(first).expect("send");
            tx.send(Stop::Hangup).expect("send");
            assert_eq!(Some(first), stops.try_next());
            assert_eq!(None, stops.try_next(), "SIGHUP after {}", first.name());
        }
    }

    /// A future that is ready at its second poll.
    async fn second_poll() -> u8 {
        tokio::task::yield_now().await;
        1
    }

    #[tokio::test]
    async fn a_first_signal_in_the_end_steps_is_noted_and_a_second_ends_them() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut stops = Stops::new(rx);
        // No signal: the work ends.
        assert_eq!((Ok(1), None), to_end(&mut stops, false, async { 1 }).await);
        // A first signal that waits at the start is noted, and the work still ends.
        tx.send(Stop::Terminate).expect("send");
        assert_eq!(
            (Ok(1), Some(Stop::Terminate)),
            to_end(&mut stops, false, second_poll()).await
        );
        // A second signal ends the work, and the first one is still given.
        tx.send(Stop::Quit).expect("send");
        tx.send(Stop::CtrlC).expect("send");
        let work = std::future::pending::<()>();
        assert_eq!(
            (Err(Stop::CtrlC), Some(Stop::Quit)),
            to_end(&mut stops, false, work).await
        );
        // A signal that comes while the work waits is noted, and the work goes on where it was.
        let (go, wait) = tokio::sync::oneshot::channel::<u8>();
        let sender = tx.clone();
        let signal = async move {
            tokio::task::yield_now().await;
            sender.send(Stop::CtrlC).expect("send");
            tokio::task::yield_now().await;
            go.send(7).expect("send");
        };
        let (got, ()) = tokio::join!(to_end(&mut stops, false, wait), signal);
        assert_eq!((Ok(Ok(7)), Some(Stop::CtrlC)), got);
        // After a signal that stopped the checks, the first signal here ends the work.
        tx.send(Stop::CtrlC).expect("send");
        let work = std::future::pending::<()>();
        assert_eq!(
            (Err(Stop::CtrlC), None),
            to_end(&mut stops, true, work).await
        );
    }

    #[tokio::test]
    async fn each_first_signal_in_the_end_steps_is_noted() {
        for stop in ALL_STOPS {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            let mut stops = Stops::new(rx);
            tx.send(stop).expect("send");
            assert_eq!(
                (Ok(1), Some(stop)),
                to_end(&mut stops, false, second_poll()).await,
                "{}",
                stop.name()
            );
        }
    }

    #[tokio::test]
    async fn a_second_hangup_does_not_end_the_end_steps() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut stops = Stops::new(rx);
        // SIGHUP is noted, and the SIGHUP after it does not count.
        tx.send(Stop::Hangup).expect("send");
        tx.send(Stop::Hangup).expect("send");
        assert_eq!(
            (Ok(1), Some(Stop::Hangup)),
            to_end(&mut stops, false, second_poll()).await
        );
        // The same after a SIGHUP that stopped the checks.
        tx.send(Stop::Hangup).expect("send");
        assert_eq!((Ok(1), None), to_end(&mut stops, true, second_poll()).await);
        // Another signal after the SIGHUP ends the work.
        tx.send(Stop::Terminate).expect("send");
        let work = std::future::pending::<()>();
        assert_eq!(
            (Err(Stop::Terminate), None),
            to_end(&mut stops, true, work).await
        );
    }

    #[tokio::test]
    async fn a_hangup_after_ctrl_c_does_not_end_the_end_steps() {
        // Ctrl-C stopped the checks, then SIGHUP comes while the end steps run.
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut stops = Stops::new(rx);
        tx.send(Stop::CtrlC).expect("send");
        let work = std::future::pending::<()>();
        assert_eq!(Err(Stop::CtrlC), until_stop(&mut stops, work).await);
        tx.send(Stop::Hangup).expect("send");
        assert_eq!((Ok(1), None), to_end(&mut stops, true, second_poll()).await);
        assert_eq!(None, stops.try_next());
        // Ctrl-C is noted in the end steps, then SIGHUP comes: Ctrl-C stays the noted signal.
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut stops = Stops::new(rx);
        tx.send(Stop::CtrlC).expect("send");
        tx.send(Stop::Hangup).expect("send");
        assert_eq!(
            (Ok(1), Some(Stop::CtrlC)),
            to_end(&mut stops, false, second_poll()).await
        );
    }

    #[tokio::test]
    async fn a_hangup_is_never_the_signal_that_ends_the_end_steps() {
        // SIGTERM, SIGHUP, SIGTERM: the third signal ends the work.
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut stops = Stops::new(rx);
        for stop in [Stop::Terminate, Stop::Hangup, Stop::Terminate] {
            tx.send(stop).expect("send");
        }
        let work = std::future::pending::<()>();
        assert_eq!(
            (Err(Stop::Terminate), Some(Stop::Terminate)),
            to_end(&mut stops, false, work).await
        );
        // SIGHUP, SIGTERM: the SIGTERM ends the work.
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut stops = Stops::new(rx);
        tx.send(Stop::Hangup).expect("send");
        tx.send(Stop::Terminate).expect("send");
        let work = std::future::pending::<()>();
        assert_eq!(
            (Err(Stop::Terminate), Some(Stop::Hangup)),
            to_end(&mut stops, false, work).await
        );
    }

    /// A second signal while [`checks::after_stop`] runs ends that work. A SIGHUP does not.
    #[tokio::test]
    async fn a_second_signal_before_the_end_steps_ends_the_work() {
        for second in [Stop::CtrlC, Stop::Terminate, Stop::Quit] {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            let mut stops = Stops::new(rx);
            tx.send(Stop::Hangup).expect("send");
            tx.send(Stop::Hangup).expect("send");
            tx.send(second).expect("send");
            let work = std::future::pending::<()>();
            assert_eq!(Err(Stop::Hangup), until_stop(&mut stops, work).await);
            let work = std::future::pending::<()>();
            assert_eq!(Err(second), until_stop(&mut stops, work).await);
        }
    }

    #[test]
    fn the_stop_texts_fit_each_signal() {
        assert_eq!(
            "Press Ctrl-C to end the tool at once. SIGTERM and SIGQUIT do the same, a SIGHUP is \
             ignored",
            SECOND_STOP_TEXT
        );
        // A SIGHUP that is sent again does not end the tool, so the texts must not ask for the
        // same signal again.
        for text in [STOP_TEXT, NOTED_STOP_TEXT, SECOND_STOP_TEXT] {
            assert!(!text.contains("again"), "{text}");
            assert!(!text.starts_with("Ctrl-C"), "{text}");
        }
    }

    /// A signal to this process comes out of [`Stops::listen`] and does not end the process.
    /// The handlers for SIGINT, SIGTERM, SIGHUP and SIGQUIT stay in the test process after this
    /// test, so Ctrl-C does not end the test binary then. End a test run that hangs with
    /// `kill -KILL <pid>`.
    #[cfg(unix)]
    #[tokio::test]
    async fn signals_are_taken() {
        let _serial = driver::TEST_SERIAL.lock().await;
        use tokio::signal::unix::{SignalKind, signal};
        // If a signal cannot be taken, the test fails here and sends no signal to itself.
        for kind in [
            SignalKind::interrupt(),
            SignalKind::hangup(),
            SignalKind::terminate(),
            SignalKind::quit(),
        ] {
            drop(signal(kind).expect("take the signal"));
        }
        let mut stops = Stops::listen();
        let pid = std::process::id().to_string();
        // SIGHUP is first: it counts only as the first signal.
        for (flag, stop) in [
            ("-HUP", Stop::Hangup),
            ("-INT", Stop::CtrlC),
            ("-TERM", Stop::Terminate),
            ("-QUIT", Stop::Quit),
        ] {
            let status = std::process::Command::new("kill")
                .args([flag, &pid])
                .status()
                .expect("kill");
            assert!(status.success());
            let got = tokio::time::timeout(Duration::from_secs(5), stops.next()).await;
            assert_eq!(Ok(stop), got);
        }
        // A SIGHUP after the other signals is left out: the SIGTERM after it is the next one.
        for flag in ["-HUP", "-TERM"] {
            let status = std::process::Command::new("kill")
                .args([flag, &pid])
                .status()
                .expect("kill");
            assert!(status.success());
        }
        let got = tokio::time::timeout(Duration::from_secs(5), stops.next()).await;
        assert_eq!(Ok(Stop::Terminate), got);
        assert_eq!(None, stops.try_next());
        // SIGHUP and Ctrl-C wait together: Ctrl-C goes first, so the SIGHUP is left out.
        let mut stops = Stops::listen();
        for flag in ["-HUP", "-INT"] {
            let status = std::process::Command::new("kill")
                .args([flag, &pid])
                .status()
                .expect("kill");
            assert!(status.success());
        }
        // No wait of the runtime before both handlers ran, so the task sees both signals at
        // its first run.
        std::thread::sleep(Duration::from_millis(100));
        let got = tokio::time::timeout(Duration::from_secs(5), stops.next()).await;
        assert_eq!(Ok(Stop::CtrlC), got);
        // Let the task send the SIGHUP.
        tokio::task::yield_now().await;
        assert_eq!(None, stops.try_next());
        assert!(stops.left_out, "the SIGHUP did not come after the Ctrl-C");
    }

    #[test]
    fn summaries_and_results_text() {
        assert_eq!(
            "0 checks failed, 2 skipped",
            summary_text(0, 2, None, End::Complete)
        );
        assert_eq!(
            "1 checks failed, 0 skipped, stopped by Ctrl-C",
            summary_text(1, 0, stopped(Stop::CtrlC), End::Complete)
        );
        assert_eq!(
            "1 checks failed, 0 skipped, stopped by SIGTERM",
            summary_text(1, 0, stopped(Stop::Terminate), End::Complete)
        );
        for stop in ALL_STOPS {
            let name = stop.name();
            assert_eq!(
                format!("1 checks failed, 0 skipped, {name} after the last step"),
                summary_text(1, 0, None, End::Late(stop))
            );
            assert_eq!(
                format!("1 checks failed, 0 skipped, {name} while the end steps ran"),
                summary_text(1, 0, noted(stop), End::Complete)
            );
        }
        assert_eq!(
            "0 checks failed, 0 skipped, stopped by Ctrl-C, Ctrl-C after the last step",
            summary_text(0, 0, stopped(Stop::CtrlC), End::Late(Stop::CtrlC))
        );
        assert_eq!(
            "0 checks failed, 0 skipped, SIGHUP while the end steps ran, Ctrl-C after the last \
             step",
            summary_text(0, 0, noted(Stop::Hangup), End::Late(Stop::CtrlC))
        );
        assert_eq!(
            "NOT COMPLETE: the run was ended at once by SIGQUIT, the Apple TV may not be set \
             back. Until then: 0 checks failed, 1 skipped, Ctrl-C while the end steps ran",
            summary_text(0, 1, noted(Stop::CtrlC), End::Hard(Stop::Quit))
        );
        let hard = summary_text(1, 2, stopped(Stop::Hangup), End::Hard(Stop::CtrlC));
        assert_eq!(
            "NOT COMPLETE: the run was ended at once by Ctrl-C, the Apple TV may not be set \
             back. Until then: 1 checks failed, 2 skipped, stopped by SIGHUP",
            hard
        );
        assert!(
            summary_text(0, 0, None, End::Hard(Stop::Terminate))
                .starts_with(&format!("{NOT_COMPLETE}SIGTERM, "))
        );
        let report = ["PASS  a (1 ms)".to_owned(), "STOP  b (2 ms): x".to_owned()];
        assert_eq!(
            format!("PASS  a (1 ms)\nSTOP  b (2 ms): x\n\n{hard}\n"),
            results_text(&report, &hard)
        );
        assert_eq!("\nsummary\n", results_text(&[], "summary"));
    }

    #[test]
    fn pair_stop_text_names_the_files() {
        assert_eq!(
            "the driver pairing is stopped. config.json can be the old or the new pairing file. \
             If the PIN was accepted, the new pairing can be only in config.json.tmp or in \
             /tmp/x/config.json",
            pair_stop_text(Path::new("config.json"), Path::new("/tmp/x/config.json"))
        );
    }

    #[test]
    fn stop_lines() {
        let ran = Duration::from_millis(1500);
        for stop in ALL_STOPS {
            let name = stop.name();
            assert_eq!(
                format!("STOP  playback (1500 ms): stopped by {name}. {STOP_LEFT}"),
                stop_text(Some(("playback", ran)), stop, Ok(()))
            );
        }
        assert_eq!(
            "STOP  stopped by Ctrl-C between two steps",
            stop_text(None, Stop::CtrlC, Ok(()))
        );
        assert_eq!(
            "STOP  stopped by SIGHUP between two steps. The driver is not ready for the end \
             steps: no driver",
            stop_text(None, Stop::Hangup, Err("no driver"))
        );
        // A signal that ends the tool at once: no text about the end steps.
        assert_eq!(
            "STOP  restore_power (1500 ms): stopped by SIGTERM",
            hard_stop_text("restore_power", ran, Stop::Terminate, None)
        );
        let second = hard_stop_text("playback", ran, Stop::CtrlC, Some(Stop::Quit));
        assert_eq!(
            "STOP  playback (1500 ms): stopped by SIGQUIT, then Ctrl-C came before the end steps",
            second
        );
        assert!(!second.contains(STOP_LEFT));
    }

    #[test]
    fn one_address_is_allowed() {
        let Err(e) = parse_from(args("192.0.2.1 --no-power 192.0.2.2")) else {
            panic!("two addresses accepted");
        };
        assert_eq!("more than one Apple TV address: 192.0.2.1 and 192.0.2.2", e);
        let Err(e) = parse_from(args("192.0.2.1 192.0.2.1")) else {
            panic!("the same address two times accepted");
        };
        assert!(e.starts_with("more than one Apple TV address"), "{e}");
    }

    #[test]
    fn old_driver_binary() {
        use std::time::{Duration, SystemTime};
        let root = std::env::temp_dir().join(format!("remote-sim-old-{}", std::process::id()));
        let bin = root.join("target/release/driver");
        let custom = Build::Custom(bin.clone());
        std::fs::create_dir_all(bin.parent().expect("parent")).expect("target");
        std::fs::create_dir_all(root.join("src/sub")).expect("src");
        std::fs::write(root.join("Cargo.toml"), "").expect("Cargo.toml");
        std::fs::write(root.join("src/sub/a.rs"), "").expect("source");
        let set = |time: SystemTime| {
            std::fs::File::options()
                .create(true)
                .truncate(false)
                .write(true)
                .open(&bin)
                .and_then(|f| f.set_modified(time))
                .expect("set time");
        };
        let now = SystemTime::now();
        set(now - Duration::from_secs(100));
        let warning = old_driver(&bin, &custom).expect("older than the source");
        assert!(
            warning.contains("run cargo build --release (ignore"),
            "{warning}"
        );
        let warning = old_driver(&bin, &Build::Repo).expect("older than the source");
        assert!(
            warning.contains("run cargo build --release --locked or leave out --no-build (ignore"),
            "{warning}"
        );
        let dev = root.join("target/debug/driver");
        std::fs::create_dir_all(dev.parent().expect("parent")).expect("target");
        std::fs::write(&dev, "").expect("dev binary");
        std::fs::File::options()
            .write(true)
            .open(&dev)
            .and_then(|f| f.set_modified(now - Duration::from_secs(100)))
            .expect("set time");
        let warning = old_driver(&dev, &Build::Repo).expect("older than the source");
        assert!(
            warning.contains("run cargo build --locked or leave out --no-build (ignore"),
            "{warning}"
        );
        std::fs::remove_file(root.join("Cargo.toml")).expect("remove Cargo.toml");
        assert!(old_driver(&bin, &custom).is_none(), "not in a repo");
        std::fs::write(root.join("Cargo.toml"), "").expect("Cargo.toml");
        set(now + Duration::from_secs(100));
        assert!(old_driver(&bin, &custom).is_none(), "newer than the source");
        // Only Cargo.lock is newer, as after a dependency update.
        let age = |path: &std::path::Path, time: SystemTime| {
            std::fs::File::options()
                .write(true)
                .open(path)
                .and_then(|f| f.set_modified(time))
                .expect("set time");
        };
        age(&root.join("src/sub/a.rs"), now - Duration::from_secs(300));
        age(&root.join("Cargo.toml"), now - Duration::from_secs(300));
        set(now - Duration::from_secs(100));
        assert!(old_driver(&bin, &custom).is_none(), "older source");
        std::fs::write(root.join("Cargo.lock"), "").expect("Cargo.lock");
        assert!(old_driver(&bin, &custom).is_some(), "newer Cargo.lock");
        assert!(
            old_driver(&root.join("missing"), &custom).is_none(),
            "no binary"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn driver_binary_choice() {
        let custom = PathBuf::from("/no/such/driver");
        assert_eq!(
            Err("--driver: /no/such/driver not found".to_owned()),
            driver_bin(&Build::Custom(custom.clone()), false).await
        );
        assert_eq!(
            Err(
                "/no/such/driver not found. Build it or leave out --no-build, or use --driver \
                 <path>"
                    .to_owned()
            ),
            existing_repo_bin(custom)
        );
        let file = std::env::temp_dir().join(format!("remote-sim-repo-bin-{}", std::process::id()));
        std::fs::write(&file, "").expect("write");
        assert_eq!(Ok(file.clone()), existing_repo_bin(file.clone()));
        assert_eq!(
            Ok(file.clone()),
            driver_bin(&Build::Custom(file.clone()), false).await,
            "taken as it is"
        );
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn step_names() {
        let only = |v: &str| step_list("--only", Some(v.to_owned()));
        assert_eq!(
            Ok(vec!["playback".to_owned(), "log".to_owned()]),
            only("playback,log")
        );
        assert_eq!(
            Ok(vec!["playback".to_owned(), "log".to_owned()]),
            only(" playback , log ")
        );
        assert!(step_list("--only", None).is_err(), "missing value");
        for bad in ["", " ", "playbak", "playback,", "playback, ", "a,,b"] {
            assert!(only(bad).is_err(), "{bad:?}");
        }
    }
}
