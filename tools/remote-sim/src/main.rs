// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Test program that acts as the Remote. It starts the driver, sets it up with a real Apple TV
//! and runs the checks over the WebSocket. Some checks ask the owner on the terminal, for example
//! to start the right video. Without a terminal they skip the question. `third_party` and
//! `atv_restart` run only when `--only` names them.
//!
//! The driver pairing comes from a `config.json` of the driver: the setup restores it as a
//! backup. Values are compared with a second connection that has its own pairing, see
//! [`oracle`].
//!
//! Before the driver starts, it is built with [`BUILD_ARGS`], unless `--no-build` or `--driver` is
//! given.
//!
//! Usage:
//! - `remote-sim pair <address> [--credentials <path>]`: pair the second connection one time.
//! - `remote-sim pair-driver <address> [--config <path>] [--driver <path>] [--no-build]
//!   [--port <port>]`: pair the driver through its setup flow and save its `config.json` as
//!   `--config`. An old file is kept as `<config>.old-<unix time>`.
//! - `remote-sim <address> [--config <path>] [--driver <path>] [--credentials <path>]
//!   [--only a,b] [--skip a,b] [--no-power] [--no-build] [--port <port>] [--siri-hold]`
//!
//! `--siri-hold` sends 1500 ms of silence after the speech instead of 300 ms, like a user who
//! holds the button past the end of listening. On tvOS 27.2.1 this leaves the dimmed Siri
//! overlay on the Apple TV, which blocks navigation until Siri and then Back twice are pressed.
//! It is for testing that.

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
const STEPS: [&str; 42] = [
    "metadata",
    "setup_input",
    "setup",
    "entities",
    "states",
    "values",
    "remote_ui",
    "standby",
    "remote_wake",
    "quick_wake",
    "remote_commands",
    "simple_commands",
    "app_select",
    "volume",
    "playback",
    "languages",
    "artwork",
    "wake_command",
    "wake_artwork",
    "screensaver_play",
    "speed",
    "unlisted",
    "home_playing",
    "wake_home",
    "third_party",
    "siri_wake",
    "siri_direct",
    "power",
    "abort_setup",
    "configure",
    "backup_restore",
    "ws_keepalive",
    "ws_idle",
    "ws_close",
    "ws_driver_restart",
    "driver_restart",
    "debug_log",
    "config_file",
    "broken_config",
    "atv_restart",
    "restore_power",
    "log",
];
/// Steps that set up the driver and connect it. The other checks need them.
const BASE_STEPS: [&str; 3] = ["setup", "entities", "states"];
/// Steps at the end that set the Apple TV back and check the driver log. They also run after a
/// stop with Ctrl-C, see [`run`].
const END_STEPS: [&str; 2] = ["restore_power", "log"];

/// Steps that run only when `--only` names them.
const OPT_IN_STEPS: [&str; 2] = ["third_party", "atv_restart"];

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

/// If the step `name` runs. After a stop of the checks with Ctrl-C (`stopped`), only the
/// [`END_STEPS`] that [`selected`] allows run. Else [`selected`] tells.
fn runs(only: &[String], skip: &[String], stopped: bool, name: &str) -> bool {
    selected(only, skip, name) && (!stopped || END_STEPS.contains(&name))
}

const USAGE: &str = "Usage:
  remote-sim pair <address> [--credentials <path>]
  remote-sim pair-driver <address> [--config <path>] [--driver <path>] [--no-build]
             [--port <port>]
  remote-sim <address> [--config <path>] [--driver <path>] [--credentials <path>]
             [--only a,b] [--skip a,b] [--no-power] [--no-build] [--port <port>] [--siri-hold]";

/// The repository folder of the driver.
fn repo_root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("tools/remote-sim is in the repository")
}

/// Arguments of `cargo` that build the driver.
const BUILD_ARGS: [&str; 3] = ["build", "--release", "--locked"];

/// Argument of `cargo` that writes the build messages as JSON lines to stdout. The diagnostics and
/// the progress go to stderr as text.
const MESSAGE_ARG: &str = "--message-format=json-render-diagnostics";

