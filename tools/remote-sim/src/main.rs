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
use std::time::Instant;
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
/// Steps at the end that set the Apple TV back and check the driver log.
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
    report: Vec<String>,
    failed: usize,
    skipped: usize,
}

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

    fn selected(&self, name: &str) -> bool {
        selected(&self.opt.only, &self.opt.skip, name)
    }

    /// Run a check and print the result. Returns false for a failure.
    async fn step(&mut self, name: &str, check: impl AsyncFnOnce(&mut Self) -> Check) -> bool {
        if !self.selected(name) {
            return true;
        }
        let start = Instant::now();
        let result = check(self).await;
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
        let mut line = if note.is_empty() {
            format!("{tag}  {name} ({ms} ms)")
        } else {
            format!("{tag}  {name} ({ms} ms): {note}")
        };
        if !self.answers.is_empty() {
            line.push_str(" [owner: ");
            line.push_str(&self.answers.join("; "));
            line.push(']');
            self.answers.clear();
        }
        if !self.notes.is_empty() {
            line.push_str(" [note: ");
            line.push_str(&self.notes.join("; "));
            line.push(']');
            self.notes.clear();
        }
        println!("{line}");
        self.report.push(line);
        tag != "FAIL"
    }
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

/// Step names of `--only` or `--skip`, separated by commas. Refuses a missing value and unknown
/// or empty names.
fn step_list(flag: &str, value: Option<String>) -> Result<Vec<String>, String> {
    let value = value.ok_or_else(|| format!("{flag} needs step names"))?;
    value
        .split(',')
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
    eprintln!("{message}");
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
    let mut driver = Driver::new(&bin, &dir, opt.port);
    if let Err(e) = driver.start().await {
        exit(&e.msg);
    }
    let client = Client::connect(opt.port)
        .await
        .unwrap_or_else(|e| exit(&e.msg));
    println!("Driver log and configuration: {}", dir.display());
    let mut ctx = Ctx {
        opt,
        client,
        driver,
        oracle: None,
        key: String::new(),
        was_on: true,
        answers: Vec::new(),
        notes: Vec::new(),
        declined: None,
        played_app: None,
        siri_pcm: None,
        // Started at once on a terminal, so lines typed before a prompt are dropped. A run in the
        // background with a terminal stdin stops; use `< /dev/null` there.
        stdin: checks::terminal().then(checks::stdin_lines),
        report: Vec::new(),
        failed: 0,
        skipped: 0,
    };
    if ctx.opt.pair_driver {
        let result = pair_driver(&mut ctx, stamp).await;
        ctx.driver.stop().await;
        if let Err(e) = result {
            exit(&format!("driver pairing failed: {e}"));
        }
        return;
    }
    run(&mut ctx).await;
    if let Some(oracle) = &ctx.oracle {
        oracle.close().await;
    }
    ctx.driver.stop().await;
    let summary = format!("{} checks failed, {} skipped", ctx.failed, ctx.skipped);
    println!("\n{summary}");
    ctx.report.push(String::new());
    ctx.report.push(summary);
    let file = format!("test-results/remote-sim-results-{stamp}.md");
    let written = async {
        tokio::fs::create_dir_all("test-results").await?;
        tokio::fs::write(&file, ctx.report.join("\n") + "\n").await
    };
    if written.await.is_ok() {
        println!("Results: {file}");
    }
    // Exit with 1 if a check failed.
    std::process::exit(i32::from(ctx.failed > 0));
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
    // A new file gets mode 600; an old file would keep its mode.
    if let Err(e) = tokio::fs::remove_file(&tmp).await
        && e.kind() != std::io::ErrorKind::NotFound
    {
        return Err(Fail::new(format!("{}: {e}", tmp.display())));
    }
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
        println!("Old pairing kept in {}", old.display());
    }
    tokio::fs::rename(&tmp, target)
        .await
        .map_err(|e| Fail::new(format!("{} -> {}: {e}", tmp.display(), target.display())))?;
    println!("Saved the driver pairing to {}", target.display());
    Ok(())
}

async fn run(ctx: &mut Ctx) {
    ctx.step("metadata", checks::metadata).await;
    ctx.step("setup_input", checks::setup_input).await;
    // A failed setup or connect makes the other checks fail, so only the end steps run then.
    if ctx.step("setup", checks::setup_restore).await
        && ctx.step("entities", checks::entities).await
        && ctx.step("states", checks::states).await
    {
        middle_steps(ctx).await;
    }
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

    /// `STEPS` has the steps of `run` and `middle_steps` in the order they run.
    #[test]
    fn steps_match_run() {
        let src = include_str!("main.rs");
        let middle = body(src, "async fn middle_steps(");
        let run = body(src, "async fn run(").replace("middle_steps(ctx).await", middle);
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
        assert!(step_list("--only", None).is_err(), "missing value");
        for bad in ["", "playbak", "playback,", "a,,b"] {
            assert!(only(bad).is_err(), "{bad:?}");
        }
    }
}