/// Name of the driver binary.
const BIN_NAME: &str = "uc-intg-appletv";

/// Build the driver with [`BUILD_ARGS`] and return the path of the binary that cargo gives. It is
/// in the target folder of cargo, for example from `CARGO_TARGET_DIR`. The diagnostics and the
/// progress of cargo go to the terminal.
async fn build_driver() -> Result<PathBuf, String> {
    let manifest = repo_root().join("Cargo.toml");
    println!(
        "Building the driver: cargo {} --manifest-path {}",
        BUILD_ARGS.join(" "),
        manifest.display()
    );
    let build = tokio::task::spawn_blocking(move || -> std::io::Result<_> {
        use std::io::BufRead;
        let mut child = std::process::Command::new("cargo")
            .args(BUILD_ARGS)
            .arg(MESSAGE_ARG)
            .arg("--manifest-path")
            .arg(&manifest)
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
    /// Built with [`BUILD_ARGS`] before the start.
    Cargo,
    /// `--no-build`: [`repo_bin`] as it is.
    Repo,
    /// `--driver <path>`: that binary as it is. It wins over `--no-build`.
    Custom(PathBuf),
}

/// The release binary of the driver in the target folder of the repository.
fn repo_bin() -> PathBuf {
    repo_root().join("target/release").join(BIN_NAME)
}

pub struct Options {
    pub pair: bool,
    pub pair_driver: bool,
    pub address: Option<IpAddr>,
    /// `config.json` of the driver with the pairing to use.
    pub config: PathBuf,
    /// Where the driver binary comes from.
    pub build: Build,
    /// Pairing of the second connection.
    pub credentials: PathBuf,
    pub only: Vec<String>,
    pub skip: Vec<String>,
    pub no_power: bool,
    /// 1500 ms of silence after the speech instead of 300 ms. On tvOS 27.2.1 this leaves the
    /// dimmed Siri overlay on the Apple TV, which blocks navigation until Siri and then Back
    /// twice are pressed. It is for testing that.
    pub siri_hold: bool,
    pub port: u16,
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
    /// The app that last had the state Playing (or a paused movie that a check accepted), seen when
    /// the second connection started or when a check found its content. A check opens it again
    /// when nothing plays or the item has no title.
    pub played_app: Option<String>,
    /// The device key and the configuration file after the base steps, for
    /// [`checks::after_stop`]. `None` before that.
    pub good: Option<checks::Good>,
    /// Session id of a voice session that can be open on the driver: a Siri check sent
    /// `voice_start` and no end message after it. `None` when the end message was sent, also
    /// after a failed `voice_start`. After another error that returns before the end message, it
    /// stays set, so [`checks::after_stop`] still sends the end message.
    pub voice_session: Option<u32>,
    /// The results file of this run.
    results: PathBuf,
    /// The step that runs, and its start.
    running: Option<(&'static str, Instant)>,
    /// The checks were stopped with Ctrl-C, see [`run`].
    stopped: bool,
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

    /// Connect a new Remote, like a Remote that wakes up.
    pub async fn reconnect(&mut self) -> Result<(), Fail> {
        self.client = Client::connect(self.driver.port).await?;
        self.client.send_event("connect").await
    }

    fn runs(&self, name: &str) -> bool {
        runs(&self.opt.only, &self.opt.skip, self.stopped, name)
    }

    /// Run a check and print the result. Returns false for a failure.
    async fn step(
        &mut self,
        name: &'static str,
        check: impl AsyncFnOnce(&mut Self) -> Check,
    ) -> bool {
        if !self.runs(name) {
            return true;
        }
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
        tag != "FAIL"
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

    /// Mark the checks as stopped with Ctrl-C, so that only the [`END_STEPS`] run from here on.
    /// Returns the step that was running and the time it ran.
    fn stop(&mut self) -> Option<(&'static str, Duration)> {
        self.stopped = true;
        self.take_running()
    }

    /// The step that runs and the time it ran. The step counts as not running after this.
    fn take_running(&mut self) -> Option<(&'static str, Duration)> {
        self.running
            .take()
            .map(|(name, start)| (name, start.elapsed()))
    }

    /// Add the `STOP` line for the step `running` of [`Ctx::stop`]. `ready` is the result of
    /// [`checks::after_stop`]. The answers and notes of the stopped step go into the line.
    fn stop_line(&mut self, running: Option<(&'static str, Duration)>, ready: Result<(), Fail>) {
        let line = stop_text(running, ready.as_ref().map_err(|e| e.msg.as_str()).copied());
        self.finish_line(line);
    }
}

/// The `STOP` line of the report. `running` is the stopped step and the time it ran, `None`
/// between two steps. `ready` has the error of [`checks::after_stop`].
fn stop_text(running: Option<(&str, Duration)>, ready: Result<(), &str>) -> String {
    let mut line = match running {
        Some((name, ran)) => format!(
            "STOP  {name} ({} ms): stopped by Ctrl-C. {STOP_LEFT}",
            ran.as_millis()
        ),
        None => "STOP  stopped by Ctrl-C between two steps".to_owned(),
    };
    if let Err(e) = ready {
        line.push_str(". The driver is not ready for the end steps: ");
        line.push_str(e);
    }
    line
}

/// The `STOP` line of the report for the step `name`, which ran for `ran`, when the signal `stop`
/// ends the tool at once. `after_ctrl_c`: a Ctrl-C stopped the step before, and `stop` came
/// before the end steps. The end steps do not run, so the line does not have [`STOP_LEFT`].
fn hard_stop_text(name: &str, ran: Duration, stop: Stop, after_ctrl_c: bool) -> String {
    let ms = ran.as_millis();
    if after_ctrl_c {
        format!(
            "STOP  {name} ({ms} ms): stopped by Ctrl-C, then {} came before the end steps",
            stop.name()
        )
    } else {
        format!("STOP  {name} ({ms} ms): stopped by {}", stop.name())
    }
}

/// What the end steps do not set back after a stop in the middle of a step.
const STOP_LEFT: &str = "The end steps only turn the Apple TV off if it was off at the start: \
    an Apple TV that this step turned off stays off. Check by hand what this step changes, for \
    example the power, the playback, the app in front or a Siri answer on the TV";

/// The end of the summary after a stop signal that came after the last step. The name of the
/// signal comes before it.
const LATE_STOP_TEXT: &str = " after the last step";

/// The first lines after a Ctrl-C.
const STOP_TEXT: &str = "\nCtrl-C: the checks stop. The end steps restore_power and log still \
    run, unless --skip names them, with a new start of the driver. Press Ctrl-C again to end at \
    once";

/// The text after a stop signal that ends the tool while the checks run: a second Ctrl-C, a
/// Ctrl-C while the end steps run, SIGTERM, SIGHUP or SIGQUIT.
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
    /// Exit code of a run that this signal stopped: 128 plus the signal number.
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
/// the terminal, so each signal must end with a stopped driver. Tasks listen from
/// [`Stops::listen`] on, so a signal between two waits is kept.
struct Stops(tokio::sync::mpsc::UnboundedReceiver<Stop>);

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
            use tokio::signal::unix::{SignalKind, signal};
            for (kind, stop) in [
                (SignalKind::interrupt(), Stop::CtrlC),
                (SignalKind::terminate(), Stop::Terminate),
                (SignalKind::hangup(), Stop::Hangup),
                (SignalKind::quit(), Stop::Quit),
            ] {
                match signal(kind) {
                    Ok(mut signal) => {
                        let tx = tx.clone();
                        tokio::spawn(async move {
                            while signal.recv().await.is_some() && tx.send(stop).is_ok() {}
                        });
                    }
                    Err(e) => say(&format!("cannot listen for {}: {e}", stop.name())),
                }
            }
        }
        #[cfg(not(unix))]
        tokio::spawn(async move {
            while tokio::signal::ctrl_c().await.is_ok() && tx.send(Stop::CtrlC).is_ok() {}
        });
        Self(rx)
    }

    /// Wait for the next signal. Never ends if no signal can be read.
    async fn next(&mut self) -> Stop {
        match self.0.recv().await {
            Some(stop) => stop,
            None => std::future::pending().await,
        }
    }

    /// A signal that waits, if there is one. It takes that signal.
    fn try_next(&mut self) -> Option<Stop> {
        self.0.try_recv().ok()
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

/// Write `text` as a line to stderr. An error is ignored: after SIGHUP the terminal can be gone,
/// and `eprintln` would panic. All texts from the first start of the driver on use this or
/// [`out`], so a closed terminal cannot end the tool before the driver is stopped.
fn say(text: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "{text}");
}

/// Write `text` as a line to stdout. An error is ignored, as in [`say`]: `println` would panic.
pub fn out(text: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stdout(), "{text}");
}

/// End the process at once after the signal `stop`, with `text` on stderr. The driver is stopped
/// first: the exit runs no drop.
async fn end_now(driver: &mut Driver, stop: Stop, text: &str) -> ! {
    say(&format!("\n{}: {text}", stop.name()));
    driver.stop().await;
    std::process::exit(stop.exit_code());
}

/// End the process at once after the signal `stop` while the checks run. The driver is stopped
/// first: the exit runs no drop. Then the results file is written with the report until now, a
/// `STOP` line from [`hard_stop_text`] (with the owner answers and notes of the step, also
/// shown on the terminal), and a summary that says that the run is not complete. The `STOP`
/// line is for `cut`, the step that a Ctrl-C stopped before, or else for the step that runs. A
/// failed write does not stop the exit.
async fn hard_stop(ctx: &mut Ctx, stop: Stop, cut: Option<(&'static str, Duration)>) -> ! {
    say(&format!("\n{}: {HARD_STOP_TEXT}", stop.name()));
    ctx.driver.stop().await;
    let running = ctx.take_running();
    if let Some((name, ran)) = cut.or(running) {
        ctx.finish_line(hard_stop_text(name, ran, stop, cut.is_some()));
    }
    let summary = summary_text(ctx.failed, ctx.skipped, ctx.stopped, End::Hard(stop));
    show_results(&ctx.results, &ctx.report, &summary);
    std::process::exit(stop.exit_code());
}

/// How a run ended, for [`summary_text`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum End {
    /// All steps ran, or the end steps ran after a stop with Ctrl-C.
    Complete,
    /// All steps ran, and this signal came after the last step.
    Late(Stop),
    /// This signal ended the tool at once while the checks ran.
    Hard(Stop),
}

/// The start of the summary after a signal that ended the tool at once.
const NOT_COMPLETE: &str = "NOT COMPLETE: the run was ended at once by ";

/// The summary line of a run. `stopped`: the checks were stopped with Ctrl-C.
fn summary_text(failed: usize, skipped: usize, stopped: bool, end: End) -> String {
    let mut summary = String::new();
    if let End::Hard(stop) = end {
        summary.push_str(NOT_COMPLETE);
        summary.push_str(stop.name());
        summary.push_str(", the Apple TV may not be set back. Until then: ");
    }
    summary.push_str(&format!("{failed} checks failed, {skipped} skipped"));
    if stopped {
        summary.push_str(", stopped by Ctrl-C");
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
    out(&format!("\n{summary}"));
    match written {
        Ok(()) => out(&format!("Results: {}", file.display())),
        Err(e) => say(&format!("cannot write {}: {e}", file.display())),
    }
}

/// The exit code of a run that came to its end: the code of the signal `stopped` that stopped
/// the checks or came after them, else 1 if a check failed.
fn exit_code(failed: usize, stopped: Option<Stop>) -> i32 {
    stopped.map_or_else(|| i32::from(failed > 0), Stop::exit_code)
}

fn parse() -> Result<Options, String> {
    parse_from(std::env::args().skip(1))
}

/// Parses the arguments without the program name.
fn parse_from(args: impl Iterator<Item = String>) -> Result<Options, String> {
    let mut args = args.peekable();
    let mut opt = Options {
        pair: false,
        pair_driver: false,
        address: None,
        config: PathBuf::from("config.json"),
        build: Build::Cargo,
        credentials: PathBuf::from("remote-sim-credentials"),
        only: Vec::new(),
        skip: Vec::new(),
        no_power: false,
        siri_hold: false,
        port: 19190,
    };
    match args.peek().map(String::as_str) {
        Some("pair") => opt.pair = true,
        Some("pair-driver") => opt.pair_driver = true,
        _ => {}
    }
    if opt.pair || opt.pair_driver {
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
            "--siri-hold" => opt.siri_hold = true,
            "--port" => {
                opt.port = args
                    .next()
                    .and_then(|p| p.parse().ok())
                    .ok_or("--port needs a number")?;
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

fn exit(message: &str) -> ! {
    say(message);
    std::process::exit(2);
}

/// Writes the ratv log of the second connection to `sim.log` in `dir`. Only if `RUST_LOG` is set
/// and not empty; it selects what is logged.
fn start_log(dir: &Path) {
    if std::env::var_os("RUST_LOG").is_none_or(|v| v.is_empty()) {
        return;
    }
    let filter = match tracing_subscriber::EnvFilter::try_from_default_env() {
        Ok(filter) => filter,
        Err(e) => {
            eprintln!("RUST_LOG not valid: {e}, no sim.log");
            return;
        }
    };
    let path = dir.join("sim.log");
    match std::fs::File::create(&path) {
        Ok(file) => {
            tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_writer(std::sync::Mutex::new(file))
                .with_ansi(false)
                .init();
            println!("Log of the tool: {}", path.display());
        }
        Err(e) => eprintln!("cannot create {}: {e}", path.display()),
    }
}

// The WebSocket client is an actix actor and needs an actix system.
#[actix::main]
async fn main() {
    let opt = parse().unwrap_or_else(|e| exit(&format!("{e}\n{USAGE}")));
    let Some(address) = opt.address else {
        exit(USAGE)
    };
    if opt.pair {
        if let Err(e) = oracle::pair(address, &opt.credentials).await {
            exit(&format!("pairing failed: {e}"));
        }
        return;
    }
    // A busy port stops the run before the build.
    if let Err(e) = driver::check_port_free(opt.port).await {
        exit(&e.msg);
    }
    // Before the Apple TV is contacted: a failed build stops the run.
    let bin = driver_bin(&opt.build).await.unwrap_or_else(|e| exit(&e));
    if opt.build != Build::Cargo
        && let Some(text) = old_driver(&bin, &opt.build)
    {
        println!("{text}");
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let dir = std::env::temp_dir().join(format!("remote-sim-{stamp}"));
    if let Err(e) = tokio::fs::create_dir_all(&dir).await {
        exit(&format!("cannot create {}: {e}", dir.display()));
    }
    start_log(&dir);
    // Before the first start of the driver, so each stop signal ends with a stopped driver.
    let mut stops = Stops::listen();
    let mut driver = Driver::new(&bin, &dir, opt.port);
    // `exit` skips drop, so the driver process is stopped first. Else it keeps the port.
    match until_stop(&mut stops, driver.start()).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            driver.stop().await;
            exit(&e.msg);
        }
        Err(stop) => end_now(&mut driver, stop, EARLY_STOP_TEXT).await,
    }
    let client = match until_stop(&mut stops, Client::connect(opt.port)).await {
        Ok(Ok(client)) => client,
        Ok(Err(e)) => {
            driver.stop().await;
            exit(&e.msg);
        }
        Err(stop) => end_now(&mut driver, stop, EARLY_STOP_TEXT).await,
    };
    out(&format!("Driver log and configuration: {}", dir.display()));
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
        good: None,
        voice_session: None,
        results: repo_root()
            .join("test-results")
            .join(format!("remote-sim-results-{stamp}.md")),
        running: None,
        stopped: false,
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
                if let Err(e) = result {
                    exit(&format!("driver pairing failed: {e}"));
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
    late = late.or_else(|| stops.try_next());
    let end = late.map_or(End::Complete, End::Late);
    let summary = summary_text(ctx.failed, ctx.skipped, ctx.stopped, end);
    show_results(&ctx.results, &ctx.report, &summary);
    // A signal while the results file is written is ignored.
    let stopped = late.or(ctx.stopped.then_some(Stop::CtrlC));
    std::process::exit(exit_code(ctx.failed, stopped));
}

/// The driver binary for `build`. [`Build::Cargo`] builds it first.
async fn driver_bin(build: &Build) -> Result<PathBuf, String> {
    match build {
        Build::Cargo => build_driver().await,
        Build::Repo => existing_repo_bin(repo_bin()),
        Build::Custom(bin) => Ok(bin.clone()),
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
/// [`Build::Repo`] the hint names [`BUILD_ARGS`] and says to leave out `--no-build`.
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
            format!("cargo {} or leave out --no-build", BUILD_ARGS.join(" "))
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
        out(&format!("Old pairing kept in {}", old.display()));
    }
    tokio::fs::rename(&tmp, target)
        .await
        .map_err(|e| Fail::new(format!("{} -> {}: {e}", tmp.display(), target.display())))?;
    out(&format!("Saved the driver pairing to {}", target.display()));
    Ok(())
}

/// Run the steps. The first Ctrl-C stops the base and middle steps: the step that runs is dropped
/// where it waits, [`checks::after_stop`] gets the driver ready, and the end steps still run. A
/// second Ctrl-C, a first one while the end steps run, SIGTERM, SIGHUP or SIGQUIT ends the
/// process at once, see [`hard_stop`].
async fn run(ctx: &mut Ctx, stops: &mut Stops) {
    match until_stop(stops, first_steps(ctx)).await {
        Ok(()) => {}
        Err(Stop::CtrlC) => {
            out(STOP_TEXT);
            let running = ctx.stop();
            match until_stop(stops, checks::after_stop(ctx)).await {
                Ok(ready) => ctx.stop_line(running, ready),
                Err(stop) => hard_stop(ctx, stop, running).await,
            }
        }
        Err(stop) => hard_stop(ctx, stop, None).await,
    }
    if let Err(stop) = until_stop(stops, end_steps(ctx)).await {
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
    ctx.step("values", checks::values).await;
    ctx.step("remote_ui", checks::remote_ui).await;
    ctx.step("standby", checks::standby).await;
    ctx.step("remote_wake", checks::remote_wake).await;
    ctx.step("quick_wake", checks::quick_wake).await;
    ctx.step("remote_commands", checks::remote_commands).await;
    ctx.step("simple_commands", checks::simple_commands).await;
    ctx.step("app_select", checks::app_select).await;
    ctx.step("volume", checks::volume).await;
    ctx.step("playback", checks::playback).await;
    ctx.step("languages", checks::languages).await;
    ctx.step("artwork", checks::artwork).await;
    ctx.step("wake_command", checks::wake_command).await;
    ctx.step("wake_artwork", checks::wake_artwork).await;
    ctx.step("screensaver_play", checks::screensaver_play).await;
    ctx.step("speed", checks::speed).await;
    ctx.step("unlisted", checks::unlisted).await;
    ctx.step("home_playing", checks::home_playing).await;
    ctx.step("wake_home", checks::wake_home).await;
    // Needs a person, so only with `--only third_party`.
    ctx.step("third_party", checks::third_party).await;
    // Siri can cover the video, so it runs after the other checks that need playback.
    ctx.step("siri_wake", checks::siri_wake).await;
    // The same audio through the second connection, without the driver, to compare.
    ctx.step("siri_direct", checks::siri_direct).await;
    // After the checks that need playback: power stops the video.
    ctx.step("power", checks::power).await;
    ctx.step("abort_setup", checks::abort_setup).await;
    ctx.step("configure", checks::configure).await;
    ctx.step("backup_restore", checks::backup_restore).await;
    // WebSocket behavior of the Remote's client.
    ctx.step("ws_keepalive", checks::ws_keepalive).await;
    ctx.step("ws_idle", checks::ws_idle).await;
    ctx.step("ws_close", checks::ws_close).await;
    ctx.step("ws_driver_restart", checks::ws_driver_restart)
        .await;
    ctx.step("driver_restart", checks::driver_restart).await;
    // Starts the driver without RUST_LOG, then again with it.
    ctx.step("debug_log", checks::debug_log).await;
    ctx.step("config_file", checks::config_file).await;
    ctx.step("broken_config", checks::broken_config).await;
    // Needs a person, so only with `--only atv_restart`.
    ctx.step("atv_restart", checks::atv_restart).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(line: &str) -> impl Iterator<Item = String> {
        line.split_whitespace().map(String::from)
    }

    #[test]
    fn siri_hold_option() {
        assert!(!parse_from(args("10.0.0.1")).unwrap().siri_hold);
        assert!(parse_from(args("10.0.0.1 --siri-hold")).unwrap().siri_hold);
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
            repo_root().join("target/release/uc-intg-appletv"),
            repo_bin()
        );
        assert!(
            repo_root().join("Cargo.toml").is_file(),
            "driver repository"
        );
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
    }

    #[tokio::test]
    async fn a_waiting_stop_signal_wins_over_the_work() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let mut stops = Stops(rx);
        assert_eq!(Ok(1), until_stop(&mut stops, async { 1 }).await);
        assert_eq!(None, stops.try_next());
        tx.send(Stop::CtrlC).expect("send");
        tx.send(Stop::Hangup).expect("send");
        assert_eq!(Err(Stop::CtrlC), until_stop(&mut stops, async { 1 }).await);
        assert_eq!(Some(Stop::Hangup), stops.try_next());
        // The work that waits is dropped at a signal.
        let work = std::future::pending::<()>();
        tx.send(Stop::Terminate).expect("send");
        assert_eq!(Err(Stop::Terminate), until_stop(&mut stops, work).await);
        // Without a sender, only the work counts.
        drop(tx);
        assert_eq!(Ok(2), until_stop(&mut stops, async { 2 }).await);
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
            SignalKind::hangup(),
            SignalKind::terminate(),
            SignalKind::quit(),
        ] {
            drop(signal(kind).expect("take the signal"));
        }
        let mut stops = Stops::listen();
        let pid = std::process::id().to_string();
        for (flag, stop) in [
            ("-HUP", Stop::Hangup),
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
    }

    #[test]
    fn summaries_and_results_text() {
        assert_eq!(
            "0 checks failed, 2 skipped",
            summary_text(0, 2, false, End::Complete)
        );
        assert_eq!(
            "1 checks failed, 0 skipped, stopped by Ctrl-C",
            summary_text(1, 0, true, End::Complete)
        );
        assert_eq!(
            "1 checks failed, 0 skipped, SIGHUP after the last step",
            summary_text(1, 0, false, End::Late(Stop::Hangup))
        );
        assert_eq!(
            "0 checks failed, 0 skipped, stopped by Ctrl-C, Ctrl-C after the last step",
            summary_text(0, 0, true, End::Late(Stop::CtrlC))
        );
        let hard = summary_text(1, 2, true, End::Hard(Stop::CtrlC));
        assert_eq!(
            "NOT COMPLETE: the run was ended at once by Ctrl-C, the Apple TV may not be set \
             back. Until then: 1 checks failed, 2 skipped, stopped by Ctrl-C",
            hard
        );
        assert!(
            summary_text(0, 0, false, End::Hard(Stop::Terminate))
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
        assert_eq!(
            format!("STOP  playback (1500 ms): stopped by Ctrl-C. {STOP_LEFT}"),
            stop_text(Some(("playback", ran)), Ok(()))
        );
        assert_eq!(
            "STOP  stopped by Ctrl-C between two steps",
            stop_text(None, Ok(()))
        );
        assert_eq!(
            "STOP  stopped by Ctrl-C between two steps. The driver is not ready for the end \
             steps: no driver",
            stop_text(None, Err("no driver"))
        );
        // A signal that ends the tool at once: no text about the end steps.
        assert_eq!(
            "STOP  playback (1500 ms): stopped by SIGTERM",
            hard_stop_text("playback", ran, Stop::Terminate, false)
        );
        let second = hard_stop_text("playback", ran, Stop::CtrlC, true);
        assert_eq!(
            "STOP  playback (1500 ms): stopped by Ctrl-C, then Ctrl-C came before the end steps",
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
            Ok(custom.clone()),
            driver_bin(&Build::Custom(custom.clone())).await,
            "taken as it is"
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
