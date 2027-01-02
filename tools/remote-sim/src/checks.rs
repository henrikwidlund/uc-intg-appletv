// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! The checks. Some ask the owner on the terminal: to start the right video or music with a next
//! item, to choose a speed that tvOS does not take from the second connection, whether Siri
//! answered, and to restart the Apple TV. Without a terminal they do not ask. `siri_direct`
//! compares Siri through ratv directly with Siri through the driver. `tools/manual_test.sh` has
//! the steps that are not checked here yet.

use crate::driver::log::{DriverLog, LogTail, RawLog, driver_log, has_any};
use crate::driver::{Driver, LogMark, RustLog};
use crate::oracle::{
    Content, Modes, MrpView, NO_ORACLE_MRP, Oracle, PASSWORD_VAR, mrp_off, plays, turn_mrp_off,
    wrong_password,
};
use crate::ws::{Client, HEARING_TYPES, field_ids, field_value, is_stop};
use crate::{Check, Ctx, Fail};
use ratv::ExposeSecret;
use ratv::companion::AttentionState;
use ratv::mrp::{Command, PlaybackState, VolumeCapabilities, same_rate};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::time::{Duration, Instant, SystemTime};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::sleep;

mod sends;

pub use sends::position_sends;

macro_rules! ensure {
    ($cond:expr, $($msg:tt)+) => {
        if !$cond {
            return Err(Fail::new(format!($($msg)+)));
        }
    };
}

const SELECTS: [&str; 10] = [
    "app",
    "audio_output",
    "audio_language",
    "subtitles",
    "account",
    "chapter",
    "up_next",
    "playback_speed",
    "shuffle",
    "repeat",
];

const SENSORS: [&str; 13] = [
    "app",
    "audio_output",
    "audio_language",
    "subtitles",
    "playback_speed",
    "shuffle",
    "repeat",
    "episode",
    "genre",
    "content_rating",
    "audio_format",
    "is_live",
    "volume_control",
];

/// Simple commands of the media player.
const SIMPLE_COMMANDS: [&str; 23] = [
    "APP_SWITCHER",
    "SCREENSAVER",
    "CONTROL_CENTER",
    "SKIP_FORWARD",
    "SKIP_BACKWARD",
    "FAST_FORWARD_BEGIN",
    "FAST_FORWARD_END",
    "REWIND_BEGIN",
    "REWIND_END",
    "SWIPE_LEFT",
    "SWIPE_RIGHT",
    "SWIPE_UP",
    "SWIPE_DOWN",
    "PLAY",
    "PAUSE",
    "PLAY_PAUSE_KEY",
    "PLAY_PAUSE_HOLD",
    "LIKE",
    "DISLIKE",
    "NEXT_CHAPTER",
    "PREVIOUS_CHAPTER",
    "CAPTIONS_TOGGLE",
    "CLEAR_IMAGE_CACHE",
];

/// Bundle id of Settings. It is on every Apple TV and plays nothing.
const SETTINGS: &str = "com.apple.TVSettings";

/// Longest entity id that this driver uses. It is a rule of the driver (`MAX_ENTITY_ID_LEN` in
/// `src/entities/mod.rs`), not a limit of the Remote.
const MAX_ENTITY_ID_LEN: usize = 36;

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str().map(str::to_owned))
        .collect()
}

async fn entity_list(ctx: &mut Ctx) -> Result<Vec<Value>, Fail> {
    let list = ctx
        .client
        .request_ok("get_available_entities", json!({}))
        .await?;
    Ok(list["available_entities"]
        .as_array()
        .cloned()
        .unwrap_or_default())
}

async fn entity_ids(ctx: &mut Ctx) -> Result<BTreeSet<String>, Fail> {
    Ok(entity_list(ctx)
        .await?
        .iter()
        .filter_map(|e| e["entity_id"].as_str().map(str::to_owned))
        .collect())
}

/// Subscribes to all entities, sends `connect` and reads the states, in the order of the Remote.
async fn subscribe_all(ctx: &mut Ctx) -> Result<usize, Fail> {
    let ids: Vec<String> = entity_ids(ctx).await?.into_iter().collect();
    ctx.client
        .request_ok("subscribe_events", json!({ "entity_ids": ids }))
        .await?;
    ctx.client.send_event("connect").await?;
    ctx.client.refresh_states().await?;
    Ok(ids.len())
}

/// Wait until the media player is not `UNAVAILABLE`. Returns the state.
async fn wait_available(ctx: &mut Ctx, secs: u64) -> Result<String, Fail> {
    let mp = ctx.mp();
    let state = ctx
        .client
        .wait_attr(&mp, "state", secs, |v| {
            v.as_str().is_some_and(|s| s != "UNAVAILABLE")
        })
        .await?;
    Ok(state.as_str().unwrap_or_default().to_owned())
}

fn mp_state(ctx: &Ctx) -> String {
    ctx.client.text(&ctx.mp(), "state")
}

fn playing(ctx: &Ctx) -> bool {
    matches!(mp_state(ctx).as_str(), "PLAYING" | "PAUSED" | "BUFFERING")
}

/// Response code of a command that is allowed to fail. Fails on a timeout or a slow answer.
async fn command_code(
    ctx: &mut Ctx,
    entity_type: &str,
    entity_id: &str,
    cmd_id: &str,
    params: Value,
) -> Result<u64, Fail> {
    let (response, took) = ctx
        .client
        .command(entity_type, entity_id, cmd_id, params)
        .await?;
    ensure!(
        took < Duration::from_secs(10),
        "{cmd_id} took {} ms",
        took.as_millis()
    );
    Ok(response["code"].as_u64().unwrap_or_default())
}

async fn mp_command(ctx: &mut Ctx, cmd_id: &str, params: Value) -> Result<(), Fail> {
    let mp = ctx.mp();
    ctx.client
        .command_ok("media_player", &mp, cmd_id, params)
        .await
}

async fn press(ctx: &mut Ctx, command: &str) -> Result<(), Fail> {
    let remote = ctx.remote();
    ctx.client
        .command_ok("remote", &remote, "send_cmd", json!({ "command": command }))
        .await
}

/// The [`CLOSED`] lines of the driver in its log after `mark`, joined with " | ". Empty if there
/// is none.
fn closed_lines(driver: &Driver, mark: LogMark) -> String {
    driver_log(driver, mark).lines_with(&CLOSED).join(" | ")
}

/// Wait up to `secs` until a driver line after `mark` has `pattern` in its message.
async fn wait_log(ctx: &mut Ctx, mark: LogMark, pattern: &str, secs: u64) -> Result<(), Fail> {
    wait_log_any(ctx, mark, &[pattern], secs).await
}

/// [`wait_log`] for a line with any of `patterns`.
async fn wait_log_any(
    ctx: &mut Ctx,
    mark: LogMark,
    patterns: &[&str],
    secs: u64,
) -> Result<(), Fail> {
    let deadline = Instant::now() + Duration::from_secs(secs);
    let mut tail = LogTail::new(mark);
    loop {
        let log = tail.read(&ctx.driver);
        if patterns.iter().any(|p| log.contains(p)) {
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "no driver log line with '{}' in {secs} s",
            patterns.join("' or '")
        );
        ctx.client.listen_ms(100).await?;
    }
    Ok(())
}

/// The oracle, or a skip when there is none.
fn oracle(ctx: &Ctx) -> Result<&Oracle, Fail> {
    ctx.oracle
        .as_ref()
        .ok_or_else(|| Fail::skip("no second connection to compare with"))
}

/// The MRP values of the second connection, or a skip without it or without its MRP. For a
/// check that cannot go on without MRP: it sets a value over MRP, or its whole result needs the
/// command list, shuffle, repeat or the rate. A check that goes on and only leaves out one
/// compare uses [`compare_oracle`].
fn oracle_mrp(ctx: &Ctx) -> Result<MrpView<'_>, Fail> {
    oracle(ctx)?.mrp().ok_or_else(|| Fail::skip(NO_ORACLE_MRP))
}

/// Open the second connection again if its MRP or Companion is closed, for example after the
/// Apple TV closed MRP in standby. Turns the Apple TV on first, see [`driver_on`]. Skips without a
/// second connection, when the new connection fails, or when it has no MRP. After a failed connect
/// the old connection stays. Other errors, for example from `on`, the power wait or the 3 s
/// listen, are a FAIL.
async fn reopen_oracle(ctx: &mut Ctx) -> Result<(), Fail> {
    let o = oracle(ctx)?;
    if o.has_mrp() && o.has_companion() {
        return Ok(());
    }
    // The power wait reads Companion of the second connection: wait with the new one.
    let woke = driver_on(ctx).await?;
    reconnect_oracle(ctx).await.map_err(|e| {
        if e.skip {
            Fail::skip(format!("second connection not open again: {}", e.msg))
        } else {
            e
        }
    })?;
    if woke {
        wait_power(ctx, true, 10).await?;
    }
    oracle_mrp(ctx).map(|_| ())
}

/// Open MRP of the second connection again when it is closed and the Apple TV is on. tvOS closes
/// MRP when the playing app changes, and its MRP port refuses connections for a few seconds.
/// Tries for about 10 s. If MRP stays closed, the checks compare less, see [`compare_oracle`].
///
/// It makes no connect while the second connection has MRP turned off, and it stops after an
/// AirPlay password error, see [`mrp_off`]: each try could send a wrong password.
pub async fn reopen_mrp(ctx: &mut Ctx) {
    let Some(o) = ctx.oracle.as_mut() else {
        return;
    };
    // In standby MRP is closed on purpose.
    if o.has_mrp() || !o.last_power_state().is_on() || mrp_off() {
        return;
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while o.reopen_mrp().await.is_err() {
        if Instant::now() >= deadline || mrp_off() {
            return;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    crate::out(
        "      MRP of the second connection is open again (tvOS closes it when the playing app \
         changes)",
    );
}

// ---------------------------------------------------------------- setup

pub async fn metadata(ctx: &mut Ctx) -> Check {
    let version = ctx
        .client
        .request_ok("get_driver_version", Value::Null)
        .await?;
    let metadata = ctx
        .client
        .request_ok("get_driver_metadata", Value::Null)
        .await?;
    ensure!(
        metadata["driver_id"] == "appletv_rs",
        "driver_id is {}",
        metadata["driver_id"]
    );
    ensure!(
        metadata["setup_data_schema"].is_object(),
        "no setup_data_schema"
    );
    Ok(format!("driver {}", version["version"]["driver"]))
}

async fn start_setup(ctx: &mut Ctx, reconfigure: bool) -> Result<Value, Fail> {
    start_setup_with(ctx, reconfigure, json!({})).await
}

/// Start a setup with _Advanced setup_ ticked on the first page.
async fn start_advanced_setup(ctx: &mut Ctx, reconfigure: bool) -> Result<Value, Fail> {
    start_setup_with(ctx, reconfigure, json!({ "uc.expert": "true" })).await
}

/// Start a setup with the values of the first page.
async fn start_setup_with(ctx: &mut Ctx, reconfigure: bool, data: Value) -> Result<Value, Fail> {
    ctx.client
        .request_ok(
            "setup_driver",
            json!({ "reconfigure": reconfigure, "setup_data": data }),
        )
        .await?;
    ctx.client.next_page(10).await
}

/// Start a setup in the configuration mode with _Advanced setup_ and choose `action` in the
/// menu. For an action of a device, the device of `ctx.key` is chosen when the device page
/// comes. Returns the page of the action. `wait` is the time in s for that page.
async fn menu_action(ctx: &mut Ctx, action: &str, wait: u64) -> Result<Value, Fail> {
    let menu = start_advanced_setup(ctx, true).await?;
    ensure!(
        field_ids(&menu).contains(&"uc.action".to_owned()),
        "configuration mode page: {menu}"
    );
    ctx.client.answer(json!({ "uc.action": action })).await?;
    let page = ctx.client.next_page(wait).await?;
    let ids = field_ids(&page);
    // The device page has only the device choice.
    if ids == ["uc.device"] {
        let key = ctx.key.clone();
        ctx.client.answer(json!({ "uc.device": key })).await?;
        return ctx.client.next_page(wait).await;
    }
    Ok(page)
}

/// Abort the setup flow like a user on the Remote, then read events for 500 ms. Setup events
/// from before the abort are dropped.
async fn abort(ctx: &mut Ctx) -> Result<(), Fail> {
    ctx.client.clear_setup();
    ctx.client
        .send(json!({
            "kind": "event",
            "msg": "abort_driver_setup",
            "cat": "DEVICE",
            // `IntegrationSetupError::Aborted` of uc_api.
            "msg_data": { "error": "ABORTED" },
        }))
        .await?;
    ctx.client.listen_ms(500).await
}

/// [`abort`] for a setup flow that waits for user input. Fails if a setup event comes in the
/// 500 ms after the abort: the driver sends none.
async fn abort_open_setup(ctx: &mut Ctx) -> Result<(), Fail> {
    abort(ctx).await?;
    let events = ctx.client.clear_setup();
    ensure!(events == 0, "{events} setup events after the abort");
    Ok(())
}

/// Start an advanced first setup and choose `mode` on the advanced setup page. Returns the next
/// page.
async fn advanced_mode(ctx: &mut Ctx, mode: &str) -> Result<Value, Fail> {
    let page = start_advanced_setup(ctx, false).await?;
    ensure!(
        field_ids(&page).contains(&"uc.mode".to_owned()),
        "advanced setup page: {page}"
    );
    ctx.client.answer(json!({ "uc.mode": mode })).await?;
    ctx.client.next_page(10).await
}

/// Start an advanced first setup and check that the next page is the address page.
async fn start_address_page(ctx: &mut Ctx) -> Result<(), Fail> {
    let page = advanced_mode(ctx, "address").await?;
    ensure!(
        field_ids(&page).contains(&"uc.address".to_owned()),
        "address page: {page}"
    );
    Ok(())
}

/// Invalid input on the address page shows the page again.
pub async fn setup_input(ctx: &mut Ctx) -> Check {
    start_address_page(ctx).await?;
    ctx.client
        .answer(json!({ "uc.address": "not an address" }))
        .await?;
    let again = ctx.client.next_page(10).await?;
    ensure!(
        field_ids(&again).contains(&"uc.address".to_owned()),
        "no address page after a bad address: {again}"
    );
    abort_open_setup(ctx).await?;
    Ok("bad address refused, setup aborted".into())
}

/// Part of the driver log lines when the driver scans the network for the Apple TV.
const NETWORK_SCAN: &str = "scanning the network";

/// A setup search with the address of `--search-address`, for example an IPv6 address of the
/// Apple TV. The driver must find the Apple TV with a query to that address, without a scan of
/// the network. It notes the time from the address to the next setup page, then aborts the
/// setup. Only with `--only setup_search`: the next page can be the PIN page, which shows a PIN
/// on the Apple TV, or the page for the AirPlay password.
pub async fn setup_search(ctx: &mut Ctx) -> Check {
    let Some(address) = ctx.opt.search_address else {
        return Err(Fail::skip("no --search-address"));
    };
    let mark = ctx.driver.log_len();
    start_address_page(ctx).await?;
    let start = Instant::now();
    ctx.client
        .answer(json!({ "uc.address": address.to_string() }))
        .await?;
    let page = ctx.client.next_page(30).await?;
    let took = start.elapsed().as_millis();
    let fields = field_ids(&page);
    abort_open_setup(ctx).await?;
    let scanned = driver_log(&ctx.driver, mark).contains(NETWORK_SCAN);
    ensure!(
        !scanned,
        "the driver scanned the network: no answer from the address, page after {took} ms"
    );
    ensure!(
        fields
            .iter()
            .any(|f| f == "pin" || f == "uc.choice" || f == PASSWORD_FIELD),
        "no Apple TV found, page after {took} ms: {page}"
    );
    Ok(format!(
        "page with {fields:?} {took} ms after the address, no scan of the network"
    ))
}

/// Pair the driver with the Apple TV at `--address` through the setup flow, or with a found
/// Apple TV without it. The PIN is read from the terminal. When the driver shows the password
/// page in place of the PIN page, the answer is the password of [`PASSWORD_VAR`], see
/// [`password_pairing`].
pub async fn pair_driver(ctx: &mut Ctx) -> Check {
    let wrong = ctx.opt.wrong_pin;
    pair_flow(ctx, wrong).await?;
    Ok(if wrong {
        "each wrong PIN shows the PIN page again with a new PIN, then the driver paired".into()
    } else if ctx.opt.wrong_password {
        "the wrong password shows the password page again, then the driver paired".into()
    } else {
        "driver paired".into()
    })
}

/// Wrong PINs that `--wrong-pin` sends before the right one. The driver accepts 3 in all, so
/// the third would end the setup.
const WRONG_PINS: usize = 2;

/// One setup flow up to the end. The PIN is read from the terminal. With `wrong`, the wrong
/// PIN 0000 goes first [`WRONG_PINS`] times: each time the PIN page must show again with an
/// error, and the Apple TV shows a new PIN.
///
/// When the password page shows in place of the PIN page, [`password_pairing`] answers it. With
/// `--wrong-password` and the PIN page, the setup is aborted and nothing is sent.
async fn pair_flow(ctx: &mut Ctx, wrong: bool) -> Result<(), Fail> {
    let mut page = if let Some(address) = ctx.opt.address {
        start_address_page(ctx).await?;
        ctx.client
            .answer(json!({ "uc.address": address.to_string() }))
            .await?;
        ctx.client.next_page(30).await?
    } else {
        start_setup(ctx, false).await?
    };
    if field_ids(&page).contains(&"uc.choice".to_owned()) {
        let choice = field_value(&page, "uc.choice")
            .filter(|c| !c.is_empty())
            .ok_or_else(|| Fail::new(format!("no device to choose: {page}")))?;
        ctx.client.answer(json!({ "uc.choice": choice })).await?;
        page = ctx.client.next_page(30).await?;
    }
    if has_password_field(&page) {
        let page = password_pairing(ctx).await?;
        return device_page(ctx, &page).await;
    }
    ensure!(
        field_ids(&page).contains(&"pin".to_owned()),
        "PIN page: {page}"
    );
    if ctx.opt.wrong_password {
        abort(ctx).await?;
        return Err(Fail::new(
            "the PIN page shows: the Apple TV does not announce Require Password, so \
             --wrong-password sends nothing",
        ));
    }
    if wrong {
        for n in 1..=WRONG_PINS {
            crate::out(format!(
                "Sending the wrong PIN 0000 ({n} of {WRONG_PINS}). A PIN shows on the Apple TV: \
                 do not type it."
            ));
            ctx.client.answer(json!({ "pin": "0000" })).await?;
            let again = ctx.client.next_page(30).await?;
            ensure!(
                field_ids(&again).contains(&"pin".to_owned())
                    && again.to_string().contains("Enter the new PIN"),
                "no PIN page with an error after wrong PIN {n}: {again}"
            );
            crate::out("The PIN page shows again. The Apple TV shows a new PIN.");
        }
    }
    crate::out("Type the PIN shown on the Apple TV and press Enter:");
    let pin = read_pin(ctx).await?;
    ctx.client.answer(json!({ "pin": pin })).await?;
    let page = ctx.client.next_page(30).await?;
    device_page(ctx, &page).await
}

/// Confirm `page`, the device page of a new Apple TV, and wait for the end of the setup.
async fn device_page(ctx: &mut Ctx, page: &Value) -> Result<(), Fail> {
    ensure!(
        field_ids(page).contains(&"global_volume".to_owned()),
        "device page: {page}"
    );
    // Missing fields keep their values.
    ctx.client.answer(json!({})).await?;
    ctx.client.setup_done(30).await
}

/// Id of the AirPlay password field of the setup pages.
const PASSWORD_FIELD: &str = "airplay_password";

/// Text of the password page after a password that the Apple TV did not accept.
const WRONG_PASSWORD_TEXT: &str = "The Apple TV did not accept the AirPlay password.";

/// Text of the configure page of a device that needs an AirPlay password.
const PASSWORD_ASKED: &str = "The Apple TV asks for an AirPlay password.";

/// Mark of a device that needs an AirPlay password, in the device list of the setup.
const PASSWORD_MARK: &str = "AirPlay password needed";

/// Part of the driver log line of a password error of a device without a stored password.
const PASSWORD_NEEDED: &str = "AirPlay password needed";

/// Part of the driver log line when the Apple TV did not accept the stored password.
const PASSWORD_NOT_ACCEPTED: &str = "AirPlay password not accepted";

/// Part of the driver log line when the Apple TV has locked its password check.
const PASSWORD_LOCKED: &str = "the Apple TV locked the AirPlay password check";

/// Part of the driver log line of a wrong AirPlay password in a pairing.
const PAIRING_WRONG_PASSWORD: &str = "wrong AirPlay password";

/// Part of the driver log line at WARN of a password error outside the MRP join.
const MRP_NOT_CONNECTED: &str = "] MRP not connected, ";

/// Part of the driver log line at WARN of a failed MRP join. After a password error, the
/// password line follows it at INFO.
const MRP_JOIN_FAILED: &str = "] MRP did not connect: ";

/// The driver log lines of an AirPlay password that the Apple TV did not accept. Each one can
/// be a wrong password that counts toward the lock of the password check of the Apple TV. The
/// line of [`PASSWORD_NEEDED`] is not here: that connect sent no password.
const REFUSED_LINES: [&str; 3] = [
    PASSWORD_NOT_ACCEPTED,
    PASSWORD_LOCKED,
    PAIRING_WRONG_PASSWORD,
];

/// The driver log lines of a password error of an MRP connect, one for each error.
const PASSWORD_LINES: [&str; 3] = [PASSWORD_NEEDED, PASSWORD_NOT_ACCEPTED, PASSWORD_LOCKED];

/// Longest wait in s for the page after a password. After a wrong password, the driver starts
/// a new pairing first, with a time limit of 30 s.
const PASSWORD_PAGE_SECS: u64 = 45;

/// The first driver log line of an AirPlay password that the Apple TV did not accept and that no
/// check expects. The `airplay_password` step with `--wrong-password` expects
/// [`Ctx::wrong_lines`] of them. `None` without such a line.
///
/// This is the guard against a lock of the password check of the Apple TV: after such a line,
/// no other check starts and the driver is not started again, so a wrong password of
/// [`PASSWORD_VAR`] or of the pairing file is sent at most 2 times by the driver.
pub fn refused_line(ctx: &Ctx) -> Option<String> {
    driver_log(&ctx.driver, LogMark::START)
        .lines_with(&REFUSED_LINES)
        .get(ctx.wrong_lines)
        .map(|line| (*line).to_owned())
}

/// Fails when [`refused_line`] finds a line. For each start of the driver: a new driver sends
/// the stored password again.
fn no_refused_password(ctx: &Ctx) -> Result<(), Fail> {
    match refused_line(ctx) {
        Some(line) => Err(Fail::new(format!(
            "the driver is not started again: its log has a line of an AirPlay password that the \
             Apple TV did not accept, and a new start sends the password again. Line: {line}"
        ))),
        None => Ok(()),
    }
}

/// True if `page` has the AirPlay password field.
fn has_password_field(page: &Value) -> bool {
    field_ids(page).iter().any(|id| id == PASSWORD_FIELD)
}

/// The password of [`PASSWORD_VAR`], or a failure that names the variable.
fn env_password() -> Result<ratv::SecretString, Fail> {
    crate::oracle::airplay_password().ok_or_else(|| {
        Fail::new(format!(
            "{PASSWORD_VAR} is not set: set it to the AirPlay password of the Apple TV"
        ))
    })
}

/// The next setup page, or `None` at the end of the setup with the state `OK`. Fails if the
/// setup fails.
async fn page_or_done(ctx: &mut Ctx, secs: u64) -> Result<Option<Value>, Fail> {
    loop {
        let event = ctx.client.next_setup(secs).await?;
        if let Some(input) = event["require_user_action"]["input"].as_object() {
            return Ok(Some(Value::Object(input.clone())));
        }
        if is_stop(&event) {
            return if event["state"] == "OK" {
                Ok(None)
            } else {
                Err(Fail::new(format!("setup failed: {event}")))
            };
        }
    }
}

/// Answer the password page of a pairing, which is open, with the password of [`PASSWORD_VAR`].
/// Returns the next page, or `None` at the end of the setup. `begin` is the start of the times
/// in the log of the tool.
///
/// Without the variable, the setup is aborted and nothing is sent. When the password page shows
/// again, the Apple TV did not accept the password: the setup is aborted, so no other password
/// is sent.
async fn send_password(ctx: &mut Ctx, begin: Instant) -> Result<Option<Value>, Fail> {
    let password = match env_password() {
        Ok(password) => password,
        Err(e) => {
            abort(ctx).await?;
            return Err(e);
        }
    };
    step_line(
        begin,
        &format!("the password page is answered with the password of {PASSWORD_VAR}"),
    );
    ctx.client
        .answer(json!({ PASSWORD_FIELD: password.expose_secret() }))
        .await?;
    let next = page_or_done(ctx, PASSWORD_PAGE_SECS).await?;
    if next.as_ref().is_some_and(has_password_field) {
        abort(ctx).await?;
        return Err(Fail::new(format!(
            "the Apple TV did not accept the password of {PASSWORD_VAR}: the password page shows \
             again. The setup is aborted and no other password is sent. This was 1 wrong \
             password: the Apple TV locks its password check after 7"
        )));
    }
    Ok(next)
}

/// The password page of `pair-driver`, which is open in place of the PIN page. It is answered
/// with the password of [`PASSWORD_VAR`]. Returns the next page, the device page.
///
/// - With `--wrong-pin`, or without the variable, the setup is aborted and nothing is sent.
/// - With `--wrong-password`, one wrong password goes first: the password page must show again with
///   [`WRONG_PASSWORD_TEXT`], and the driver log must have the line of the first wrong password.
///   Then the password of the variable is sent. When the Apple TV does not accept it either, the
///   setup is aborted: no third password is sent.
async fn password_pairing(ctx: &mut Ctx) -> Result<Value, Fail> {
    let begin = Instant::now();
    if ctx.opt.wrong_pin {
        abort(ctx).await?;
        return Err(Fail::new(
            "the password page shows in place of the PIN page: the Apple TV announces Require \
             Password, so --wrong-pin sends nothing",
        ));
    }
    if ctx.opt.wrong_password {
        // Before the wrong password: without the right one, the run cannot go on after it.
        let password = match env_password() {
            Ok(password) => password,
            Err(e) => {
                abort(ctx).await?;
                return Err(e);
            }
        };
        crate::out(
            "--wrong-password: one wrong AirPlay password is sent to the Apple TV. The Apple TV \
             locks its password check after 7 wrong passwords.",
        );
        let mark = ctx.driver.log_len();
        step_line(begin, "the password page is answered with a wrong password");
        ctx.client
            .answer(json!({ PASSWORD_FIELD: wrong_password(password.expose_secret()) }))
            .await?;
        let wrong_line = format!("{PAIRING_WRONG_PASSWORD} 1 of 3, pairing again: ");
        let again = page_or_done(ctx, PASSWORD_PAGE_SECS).await;
        let log = driver_log(&ctx.driver, mark);
        let lines = log.lines_with(&[wrong_line.as_str(), "pairing failed: "]);
        // The error of the wrong password is in these lines.
        for line in &lines {
            crate::out(format_args!("      {line}"));
        }
        let again = again.map_err(|e| {
            Fail::new(format!(
                "{} after the wrong password. Driver lines: {}",
                e.msg,
                lines.join(" | ")
            ))
        })?;
        let shown = again
            .as_ref()
            .is_some_and(|p| has_password_field(p) && p.to_string().contains(WRONG_PASSWORD_TEXT));
        if !shown {
            abort(ctx).await?;
            return Err(Fail::new(format!(
                "no password page with \"{WRONG_PASSWORD_TEXT}\" after the wrong password: \
                 {again:?}"
            )));
        }
        step_line(begin, "the password page shows again with its text");
        if !log.contains(&wrong_line) {
            abort(ctx).await?;
            return Err(Fail::new(format!(
                "the driver log has no line with '{wrong_line}'"
            )));
        }
    }
    let next = send_password(ctx, begin).await?;
    next.ok_or_else(|| Fail::new("the setup ended after the password, without the device page"))
}

/// Read the PIN from the terminal.
async fn read_pin(ctx: &mut Ctx) -> Result<String, Fail> {
    // A PIN from a pipe is kept.
    if terminal() {
        drop_typed_lines(ctx);
    }
    let line = read_line(ctx).await?.unwrap_or_default();
    let pin = line.trim();
    ensure!(!pin.is_empty(), "no PIN");
    Ok(pin.to_owned())
}

/// Lines of the terminal. One thread reads them, so no typed line is lost between two reads.
/// The channel closes at the end of the input.
pub fn stdin_lines() -> tokio::sync::mpsc::UnboundedReceiver<String> {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    std::thread::spawn(move || {
        use std::io::BufRead;
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    rx
}

/// Throw away the lines typed before a prompt, so they do not answer it.
fn drop_typed_lines(ctx: &mut Ctx) {
    if let Some(rx) = ctx.stdin.as_mut() {
        while rx.try_recv().is_ok() {}
    }
}

/// Read a line from the terminal. `None` at the end of the input. The WebSocket is read
/// meanwhile, so a closed connection fails the check and the states stay current.
async fn read_line(ctx: &mut Ctx) -> Result<Option<String>, Fail> {
    let rx = ctx.stdin.get_or_insert_with(stdin_lines);
    loop {
        tokio::select! {
            line = rx.recv() => return Ok(line),
            result = ctx.client.listen_ms(500) => result?,
        }
    }
}

/// What the owner answered.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Answer {
    Done,
    Yes,
    No,
    Skip,
    /// The input ended, so the owner cannot answer.
    NoInput,
    /// Stdin is not a terminal, so the question is not asked.
    NoTerminal,
}

impl Answer {
    /// Why an [`Ask::Action`] is not done after this answer. `no_input` is the text for
    /// [`Answer::NoInput`].
    const fn not_done(self, no_input: &'static str) -> &'static str {
        match self {
            Self::NoInput => no_input,
            Self::NoTerminal => NO_TERMINAL,
            Self::Skip | Self::Done | Self::Yes | Self::No => "the owner skipped",
        }
    }
}

/// Kind of question to the owner.
#[derive(Clone, Copy)]
enum Ask {
    /// Something to do. Enter means it is done, s skips. The texts say what each key means.
    Action {
        done: &'static str,
        skip: &'static str,
    },
    /// A yes or no question. The texts say what y, n and s mean.
    Question {
        yes: &'static str,
        no: &'static str,
        skip: &'static str,
    },
}

/// Report text for a question that is not asked, because stdin is not a terminal.
const NO_TERMINAL: &str = "not asked: no terminal";

/// What s + Enter means for most questions.
const SKIP_CHECK: &str = "skip this check";

/// Ask the owner on the terminal and wait for the answer. Without a terminal it returns
/// `NoTerminal`, at the end of the input `NoInput`. The question and the answer go to the report
/// of the step.
async fn ask(ctx: &mut Ctx, kind: Ask, text: &str) -> Result<Answer, Fail> {
    ask_hint(ctx, kind, text, None).await
}

/// [`ask`] with a `hint` line under the question. The report gets only the question.
async fn ask_hint(
    ctx: &mut Ctx,
    kind: Ask,
    text: &str,
    hint: Option<&str>,
) -> Result<Answer, Fail> {
    if !terminal() {
        ctx.answers.push(format!("{text:?}: {NO_TERMINAL}"));
        return Ok(Answer::NoTerminal);
    }
    let keys = keys_text(kind);
    drop_typed_lines(ctx);
    match hint {
        Some(hint) => crate::out(format_args!("\n  >>> {text}\n  {hint}\n  {keys}")),
        None => crate::out(format_args!("\n  >>> {text}\n  {keys}")),
    }
    let answer = loop {
        let Some(line) = read_line(ctx).await? else {
            break Answer::NoInput;
        };
        match parse_answer(kind, &line) {
            Some(answer) => break answer,
            None => crate::out(format_args!("  Unknown answer. {keys}")),
        }
    };
    ctx.answers.push(format!("{text:?}: {answer:?}"));
    Ok(answer)
}

/// The line that says what each key does.
fn keys_text(kind: Ask) -> String {
    match kind {
        Ask::Action { done, skip } => format!("Enter = {done}, s + Enter = {skip}"),
        Ask::Question { yes, no, skip } => {
            format!("y + Enter = {yes}, n + Enter = {no}, s + Enter = {skip}")
        }
    }
}

/// The answer of a typed line. `None` for a line that is not a key of `kind`.
fn parse_answer(kind: Ask, line: &str) -> Option<Answer> {
    match (kind, line.trim().to_ascii_lowercase().as_str()) {
        (_, "s") => Some(Answer::Skip),
        (Ask::Action { .. }, "") => Some(Answer::Done),
        (Ask::Question { .. }, "y") => Some(Answer::Yes),
        (Ask::Question { .. }, "n") => Some(Answer::No),
        _ => None,
    }
}

/// [`need_playback`], after a wait of up to 10 s for the driver to show the playback.
async fn driver_plays(ctx: &mut Ctx, seen: PlaybackSeen) -> Result<(), Fail> {
    let deadline = Instant::now() + Duration::from_secs(10);
    while need_playback(ctx, seen).is_err() && Instant::now() < deadline {
        ctx.client.listen_ms(200).await?;
    }
    need_playback(ctx, seen)
}

/// True if the second connection has an open MRP connection.
fn has_mrp(ctx: &Ctx) -> bool {
    ctx.oracle.as_ref().is_some_and(Oracle::has_mrp)
}

/// Whether a helper compared a value with the second connection. The caller must use it: a
/// result text can claim a value of the Apple TV only after [`Seen::Yes`].
#[must_use]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Seen {
    /// The second connection showed the value.
    Yes,
    /// Nothing was compared: there is no second connection, or its MRP is closed. See
    /// [`compare_oracle`].
    NotCompared,
}

impl Seen {
    /// For a caller whose result text does not claim this compare. A compare that was left out
    /// because MRP is closed is in the note of the step result, see [`compare_oracle`].
    const fn note_only(self) {}

    /// `NotCompared` if this or `other` is.
    const fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::Yes, Self::Yes) => Self::Yes,
            _ => Self::NotCompared,
        }
    }
}

/// The second connection for one compare of the playback state, the rate, now playing or the
/// volume, in a check that goes on without the compare. `None` without it or without its MRP:
/// these values are complete only over MRP, and the volume keeps its last value after MRP
/// closes. A compare that is left out, because MRP is closed, adds a note to the step result.
/// A check that cannot go on without MRP uses [`oracle_mrp`], which skips. The MRP values can
/// be read only through an [`MrpView`], made by [`Oracle::mrp`]; these two are the usual way to
/// get one.
fn compare_oracle(ctx: &Ctx) -> Option<MrpView<'_>> {
    let view = ctx.oracle.as_ref()?.mrp();
    if view.is_none() {
        ctx.no_mrp_compare.set(true);
    }
    view
}

/// What the second connection says about the content that a check needs.
#[derive(Debug, PartialEq, Eq)]
enum Shown {
    /// MRP shows the content.
    There,
    /// MRP shows that this is missing.
    Missing(String),
    /// There is no second connection, or its MRP is closed.
    NotKnown,
}

impl Shown {
    /// From what is missing: `None` without a view of the MRP values, `Some(None)` if nothing
    /// is missing.
    fn of(missing: Option<Option<String>>) -> Self {
        match missing {
            None => Self::NotKnown,
            Some(None) => Self::There,
            Some(Some(missing)) => Self::Missing(missing),
        }
    }
}

/// What the second connection says about `need`. A closed MRP adds the note of
/// [`compare_oracle`] to the step result.
fn content_shown(ctx: &Ctx, need: Content) -> Shown {
    Shown::of(compare_oracle(ctx).map(|o| o.missing(need)))
}

/// True if stdin is a terminal, so the owner can answer.
pub fn terminal() -> bool {
    use std::io::IsTerminal;
    std::io::stdin().is_terminal()
}

/// Wait up to `secs` until the second connection reports `need`. Returns what it shows at the
/// end. It returns at once when the content is there or MRP is closed. The first time MRP is
/// closed, it tries to open it again, see [`reopen_mrp`].
async fn wait_content(ctx: &mut Ctx, need: Content, secs: u64) -> Result<Shown, Fail> {
    let deadline = Instant::now() + Duration::from_secs(secs);
    let mut reopened = false;
    loop {
        // The new content can close MRP: open it again once.
        if !reopened && !has_mrp(ctx) {
            reopen_mrp(ctx).await;
            reopened = true;
        }
        let shown = content_shown(ctx, need);
        if !matches!(shown, Shown::Missing(_)) || Instant::now() >= deadline {
            return Ok(shown);
        }
        ctx.client.listen_ms(500).await?;
    }
}

/// Remember the content as not started, with `reason`. Keeps the least content.
fn decline(ctx: &mut Ctx, need: Content, reason: String) {
    // Nothing plays or no title: no content can be checked without the owner.
    let need = if matches!(content_shown(ctx, Content::Playing), Shown::Missing(_)) {
        Content::Playing
    } else {
        need
    };
    if ctx.declined.as_ref().is_none_or(|(d, _)| need < *d) {
        ctx.declined = Some((need, reason));
    }
}

/// Check that the Apple TV plays `need`. If not, open the app that played before when nothing
/// plays or the item has no title, then ask the owner until it is right or the owner skips.
/// When MRP of the second connection shows the content, it waits up to 10 s for the driver.
/// First it opens the second connection again if its MRP or Companion is closed, see
/// [`reopen_oracle`]. If that skips, it adds a note to the step result and goes on with what is
/// open.
/// Without the second connection or its MRP, only the driver state counts, at once, see
/// [`need_playback`]. The same holds when MRP closes while the check waits for the content or
/// for the owner.
async fn need_content(ctx: &mut Ctx, need: Content, seen: PlaybackSeen) -> Result<(), Fail> {
    if ctx.oracle.is_some()
        && let Err(e) = reopen_oracle(ctx).await
    {
        if !e.skip {
            return Err(e);
        }
        ctx.notes
            .push(format!("{e}, the check goes on with less to compare"));
    }
    if !has_mrp(ctx) {
        return need_playback(ctx, seen);
    }
    let mut missing = match content_shown(ctx, need) {
        Shown::There => return content_found(ctx, need, seen).await,
        Shown::NotKnown => return need_playback(ctx, seen),
        Shown::Missing(missing) => missing,
    };
    // Content that was not started before: do not ask again.
    if let Some((_, reason)) = ctx.declined.as_ref().filter(|(d, _)| *d <= need) {
        return Err(Fail::skip(reason.clone()));
    }
    // Nothing plays or the item has no title, for example after Settings came to the front:
    // open the app that played.
    if let Some(app) = ctx.played_app.clone()
        && matches!(content_shown(ctx, Content::Playing), Shown::Missing(_))
        && has_value(ctx, &ctx.mp(), "source_list", &app)
    {
        mp_command(ctx, "select_source", json!({ "source": app })).await?;
        match wait_content(ctx, need, 10).await? {
            Shown::There => return content_found(ctx, need, seen).await,
            Shown::NotKnown => return need_playback(ctx, seen),
            Shown::Missing(still) => missing = still,
        }
    }
    if !terminal() {
        decline(ctx, need, format!("{NO_TERMINAL}, needs {}", need.text()));
        return Err(Fail::skip(format!(
            "{NO_TERMINAL}, needs {}: {missing}",
            need.text()
        )));
    }
    // Ask until the content is right or the owner skips. Each prompt says what is wrong now.
    let mut keys = Ask::Action {
        done: "it plays",
        skip: "skip the checks that need it",
    };
    loop {
        let text = content_prompt(ctx, need, &missing);
        let answer = ask(ctx, keys, &text).await?;
        if answer != Answer::Done {
            let why = answer.not_done("not started (no input)");
            let reason = format!("{why}: {}: {missing}", need.text());
            decline(ctx, need, reason.clone());
            return Err(Fail::skip(reason));
        }
        // Time for the new item to load.
        match wait_content(ctx, need, 5).await? {
            Shown::There => return content_found(ctx, need, seen).await,
            Shown::NotKnown => return need_playback(ctx, seen),
            Shown::Missing(still) => missing = still,
        }
        keys = Ask::Action {
            done: "check again",
            skip: "skip the checks that need it",
        };
    }
}

/// Prompt for missing content: what plays now, what is missing, and what to open.
fn content_prompt(ctx: &Ctx, need: Content, missing: &str) -> String {
    // After the video checks, the later checks that need any playback ask for a video again.
    let need = if need == Content::Playing && ctx.video_seen {
        Content::Video
    } else {
        need
    };
    let start = need.start();
    match compare_oracle(ctx).map(MrpView::now_text) {
        Some(Some(now)) => format!(
            "Now playing: {now}. The next checks need {}. Missing: {missing}. {} {start}",
            need.text(),
            need.open()
        ),
        Some(None) => format!("Nothing plays. Open {} {start}", need.text()),
        None => format!(
            "It is not known what plays: {NO_ORACLE_MRP}. Open {} {start}",
            need.text()
        ),
    }
}

/// For the moment right after MRP of the second connection showed the content
/// ([`Shown::There`]): remember its app, then wait for the driver, see [`driver_plays`].
async fn content_found(ctx: &mut Ctx, need: Content, seen: PlaybackSeen) -> Result<(), Fail> {
    // Only an item that plays: a paused item can be an old item of another app. A paused movie
    // counts: chapters and languages rule out such an old item.
    let app = ctx.oracle.as_ref().and_then(Oracle::mrp).and_then(|o| {
        o.active_app()
            .or_else(|| (need == Content::Movie).then(|| o.playing_app()).flatten())
    });
    if let Some(app) = app {
        ctx.played_app = Some(app.to_owned());
    }
    if need != Content::Playing {
        ctx.video_seen = true;
    }
    // Only the skip of `need_playback` gets this text: another error, for example a closed
    // WebSocket, stays as it is.
    driver_plays(ctx, seen).await.map_err(|e| {
        if e.skip {
            Fail::skip(format!(
                "the second connection showed the content, the driver shows {} after 10 s",
                mp_state(ctx)
            ))
        } else {
            e
        }
    })
}

/// The driver config with the pairing, as backup text.
///
/// A run with `--only airplay_password_setting` gets the text without the stored AirPlay
/// passwords: the person may start that run with `Require Password` on and another password,
/// and each driver start with a stored password would then send a wrong one.
fn backup_text(ctx: &Ctx) -> Result<String, Fail> {
    let text = std::fs::read_to_string(&ctx.opt.config).map_err(|e| {
        Fail::new(format!(
            "{}: {e}. Pair the driver one time with `remote-sim pair-driver <address>`",
            ctx.opt.config.display()
        ))
    })?;
    let mut devices: Value = serde_json::from_str(&text)
        .map_err(|e| Fail::new(format!("{}: {e}", ctx.opt.config.display())))?;
    ensure!(
        devices.as_array().is_some_and(|d| !d.is_empty()),
        "no devices in {}",
        ctx.opt.config.display()
    );
    if ctx.opt.only.iter().any(|n| n == "airplay_password_setting") {
        for device in devices.as_array_mut().into_iter().flatten() {
            if let Some(device) = device.as_object_mut() {
                device.remove(PASSWORD_FIELD);
            }
        }
    }
    Ok(devices.to_string())
}

/// First setup with the pairing of `--config`, through a restore.
pub async fn setup_restore(ctx: &mut Ctx) -> Check {
    let backup = backup_text(ctx)?;
    let page = advanced_mode(ctx, "restore").await?;
    ensure!(
        field_ids(&page).contains(&"uc.config".to_owned()),
        "restore page: {page}"
    );
    ctx.client.answer(json!({ "uc.config": backup })).await?;
    ctx.client.setup_done(20).await?;
    Ok("restored the pairing of the configuration file".into())
}

pub async fn entities(ctx: &mut Ctx) -> Check {
    let list = entity_list(ctx).await?;
    let mp = list
        .iter()
        .filter_map(|e| e["entity_id"].as_str())
        .find(|id| id.starts_with("media_player."))
        .ok_or_else(|| Fail::new("no media player entity"))?;
    mp.trim_start_matches("media_player.")
        .clone_into(&mut ctx.key);
    let mut expected: BTreeSet<String> = [ctx.mp(), ctx.remote(), ctx.voice()].into();
    expected.extend(SELECTS.iter().map(|k| ctx.select(k)));
    expected.extend(SENSORS.iter().map(|k| ctx.sensor(k)));
    let ids: BTreeSet<String> = list
        .iter()
        .filter_map(|e| e["entity_id"].as_str().map(str::to_owned))
        .collect();
    let missing: Vec<_> = expected.difference(&ids).collect();
    let extra: Vec<_> = ids.difference(&expected).collect();
    ensure!(
        missing.is_empty() && extra.is_empty(),
        "missing {missing:?}, unexpected {extra:?}"
    );
    let bad: Vec<_> = ids
        .iter()
        .filter(|id| {
            id.len() > MAX_ENTITY_ID_LEN
                || !id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
        })
        .collect();
    ensure!(bad.is_empty(), "invalid entity ids: {bad:?}");
    let unnamed: Vec<_> = list
        .iter()
        .filter(|e| e["name"]["en"].as_str().is_none_or(str::is_empty))
        .filter_map(|e| e["entity_id"].as_str())
        .collect();
    ensure!(unnamed.is_empty(), "entities without a name: {unnamed:?}");
    Ok(format!("key {}, {} entities", ctx.key, ids.len()))
}

/// Driver log line when the Apple TV refuses the pairing.
const PAIRING_INVALID: &str = "pairing is not valid anymore";

pub async fn states(ctx: &mut Ctx) -> Check {
    let count = subscribe_all(ctx).await?;
    let state = match wait_available(ctx, 30).await {
        Ok(state) => state,
        Err(e) if driver_log(&ctx.driver, ctx.driver.log_start()).contains(PAIRING_INVALID) => {
            return Err(Fail::new(format!(
                "{e}. The driver pairing in {} is not valid anymore: run `remote-sim \
                 pair-driver <address>`",
                ctx.opt.config.display()
            )));
        }
        Err(e) => return Err(e),
    };
    ctx.was_on = state != "OFF";
    ctx.client.listen(2).await?;
    let Some(address) = ctx.opt.address else {
        return Err(Fail::new("no address"));
    };
    let mark = ctx.driver.log_len();
    let oracle = match Oracle::connect(address, &ctx.opt.credentials).await {
        Ok(oracle) => {
            ctx.oracle = Some(oracle);
            // The second connection must not push the driver out.
            ctx.client.listen(3).await?;
            // Now playing comes some time after the connect.
            ctx.played_app = ctx
                .oracle
                .as_ref()
                .and_then(Oracle::mrp)
                .and_then(MrpView::active_app)
                .map(str::to_owned);
            driver_kept(ctx, mark)?;
            ensure!(
                mp_state(ctx) != "UNAVAILABLE",
                "the media player is UNAVAILABLE after the second connection started"
            );
            "values are compared with a second connection".to_owned()
        }
        Err(e) => format!("NO second connection ({e}): values are not compared"),
    };
    Ok(format!(
        "{count} entities, state {}, {oracle}",
        mp_state(ctx)
    ))
}

// ---------------------------------------------------------------- values

/// Compare the driver values with the second connection. Returns the differences, and
/// [`Seen::NotCompared`] if the volume and now playing were left out because its MRP is closed:
/// then only the power, the app list and the selects were compared.
async fn mismatches(ctx: &Ctx) -> Result<(Vec<String>, Seen), Fail> {
    let oracle = oracle(ctx)?;
    let c = &ctx.client;
    let mp = ctx.mp();
    let mut out = Vec::new();

    let awake = oracle.power().await?.is_on();
    let state = c.text(&mp, "state");
    if awake == (state == "OFF") {
        out.push(format!("state {state}, Apple TV awake {awake}"));
    }

    let seen = if let Some(oracle) = compare_oracle(ctx) {
        volume_mismatches(ctx, oracle, &mut out);
        if awake {
            now_playing_mismatches(ctx, oracle, &mut out);
        }
        Seen::Yes
    } else {
        Seen::NotCompared
    };

    let source = c.text(&mp, "source");
    for (entity, attr) in [
        (ctx.sensor("app"), "value"),
        (ctx.select("app"), "current_option"),
    ] {
        let shown = c.text(&entity, attr);
        if shown != source {
            out.push(format!(
                "{entity} {shown:?}, media player source {source:?}"
            ));
        }
    }
    let names: Vec<&str> = oracle.apps.iter().map(|a| a.name.as_str()).collect();
    let list = strings(c.attr(&mp, "source_list").unwrap_or(&Value::Null));
    let missing = names
        .iter()
        .filter(|n| !list.iter().any(|l| l == *n))
        .count();
    if missing > 0 {
        out.push(format!(
            "{missing} apps of the Apple TV not in the source list"
        ));
    }

    for kind in SELECTS {
        let id = ctx.select(kind);
        let current = c.text(&id, "current_option");
        let options = strings(c.attr(&id, "options").unwrap_or(&Value::Null));
        if !current.is_empty() && !options.contains(&current) {
            out.push(format!("{id}: {current:?} is not an option"));
        }
    }
    Ok((out, seen))
}

/// Compare the volume values.
fn volume_mismatches(ctx: &Ctx, oracle: MrpView<'_>, out: &mut Vec<String>) {
    let c = &ctx.client;
    let mp = ctx.mp();
    let Some(volume) = oracle.volume() else {
        return;
    };
    let expected = match volume.available {
        Some(true) => "on",
        Some(false) => "off",
        None => "",
    };
    let sensor = c.text(&ctx.sensor("volume_control"), "value");
    if !expected.is_empty() && sensor != expected {
        out.push(format!("volume_control {sensor}, Apple TV {expected}"));
    }
    // With more outputs, the driver can show the average of them.
    if let Some(level) = volume.level.filter(|_| volume.outputs.len() <= 1) {
        let shown = c.attr(&mp, "volume").and_then(Value::as_f64);
        let level = f64::from(level) * 100.0;
        if shown.is_none_or(|v| (v - level).abs() > 1.0) {
            out.push(format!("volume {shown:?}, Apple TV {level:.0}"));
        }
    }
    // Without the mute flag in known capabilities, the driver does not send `muted`.
    let mute_key = volume
        .capabilities
        .is_some_and(|c| !c.contains(VolumeCapabilities::MUTE));
    if let Some(muted) = volume.muted.filter(|_| !mute_key) {
        let shown = c.attr(&mp, "muted").and_then(Value::as_bool);
        if shown != Some(muted) {
            out.push(format!("muted {shown:?}, Apple TV {muted}"));
        }
    }
}

/// Compare the title and the app that plays. On the Home Screen with nothing playing, the driver
/// clears an old paused item: no media title (see [`media_title`]) or an empty source is then
/// accepted. An empty source is also accepted when the second connection has no title and does
/// not play: ratv may keep the last app on a connection that was open when nothing started to
/// play, and drop it on a new connection.
fn now_playing_mismatches(ctx: &Ctx, oracle: MrpView<'_>, out: &mut Vec<String>) {
    let c = &ctx.client;
    let mp = ctx.mp();
    let home = oracle.oracle().home_screen();
    let np = oracle.now_playing();
    let shown = c.text(&mp, "media_title");
    // Like the driver: an episode shows its own title, not the show name. An empty text is no
    // title.
    fn text(t: Option<&str>) -> Option<&str> {
        t.filter(|t| !t.is_empty())
    }
    let title = text(np.subtitle.as_deref())
        .filter(|_| np.episode.is_some())
        .or_else(|| text(np.title.as_deref()));
    if let Some(title) = title
        && !shown.contains(title)
        && !(home && no_media_title(c, &mp))
    {
        out.push(format!("media_title {shown:?}, Apple TV {title:?}"));
    }
    if let Some(name) = np.app.as_deref().and_then(|b| oracle.oracle().app_name(b)) {
        let source = c.text(&mp, "source");
        let idle = np.state != Some(PlaybackState::Playing)
            && np.title.as_deref().is_none_or(str::is_empty);
        if source != name && !((home || idle) && cleared(c.attr(&mp, "source"))) {
            out.push(format!(
                "source {source:?}, Apple TV {name:?} ({:?})",
                np.state
            ));
        }
    }
}

/// Wait until the driver shows the values of the Apple TV. Returns what [`mismatches`] compared
/// in the read that showed no difference.
async fn verify(ctx: &mut Ctx, secs: u64) -> Result<Seen, Fail> {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        let (diff, seen) = mismatches(ctx).await?;
        if diff.is_empty() {
            return Ok(seen);
        }
        if Instant::now() >= deadline {
            return Err(Fail::new(diff.join("; ")));
        }
        ctx.client.listen(1).await?;
    }
}

pub async fn values(ctx: &mut Ctx) -> Check {
    oracle(ctx)?;
    // Companion and MRP state comes at different times: compare after it settles.
    verify(ctx, 5).await?.note_only();
    let mp = ctx.mp();
    let empty: Vec<&str> = SENSORS
        .iter()
        .filter(|k| ctx.client.text(&ctx.sensor(k), "value").is_empty())
        .copied()
        .collect();
    Ok(format!(
        "state {}, source {:?}, sensors without a value: {empty:?}",
        mp_state(ctx),
        ctx.client.text(&mp, "source")
    ))
}

pub async fn remote_ui(ctx: &mut Ctx) -> Check {
    let list = entity_list(ctx).await?;
    let find = |id: String| list.iter().find(|e| e["entity_id"] == id.as_str()).cloned();
    let remote = find(ctx.remote()).ok_or_else(|| Fail::new("no remote entity"))?;
    let features = strings(&remote["features"]);
    for f in ["send_cmd", "on_off", "toggle"] {
        ensure!(
            features.iter().any(|x| x == f),
            "remote features: {features:?}"
        );
    }
    let simple = strings(&remote["options"]["simple_commands"]);
    let missing: Vec<_> = SIMPLE_COMMANDS
        .iter()
        .filter(|c| !simple.iter().any(|s| s == *c))
        .collect();
    ensure!(
        missing.is_empty(),
        "remote simple commands missing: {missing:?}"
    );
    let pages = remote["options"]["user_interface"]["pages"]
        .as_array()
        .map_or(0, Vec::len);
    ensure!(pages > 0, "no UI pages");
    ensure!(
        remote["options"]["button_mapping"].is_array(),
        "no button mapping"
    );
    let mp = find(ctx.mp()).ok_or_else(|| Fail::new("no media player entity"))?;
    let mp_simple = strings(&mp["options"]["simple_commands"]);
    ensure!(
        SIMPLE_COMMANDS
            .iter()
            .all(|c| mp_simple.iter().any(|s| s == *c)),
        "media player simple commands: {mp_simple:?}"
    );
    Ok(format!("{} simple commands, {pages} pages", simple.len()))
}

// ---------------------------------------------------------------- wake and sleep

pub async fn standby(ctx: &mut Ctx) -> Check {
    ctx.client.send_event("enter_standby").await?;
    ctx.client.listen(3).await?;
    let in_standby = mp_state(ctx);
    ensure!(
        in_standby != "UNAVAILABLE",
        "state in standby: {in_standby}"
    );
    let mark = ctx.driver.log_len();
    ctx.client.clear_events();
    ctx.client.send_event("exit_standby").await?;
    let took = wait_joined(ctx, mark, Instant::now(), 8).await?;
    ctx.client.refresh_states().await?;
    let after = wait_available(ctx, 5).await?;
    not_unavailable(ctx, "the wake")?;
    let mut nothing = "";
    if ctx.oracle.is_some() {
        verify(ctx, 5).await?.note_only();
        // `verify` does not see an old title when the Apple TV has none, and accepts the old
        // title on the Home Screen. The driver clears both after a new connection.
        let oracle = ctx.oracle.as_ref();
        if oracle.is_some_and(Oracle::home_screen) {
            let mp = ctx.mp();
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let left = item_left(ctx, &mp);
                if left.is_empty() {
                    break;
                }
                home_screen_or_skip(ctx)?;
                ensure!(
                    Instant::now() < deadline,
                    "the Apple TV shows the Home Screen and nothing plays, the driver shows {}{}",
                    left.join(", "),
                    no_check_note(ctx, mark)
                );
                ctx.client.listen_ms(200).await?;
            }
            nothing = ", Home Screen and no old item is shown";
        } else if no_old_item(ctx).await? {
            nothing = ", nothing plays and no old item is shown";
        }
    }
    let command = command_in_standby(ctx).await?;
    Ok(format!(
        "full connect {took} ms after exit_standby, state {after}{nothing}; {command}"
    ))
}

/// FAIL if an `entity_change` since [`Client::clear_events`] made the media player
/// `UNAVAILABLE`. `what` names the action for the text.
///
/// [`Client::clear_events`]: crate::ws::Client::clear_events
fn not_unavailable(ctx: &Ctx, what: &str) -> Result<(), Fail> {
    ensure!(
        !ctx.client.was_unavailable(&ctx.mp()),
        "the media player was UNAVAILABLE during {what}"
    );
    Ok(())
}

/// Driver log line when no awake Remote uses the device and the driver closes the connection.
const LINK_DISCONNECT: &str = "not used by an awake Remote, disconnecting";

/// Driver log line when the link finds a standby together with its end: the driver ends only the
/// runs that send and keeps the connection.
const LINK_STANDBY_ENDED: &str = "standby ended before it was seen, ending the runs that send";

/// A command while the Remote sleeps: the driver connects for it. Then the Remote sends
/// `enter_standby` again, and the result tells whether the connection closes in 5 s. This is
/// only reported. The Remote wakes at the end.
async fn command_in_standby(ctx: &mut Ctx) -> Result<String, Fail> {
    remote_sleep(ctx).await?;
    let mark = ctx.driver.log_len();
    press(ctx, "HOME").await?;
    wait_log(ctx, mark, CONNECTED, 15).await?;
    let asleep = ctx.driver.log_len();
    ctx.client.send_event("enter_standby").await?;
    ctx.client.listen(5).await?;
    let log = driver_log(&ctx.driver, asleep);
    let closed = log.has_any(&CLOSED) || log.contains(LINK_DISCONNECT);
    ctx.client.send_event("exit_standby").await?;
    ctx.client.refresh_states().await?;
    wait_available(ctx, 15).await?;
    // Time for a connect after the wake.
    ctx.client.listen(2).await?;
    Ok(format!(
        "HOME in standby connected the driver, after a second enter_standby the connection {} \
         in 5 s",
        if closed { "closed" } else { "stayed open" }
    ))
}

/// A note for a FAIL text when the driver log after `mark` has no Home Screen check at a
/// connect. Empty if it has one.
fn no_check_note(ctx: &Ctx, mark: LogMark) -> &'static str {
    if driver_log(&ctx.driver, mark).contains(NO_PLAYER_CHECK) {
        ""
    } else {
        ", and the driver did not see the Home Screen at the connect"
    }
}

/// True for a cleared attribute: the driver sends "" or null.
fn cleared(v: Option<&Value>) -> bool {
    v.is_none_or(|v| v.is_null() || v.as_str() == Some(""))
}

/// The media title on the driver. Without a media title, the driver shows the app name of the
/// source as the title: then this returns an empty text.
fn media_title(c: &Client, mp: &str) -> String {
    let title = c.text(mp, "media_title");
    if title == c.text(mp, "source") {
        String::new()
    } else {
        title
    }
}

/// True when the driver shows no media title, see [`media_title`].
fn no_media_title(c: &Client, mp: &str) -> bool {
    media_title(c, mp).is_empty()
}

/// Wait up to 5 s until the driver shows no title and no image. Reads the second connection in
/// each pass. Returns true when the driver cleared both, and false when the Apple TV has an item
/// or there is no second connection with MRP. Fails after 5 s.
async fn no_old_item(ctx: &mut Ctx) -> Result<bool, Fail> {
    let mp = ctx.mp();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if compare_oracle(ctx).map(MrpView::has_item) != Some(false) {
            return Ok(false);
        }
        let image = ctx.client.attr(&mp, "media_image_url");
        if no_media_title(&ctx.client, &mp) && cleared(image) {
            return Ok(true);
        }
        ensure!(
            Instant::now() < deadline,
            "the Apple TV has no item, the driver shows title {:?}, image {:?}",
            ctx.client.text(&mp, "media_title"),
            ctx.client.text(&mp, "media_image_url")
        );
        ctx.client.listen_ms(200).await?;
    }
}

/// A new Remote connection gets the states. The driver answers `get_entity_states` at once with
/// the states it has, also while it connects to the Apple TV, and only for subscribed entities.
pub async fn remote_wake(ctx: &mut Ctx) -> Check {
    let start = Instant::now();
    ctx.reconnect().await?;
    // No entity ids: all entities. The later checks need the events.
    ctx.client.request_ok("subscribe_events", json!({})).await?;
    ctx.client.send_event("connect").await?;
    ctx.client.refresh_states().await?;
    let first = mp_state(ctx);
    ensure!(
        !first.is_empty(),
        "no media player state after a new connect"
    );
    let state = wait_available(ctx, 10).await?;
    let took = start.elapsed().as_millis();
    // The new client has seen no event before the wake.
    not_unavailable(ctx, "the wake")?;
    Ok(format!(
        "first state {first}, {state} after {took} ms, subscribed without ids"
    ))
}

/// The waits in ms in [`quick_wake`]: from an `exit_standby` to the next `enter_standby`, and from
/// that `enter_standby` to the next `exit_standby`. On the test device, Companion opens after 30 to
/// 100 ms and MRP joins after 50 to 200 ms. So the waits send the standby before Companion is
/// open, while MRP joins, about when MRP has joined and after the full connect. A wait of 0 after
/// a standby sends the next wake while the old connection still closes.
const QUICK_GAPS_MS: [(u64, u64); 6] = [(0, 0), (15, 0), (40, 0), (80, 10), (200, 0), (500, 500)];

/// Wait in s after the last `enter_standby` of the burst, so the driver has closed its
/// connection before the last `exit_standby`. The driver waits up to 2 s for a running command
/// before it closes.
const QUICK_SETTLE_SECS: u64 = 3;

/// Longest wait in s for the full connect after the last `exit_standby`.
const QUICK_CONNECT_SECS: u64 = 15;

/// Part of the driver log line when both protocols connect at the same time.
const CONNECTED_IN: &str = "] connected in ";

/// Part of the driver log line when Companion connects first and MRP comes next.
const MRP_NEXT: &str = ", MRP next";

/// Parts of the one driver log line of a new connect: both protocols at the same time, or
/// Companion first with MRP next. A protocol that is added later logs `<protocol> connected in`
/// without them.
const CONNECT_LINES: [&str; 2] = [CONNECTED_IN, MRP_NEXT];

/// Checks the driver lines after the last `exit_standby` of [`quick_wake`]: exactly one connect,
/// no line at level WARN or ERROR and no closed connection. A failed or partial connect logs at
/// WARN.
fn after_quick_wake(log: &DriverLog) -> Result<(), String> {
    let connects = log.lines_with(&CONNECT_LINES);
    if connects.len() != 1 {
        return Err(format!(
            "{} connects after the last exit_standby, expected 1: {}",
            connects.len(),
            connects.join(" | ")
        ));
    }
    // One pass, so a line that is both is shown once.
    let bad: Vec<&str> = log
        .entries()
        .filter(|l| matches!(l.level, "WARN" | "ERROR") || has_any(l.message, &CLOSED))
        .map(|l| l.line)
        .collect();
    if bad.is_empty() {
        Ok(())
    } else {
        Err(bad.join(" | "))
    }
}

/// The standby and wake events of [`quick_wake`], up to the last standby and the wait after it.
/// After the wait, the driver log must show that the driver closed the connection after the
/// last `enter_standby`.
async fn standby_burst(ctx: &mut Ctx) -> Result<(), Fail> {
    remote_sleep(ctx).await?;
    let mut last = ctx.driver.log_len();
    for (awake, asleep) in QUICK_GAPS_MS {
        ctx.client.send_event("exit_standby").await?;
        ctx.client.listen_ms(awake).await?;
        last = ctx.driver.log_len();
        ctx.client.send_event("enter_standby").await?;
        ctx.client.listen_ms(asleep).await?;
    }
    ctx.client.listen(QUICK_SETTLE_SECS).await?;
    ensure!(
        driver_log(&ctx.driver, last).contains(LINK_DISCONNECT),
        "no {LINK_DISCONNECT:?} line {QUICK_SETTLE_SECS} s after the last enter_standby"
    );
    Ok(())
}

/// The Remote wakes and goes to standby again with short gaps, so a standby comes while a connect
/// runs and a wake while the old connection closes. After the last wake the driver must connect
/// once, with no driver line at level WARN or ERROR and no closed connection, show the media
/// player as available and agree with the second connection if there is one. If the burst fails,
/// the Remote wakes again.
pub async fn quick_wake(ctx: &mut Ctx) -> Check {
    ctx.client.clear_events();
    if let Err(e) = standby_burst(ctx).await {
        // Wake the Remote again, else the next checks run in standby. The first error counts.
        let mark = ctx.driver.log_len();
        if ctx.client.send_event("exit_standby").await.is_ok() {
            let _ = wait_joined(ctx, mark, Instant::now(), QUICK_CONNECT_SECS).await;
        }
        return Err(e);
    }
    let mark = ctx.driver.log_len();
    ctx.client.send_event("exit_standby").await?;
    let took = wait_joined(ctx, mark, Instant::now(), QUICK_CONNECT_SECS).await?;
    // A second connect or a close can come after the first connect.
    ctx.client.listen(2).await?;
    after_quick_wake(&driver_log(&ctx.driver, mark)).map_err(Fail::new)?;
    ctx.client.refresh_states().await?;
    let state = wait_available(ctx, 5).await?;
    not_unavailable(ctx, "the standby and wake events")?;
    let values = if ctx.oracle.is_some() {
        // The driver has a new connection. After Home, the Apple TV gives a new connection no
        // paused item, and an open one keeps it: compare with a new one.
        reconnect_oracle(ctx).await?;
        match verify(ctx, 5).await? {
            Seen::Yes => ", values agree with the second connection",
            Seen::NotCompared => {
                ", power and apps agree with the second connection, the volume and now playing \
                 are not compared"
            }
        }
    } else {
        ""
    };
    Ok(format!(
        "{} wakes, full connect {took} ms after the last exit_standby, state {state}{values}",
        QUICK_GAPS_MS.len() + 1
    ))
}

/// Time in s that [`suspended`] keeps the driver stopped. Far below the 40 s after which the
/// library closes a WebSocket connection with no data.
const SUSPEND_SECS: u64 = 8;

/// Time in s that a step waits after its last request before [`suspended`] stops the driver.
/// Above the 5 s request timeout of ratv: a request that gets no answer before the stop then
/// fails before the step looks at the log, not as a timeout when the driver runs again.
const SETTLE_BEFORE_SUSPEND_SECS: u64 = 6;

/// Parts of the driver lines of a run that stops, or of a press of it that is not sent.
const RUN_CUT: [&str; 2] = [SEND_STOPPED, NOT_SENT];

/// Parts of the driver lines of a run that fails or that the Apple TV refuses.
const RUN_FAILED: [&str; 2] = [" failed: ", " not run: "];

/// Part of the driver line of a press that is not sent.
const NOT_SENT: &str = " not sent: ";

/// Error text of the driver for a command that the app does not list, before the command name.
const APP_LACKS: &str = "Not supported: The app does not support ";

/// Debug line of the driver when a connect finds the connection open and keeps it.
const CONNECT_KEPT: &str = "connect asked: reading the state again";
/// Driver log text when a connect is asked while connected and a read of the state runs.
const CONNECT_KEPT_READ_RUNS: &str = "connect asked: a read of the state runs";

/// Pause the driver, send `enter_standby`, wait [`SUSPEND_SECS`], send `exit_standby` and run
/// `woken`, then resume the driver, also after an error. Like a Remote that stops the driver
/// in its standby: the standby, the wake and the requests of `woken` wait for the driver
/// together. The driver can still read the standby before the wake, so a pass does not prove that
/// it handles both at once.
async fn suspended<T>(
    ctx: &mut Ctx,
    woken: impl AsyncFnOnce(&mut Ctx) -> Result<T, Fail>,
) -> Result<T, Fail> {
    ensure!(ctx.driver.pause().await, "SIGSTOP of the driver not sent");
    let sent = async {
        ctx.client.send_event("enter_standby").await?;
        ctx.client.listen(SUSPEND_SECS).await?;
        ctx.client.send_event("exit_standby").await?;
        woken(ctx).await
    }
    .await;
    // A driver that stays stopped makes the next checks fail: that error comes first.
    ensure!(ctx.driver.resume().await, "SIGCONT of the driver not sent");
    sent
}

/// Checks the driver lines of a standby and wake that the driver read at once: it must find the
/// standby with its end ([`LINK_STANDBY_ENDED`]), or release the connection when it read the
/// standby before the wake ([`LINK_DISCONNECT`]), and then keep the connection for the wake, with
/// no closed connection, no new connect and no line at level WARN or ERROR. Returns which of the
/// two lines came, for the pass text.
fn after_suspended(log: &DriverLog) -> Result<&'static str, Fail> {
    let seen = if log.contains(LINK_STANDBY_ENDED) {
        "standby found with its end"
    } else if log.contains(LINK_DISCONNECT) {
        "standby read before the wake"
    } else {
        return Err(Fail::new(format!(
            "no {LINK_STANDBY_ENDED:?} and no {LINK_DISCONNECT:?} line after the wake"
        )));
    };
    ensure!(
        log.contains(CONNECT_KEPT) || log.contains(CONNECT_KEPT_READ_RUNS),
        "no {CONNECT_KEPT:?} and no {CONNECT_KEPT_READ_RUNS:?} line after the wake"
    );
    let bad = log.lines_with(&[&CLOSED[..], &CONNECT_LINES[..]].concat());
    ensure!(
        bad.is_empty(),
        "the connection did not stay: {}",
        bad.join(" | ")
    );
    // A failed run, request or connect logs at WARN or ERROR.
    let warned: Vec<&str> = log
        .entries()
        .filter(|l| matches!(l.level, "WARN" | "ERROR"))
        .map(|l| l.line)
        .collect();
    ensure!(
        warned.is_empty(),
        "driver lines at WARN or ERROR: {}",
        warned.join(" | ")
    );
    Ok(seen)
}

/// A `send_cmd` with `repeat` runs when the Remote stops the driver in its standby, and the wake
/// comes with no command, because each new command stops a long run. When the driver finds the
/// standby with its end ([`LINK_STANDBY_ENDED`]), it must log [`SEND_STOPPED`]. The driver must
/// also release the connection and keep it (see [`after_suspended`]). Returns a note.
async fn suspended_run(ctx: &mut Ctx, begin: Instant) -> Result<String, Fail> {
    let remote = ctx.remote();
    let mark = ctx.driver.log_len();
    step_line(begin, "send_cmd CURSOR_RIGHT with repeat 20 is sent");
    ctx.client
        .command_ok(
            "remote",
            &remote,
            "send_cmd",
            json!({ "command": "CURSOR_RIGHT", "repeat": 20, "delay": 1000 }),
        )
        .await?;
    // The stop comes between two presses.
    ctx.client.listen_ms(1500).await?;
    step_line(begin, "the driver is stopped, enter_standby is sent");
    suspended(ctx, async |_: &mut Ctx| Ok(())).await?;
    step_line(begin, "exit_standby is sent, the driver runs again");
    // Time for the stopped line, and for a late close.
    ctx.client.listen(3).await?;
    let log = driver_log(&ctx.driver, mark);
    let seen = after_suspended(&log)?;
    let stopped = log.contains(SEND_STOPPED);
    ensure!(
        stopped || !log.contains(LINK_STANDBY_ENDED),
        "no {SEND_STOPPED:?} line for the run from before the standby ({seen})"
    );
    Ok(format!(
        "{seen}, the run from before the standby {}",
        if stopped {
            "stopped"
        } else {
            "has no stopped line"
        }
    ))
}

/// The Remote stops the driver in its standby and wakes with a button press: the driver reads
/// the standby, the wake and a `send_cmd` with `repeat` at once. The answer must be OK, the run
/// must start and not stop, and the driver must release the connection and keep it (see
/// [`after_suspended`]). Then [`suspended_run`]: a run from before the standby must stop when
/// the driver found the standby with its end. Unix only.
pub async fn suspended_wake(ctx: &mut Ctx) -> Check {
    if !cfg!(unix) {
        return Err(Fail::skip("SIGSTOP needs unix"));
    }
    turn_on(ctx).await?;
    let begin = Instant::now();
    step_line(begin, "send_cmd HOME is sent");
    press(ctx, "HOME").await?;
    ctx.client.listen(SETTLE_BEFORE_SUSPEND_SECS).await?;
    let remote = ctx.remote();
    let mark = ctx.driver.log_len();
    ctx.client.clear_events();
    step_line(begin, "the driver is stopped, enter_standby is sent");
    let id = suspended(ctx, async |ctx: &mut Ctx| {
        step_line(
            begin,
            "exit_standby is sent, send_cmd CURSOR_RIGHT with repeat 5 is sent",
        );
        ctx.client
            .send_command(
                "remote",
                &remote,
                "send_cmd",
                json!({ "command": "CURSOR_RIGHT", "repeat": 5, "delay": 300 }),
            )
            .await
    })
    .await?;
    step_line(begin, "the driver runs again");
    let response = ctx.client.response(id, "entity_command").await?;
    ensure!(
        response["code"] == 200,
        "send_cmd with the wake: code {}, {}",
        response["code"],
        response["msg_data"]
    );
    // A run that never starts has no cut line either.
    planned(ctx, mark, "send_cmd").await?;
    // Time for the run to end, and for a late close.
    ctx.client.listen(3).await?;
    let log = driver_log(&ctx.driver, mark);
    let seen = after_suspended(&log)?;
    let cut = log.lines_with(&RUN_CUT);
    ensure!(
        cut.is_empty(),
        "the run of the wake was cut ({seen}): {}",
        cut.join(" | ")
    );
    let failed = log.lines_with(&RUN_FAILED);
    ensure!(
        failed.is_empty(),
        "the run of the wake failed: {}",
        failed.join(" | ")
    );
    let run = suspended_run(ctx, Instant::now()).await?;
    let state = wait_available(ctx, 5).await?;
    Ok(format!(
        "driver stopped {SUSPEND_SECS} s over the standby, {seen}, connection kept, repeat of \
         the wake ran; second standby with a run: {run}; state {state}"
    ))
}

/// Wait until the second connection reports the power state.
async fn wait_power(ctx: &mut Ctx, awake: bool, secs: u64) -> Result<(), Fail> {
    let Some(oracle) = ctx.oracle.as_ref() else {
        return Ok(());
    };
    let deadline = Instant::now() + Duration::from_secs(secs);
    while oracle.power().await?.is_on() != awake {
        ensure!(
            Instant::now() < deadline,
            "the Apple TV is not {} after {secs} s",
            if awake { "awake" } else { "asleep" }
        );
        sleep(Duration::from_millis(500)).await;
    }
    Ok(())
}

/// Turn the Apple TV on if the driver shows OFF, see [`driver_on`], and wait until the second
/// connection reports it awake.
async fn turn_on(ctx: &mut Ctx) -> Result<(), Fail> {
    if driver_on(ctx).await? {
        wait_power(ctx, true, 10).await?;
    }
    Ok(())
}

/// True if the media player state `state` shows that the Apple TV is on: a text that is not
/// OFF, UNAVAILABLE or UNKNOWN.
fn is_on_state(state: &Value) -> bool {
    state
        .as_str()
        .is_some_and(|s| !matches!(s, "OFF" | "UNAVAILABLE" | "UNKNOWN"))
}

/// Longest wait in seconds for an on state after a command that wakes the Apple TV. The wake
/// can be sent up to 3 more times, the last one 30 s after the first.
const ON_STATE_SECS: u64 = 50;

/// Send `on` if the driver shows OFF and wait until it shows an on state, see [`is_on_state`].
/// Returns true if it sent `on`.
async fn driver_on(ctx: &mut Ctx) -> Result<bool, Fail> {
    if mp_state(ctx) != "OFF" {
        return Ok(false);
    }
    mp_command(ctx, "on", json!({})).await?;
    let mp = ctx.mp();
    ctx.client
        .wait_attr(&mp, "state", ON_STATE_SECS, is_on_state)
        .await?;
    Ok(true)
}

pub async fn power(ctx: &mut Ctx) -> Check {
    if ctx.opt.no_power {
        return Err(Fail::skip("--no-power"));
    }
    let mp = ctx.mp();
    turn_on(ctx).await?;
    let start = Instant::now();
    mp_command(ctx, "off", json!({})).await?;
    ctx.client.wait_text(&mp, "state", 15, "OFF").await?;
    let off = start.elapsed().as_millis();
    wait_power(ctx, false, 10).await?;
    // No wait: tvOS 27 ignores a wake within about 5 s of the sleep command, and ratv must handle
    // that. A command other than power turns the Apple TV on first.
    let start = Instant::now();
    press(ctx, "HOME").await?;
    ctx.client
        .wait_attr(&mp, "state", ON_STATE_SECS, is_on_state)
        .await?;
    let on = start.elapsed().as_millis();
    wait_power(ctx, true, 10).await?;
    mp_command(ctx, "toggle", json!({})).await?;
    ctx.client.wait_text(&mp, "state", 15, "OFF").await?;
    wait_power(ctx, false, 10).await?;
    mp_command(ctx, "toggle", json!({})).await?;
    ctx.client
        .wait_attr(&mp, "state", ON_STATE_SECS, is_on_state)
        .await?;
    wait_power(ctx, true, 10).await?;
    Ok(format!(
        "off after {off} ms, on by HOME after {on} ms, toggle works"
    ))
}

// ---------------------------------------------------------------- commands

/// Driver log line when a running `send_cmd` is stopped: by a new command, or by `stop_send`
/// with press-and-hold.
// Not "not sent: stopped": that is a waiting command, not the running one.
const SEND_STOPPED: &str = "send_cmd stopped";

pub async fn remote_commands(ctx: &mut Ctx) -> Check {
    turn_on(ctx).await?;
    let remote = ctx.remote();
    press(ctx, "HOME").await?;
    for command in ["CURSOR_DOWN", "CURSOR_UP", "CURSOR_RIGHT", "CURSOR_LEFT"] {
        press(ctx, command).await?;
    }
    // Repeat and delay. The answer comes before the run ends.
    let start = Instant::now();
    ctx.client
        .command_ok(
            "remote",
            &remote,
            "send_cmd",
            json!({ "command": "CURSOR_RIGHT", "repeat": 3, "delay": 200 }),
        )
        .await?;
    let repeat = start.elapsed().as_millis();
    ensure!(
        repeat < 400,
        "repeat 3 with delay 200 answered after {repeat} ms"
    );
    // A new command ends a run, so each run gets time to end.
    ctx.client.listen_ms(800).await?;
    // A long run stops at the next command. `stop_send` stops it only with press-and-hold:
    // without it, `stop_send` is not offered.
    let held = press_and_hold(ctx).await?;
    let long = json!({ "command": "CURSOR_LEFT", "repeat": 20, "delay": 500 });
    let mut mark = ctx.driver.log_len();
    ctx.client
        .command_ok("remote", &remote, "send_cmd", long.clone())
        .await?;
    ctx.client.listen_ms(1500).await?;
    let code = command_code(ctx, "remote", &remote, "stop_send", json!({})).await?;
    let stop_send = if held {
        ensure!(code == 200, "stop_send with press-and-hold: code {code}");
        wait_log(ctx, mark, SEND_STOPPED, 3).await?;
        held_key(ctx).await?;
        // A new long run for the stop by a new command.
        mark = ctx.driver.log_len();
        ctx.client
            .command_ok("remote", &remote, "send_cmd", long.clone())
            .await?;
        ctx.client.listen_ms(1500).await?;
        "stop_send stops a run, a held key is planned as one key down and the next command \
         runs after stop_send"
    } else {
        ensure!(code == 501, "stop_send: code {code}");
        "stop_send gives 501"
    };
    press(ctx, "CURSOR_RIGHT").await?;
    wait_log(ctx, mark, SEND_STOPPED, 3).await?;
    ctx.client
        .command_ok(
            "remote",
            &remote,
            "send_cmd_sequence",
            json!({ "sequence": ["CURSOR_LEFT", "CURSOR_LEFT", "CURSOR_LEFT"], "delay": 100 }),
        )
        .await?;
    ctx.client.listen_ms(800).await?;
    // A sequence with repeat: 2 x 2 presses with a wait between each two.
    let mark = ctx.driver.log_len();
    ctx.client
        .command_ok(
            "remote",
            &remote,
            "send_cmd_sequence",
            json!({ "sequence": ["CURSOR_LEFT", "CURSOR_RIGHT"], "repeat": 2, "delay": 100 }),
        )
        .await?;
    let sequence = planned(ctx, mark, "send_cmd_sequence").await?;
    ensure!(
        sequence == (4, 3),
        "send_cmd_sequence with repeat 2: {} presses and {} waits planned, 4 and 3 expected",
        sequence.0,
        sequence.1
    );
    ctx.client.listen_ms(800).await?;
    // The Remote sends repeat 4 for a held button: the driver sends one press.
    let mark = ctx.driver.log_len();
    ctx.client
        .command_ok(
            "remote",
            &remote,
            "send_cmd",
            json!({ "command": "CURSOR_RIGHT", "repeat": 4 }),
        )
        .await?;
    let (presses, _) = planned(ctx, mark, "send_cmd").await?;
    ensure!(
        presses == 1,
        "send_cmd with repeat 4: {presses} presses planned, 1 expected"
    );
    ctx.client.listen_ms(500).await?;
    // Hold: a long press on HOME opens Control Center.
    ctx.client
        .command_ok(
            "remote",
            &remote,
            "send_cmd",
            json!({ "command": "HOME", "hold": 1500 }),
        )
        .await?;
    ctx.client.listen_ms(2000).await?;
    press(ctx, "BACK").await?;
    let code = command_code(
        ctx,
        "remote",
        &remote,
        "send_cmd",
        json!({ "command": "NOT_A_COMMAND" }),
    )
    .await?;
    ensure!(code == 501, "unknown command: code {code}");
    let code = command_code(
        ctx,
        "remote",
        &remote,
        "send_cmd",
        json!({ "command": "PLAY_PAUSE_HOLD" }),
    )
    .await?;
    ensure!(code == 200, "PLAY_PAUSE_HOLD: code {code}");
    ctx.client.listen_ms(1500).await?;
    let toggle = if ctx.opt.no_power {
        "toggle not tested: --no-power"
    } else {
        remote_toggle(ctx).await?;
        "toggle turns off and on"
    };
    press(ctx, "HOME").await?;
    Ok(format!(
        "repeat 3 answered after {repeat} ms, {stop_send}, a new command stops a run, \
         unknown command gives 501, a sequence with repeat 2 and repeat 4 run as planned, \
         PLAY_PAUSE_HOLD gives 200, {toggle}"
    ))
}

/// The driver has press-and-hold on (`UC_PRESS_AND_HOLD`): the remote entity has the feature
/// `press_and_hold`.
async fn press_and_hold(ctx: &mut Ctx) -> Result<bool, Fail> {
    let remote = ctx.remote();
    let list = entity_list(ctx).await?;
    let entity = list.iter().find(|e| e["entity_id"] == remote.as_str());
    let entity = entity.ok_or_else(|| Fail::new("no remote entity"))?;
    Ok(strings(&entity["features"])
        .iter()
        .any(|f| f == "press_and_hold"))
}

/// With press-and-hold: a held key is planned as one key down, and the next command is planned
/// after `stop_send`. No `send_cmd` fails. The key up has no log line, so it is not checked.
async fn held_key(ctx: &mut Ctx) -> Result<(), Fail> {
    let remote = ctx.remote();
    let mark = ctx.driver.log_len();
    // The Remote sends a held button again and again, with less than 500 ms between two.
    for _ in 0..5 {
        ctx.client
            .command_ok(
                "remote",
                &remote,
                "send_cmd",
                json!({ "command": "CURSOR_DOWN", "repeat": 4, "press": true }),
            )
            .await?;
        ctx.client.listen_ms(150).await?;
    }
    ctx.client
        .command_ok("remote", &remote, "stop_send", json!({}))
        .await?;
    // Nothing is held: this `stop_send` is a stop, which is answered OK.
    ctx.client
        .command_ok("remote", &remote, "stop_send", json!({}))
        .await?;
    press(ctx, "CURSOR_UP").await?;
    let tap = format!("] send_cmd{PLAN_START}Press(Up)]");
    wait_log(ctx, mark, &tap, 3).await?;
    let log = driver_log(&ctx.driver, mark);
    let downs = log.lines_with(&["KeyDown(Down)"]).len();
    ensure!(downs == 1, "held CURSOR_DOWN: {downs} key downs planned");
    let failed = log.lines_with(&["send_cmd failed"]);
    ensure!(
        failed.is_empty(),
        "held CURSOR_DOWN: {}",
        failed.join(" | ")
    );
    Ok(())
}

/// Time between two requests of a held button. The Remote sends them with less than 500 ms
/// between two; after 500 ms without one the library ends the hold.
const HOLD_EVERY_MS: u64 = 150;

/// Send `command` as a held button for about `ms`: requests with `press: true`, like the
/// Remote. No `stop_send` follows: the caller ends the hold.
async fn hold_button(ctx: &mut Ctx, command: &str, ms: u64) -> Result<(), Fail> {
    let remote = ctx.remote();
    let end = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < end {
        ctx.client
            .command_ok(
                "remote",
                &remote,
                "send_cmd",
                json!({ "command": command, "repeat": 4, "press": true }),
            )
            .await?;
        ctx.client.listen_ms(HOLD_EVERY_MS).await?;
    }
    Ok(())
}

/// Release the held button, like the Remote: `stop_send`.
async fn release_button(ctx: &mut Ctx) -> Result<(), Fail> {
    let remote = ctx.remote();
    ctx.client
        .command_ok("remote", &remote, "stop_send", json!({}))
        .await
}

/// Skips when the driver runs without press-and-hold.
async fn need_press_and_hold(ctx: &mut Ctx) -> Result<(), Fail> {
    if press_and_hold(ctx).await? {
        Ok(())
    } else {
        Err(Fail::skip(
            "press-and-hold is off: start with UC_PRESS_AND_HOLD=1",
        ))
    }
}

/// Hold `command` for `ms` and release it. The driver must plan one key down of `key` and no
/// run may fail.
async fn hold_key_once(ctx: &mut Ctx, command: &str, key: &str, ms: u64) -> Result<(), Fail> {
    let mark = ctx.driver.log_len();
    hold_button(ctx, command, ms).await?;
    release_button(ctx).await?;
    let down = format!("KeyDown({key})");
    wait_log(ctx, mark, &down, 3).await?;
    // Time for the key up and for a failure line.
    ctx.client.listen_ms(500).await?;
    let log = driver_log(&ctx.driver, mark);
    let downs = log.lines_with(&[&down]).len();
    ensure!(downs == 1, "held {command}: {downs} key downs planned");
    let failed = log.lines_with(&["failed", "not sent"]);
    ensure!(failed.is_empty(), "held {command}: {}", failed.join(" | "));
    Ok(())
}

/// Press-and-hold on the device. Only with `--only hold` and with `UC_PRESS_AND_HOLD=1`.
///
/// - Back, Home, the Play/Pause key and the arrows held: one key down each, no failure.
/// - Home held opens Control Center, Select held opens the context menu: the owner says.
/// - Skip forward held: the position moves more than one skip, and stops at the release.
/// - Fast forward held, then the Remote goes to standby: the library releases the hold, the driver
///   ends the fast forward, and after the wake the rate is normal.
pub async fn hold(ctx: &mut Ctx) -> Check {
    need_press_and_hold(ctx).await?;
    turn_on(ctx).await?;
    let keys = Ask::Action {
        done: "it plays",
        skip: SKIP_CHECK,
    };
    let text = "This check holds skip forward and fast forward. Start an item that can skip, \
                for example a movie in the Apple TV app or a song in the Music app, not live \
                TV, and wait until it plays.";
    match ask(ctx, keys, text).await? {
        Answer::Done => {}
        other => return Err(Fail::skip(other.not_done("not answered"))),
    }
    ctx.client.listen(2).await?;
    // The app to open again for the skip and the fast forward.
    let mp = ctx.mp();
    let app = ctx.client.text(&mp, "source");
    press(ctx, "HOME").await?;
    ctx.client.listen_ms(1000).await?;
    for (command, key) in [
        ("BACK", "Menu"),
        ("PLAY_PAUSE_KEY", "PlayPause"),
        ("CURSOR_UP", "Up"),
        ("CURSOR_DOWN", "Down"),
        ("CURSOR_LEFT", "Left"),
        ("CURSOR_RIGHT", "Right"),
    ] {
        hold_key_once(ctx, command, key, 1200).await?;
        ctx.client.listen_ms(500).await?;
    }
    let mut notes = vec!["one key down for each held key".to_owned()];
    hold_key_once(ctx, "HOME", "Home", 1500).await?;
    let keys = Ask::Question {
        yes: "Control Center is open",
        no: "it is not open",
        skip: SKIP_CHECK,
    };
    notes.push(
        match ask(ctx, keys, "Home was held: is Control Center open?").await? {
            Answer::Yes => "Home held opens Control Center".to_owned(),
            Answer::No => return Err(Fail::new("Home held: no Control Center")),
            _ => "Control Center not checked".to_owned(),
        },
    );
    press(ctx, "BACK").await?;
    press(ctx, "HOME").await?;
    ctx.client.listen_ms(1000).await?;
    hold_key_once(ctx, "CURSOR_ENTER", "Select", 1500).await?;
    let keys = Ask::Question {
        yes: "a context menu opened, or the icon is marked to move",
        no: "neither happened",
        skip: SKIP_CHECK,
    };
    notes.push(
        match ask(
            ctx,
            keys,
            "Select was held on an app icon: did a context menu open, or is the icon marked to move?",
        )
        .await?
        {
            Answer::Yes => "Select held opens the context menu".to_owned(),
            Answer::No => return Err(Fail::new("Select held: no context menu and no move mark")),
            _ => "context menu not checked".to_owned(),
        },
    );
    press(ctx, "BACK").await?;
    ctx.client.listen_ms(500).await?;
    // A skip on the Home Screen does not reach the app.
    if !app.is_empty() {
        mp_command(ctx, "select_source", json!({ "source": app })).await?;
        ctx.client.listen(3).await?;
    }
    notes.push(hold_skip(ctx).await?);
    notes.push(hold_seek_standby(ctx).await?);
    Ok(notes.join(", "))
}

/// Send `command` of the media player as a held button for about `ms`, then release it, like
/// the Remote: requests with `press: true`, then `stop_send` with the command. Each request is
/// logged with its time in ms since `start`.
async fn hold_player(ctx: &mut Ctx, command: &str, ms: u64, start: Instant) -> Result<(), Fail> {
    let mp = ctx.mp();
    let at = || start.elapsed().as_millis();
    let end = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < end {
        crate::say(format_args!(
            "  +{} ms: media player {command}, press",
            at()
        ));
        ctx.client
            .command_ok("media_player", &mp, command, json!({ "press": true }))
            .await?;
        ctx.client.listen_ms(HOLD_EVERY_MS).await?;
    }
    crate::say(format_args!(
        "  +{} ms: media player stop_send {command}",
        at()
    ));
    ctx.client
        .command_ok(
            "media_player",
            &mp,
            "stop_send",
            json!({ "command": command }),
        )
        .await
}

/// Press-and-hold over the media player, on the device. Only with `--only hold_media_player`
/// and with `UC_PRESS_AND_HOLD=1`.
///
/// - Down held: one key down, no failure.
/// - Volume down held: one run, not a run for each request. Volume up is not held, so the hold
///   cannot make the volume louder: the volume stays lower after the run.
/// - Fast forward held while content plays: one run, and after the release the Apple TV does not
///   seek.
pub async fn hold_media_player(ctx: &mut Ctx) -> Check {
    need_press_and_hold(ctx).await?;
    let mp = ctx.mp();
    let list = entity_list(ctx).await?;
    let entity = list.iter().find(|e| e["entity_id"] == mp.as_str());
    let entity = entity.ok_or_else(|| Fail::new("no media player"))?;
    let features = strings(&entity["features"]);
    let feature = features.last().is_some_and(|f| f == "press_and_hold");
    ensure!(
        feature,
        "press_and_hold is not the last media player feature"
    );
    turn_on(ctx).await?;
    press(ctx, "HOME").await?;
    ctx.client.listen_ms(1000).await?;

    let start = Instant::now();
    let mark = ctx.driver.log_len();
    hold_player(ctx, "cursor_down", 1200, start).await?;
    wait_log(ctx, mark, "KeyDown(Down)", 3).await?;
    // Time for the key up and for a failure line.
    ctx.client.listen_ms(500).await?;
    let downs = driver_log(&ctx.driver, mark)
        .lines_with(&["KeyDown(Down)"])
        .len();
    ensure!(downs == 1, "held cursor_down: {downs} key downs planned");

    hold_player_once(ctx, "volume_down", mark, start).await?;

    need_content(ctx, Content::Playing, PlaybackSeen::Driver).await?;
    hold_player_once(ctx, "fast_forward", mark, start).await?;
    ctx.client.listen(2).await?;
    let after = compare_oracle(ctx).and_then(MrpView::playback_state);
    ensure!(
        after != Some(PlaybackState::Seeking),
        "after the release the Apple TV still seeks"
    );
    let log = driver_log(&ctx.driver, mark);
    let failed = log.lines_with(&["failed", "not sent"]);
    ensure!(failed.is_empty(), "held commands: {}", failed.join(" | "));
    Ok(format!(
        "media player holds: one key down for Down, one run each for volume down and fast \
         forward, after the release {after:?}"
    ))
}

/// Hold `command` of the media player for 1.5 s and release it. The driver must plan one run of
/// it after `mark`.
async fn hold_player_once(
    ctx: &mut Ctx,
    command: &str,
    mark: LogMark,
    start: Instant,
) -> Result<(), Fail> {
    let head = format!("] {command}{PLAN_START}");
    hold_player(ctx, command, 1500, start).await?;
    wait_log(ctx, mark, &head, 3).await?;
    ctx.client.listen_ms(500).await?;
    let runs = driver_log(&ctx.driver, mark).lines_with(&[&head]).len();
    ensure!(runs == 1, "held {command}: {runs} runs planned");
    Ok(())
}

/// Hold skip forward for 2 s while content plays. The position must move by more than two
/// skips and stay still (apart from playback) after the release.
async fn hold_skip(ctx: &mut Ctx) -> Result<String, Fail> {
    need_content(ctx, Content::Playing, PlaybackSeen::Driver).await?;
    ctx.client.refresh_states().await?;
    let before = position(ctx).ok_or_else(|| Fail::new("no media_position before the hold"))?;
    let start = Instant::now();
    hold_button(ctx, "SKIP_FORWARD", 2000).await?;
    release_button(ctx).await?;
    ctx.client.listen_ms(1500).await?;
    ctx.client.refresh_states().await?;
    let held = start.elapsed().as_secs_f64();
    let after = position(ctx).ok_or_else(|| Fail::new("no media_position after the hold"))?;
    ctx.client.listen_ms(2000).await?;
    ctx.client.refresh_states().await?;
    let later = position(ctx).ok_or_else(|| Fail::new("no media_position after the wait"))?;
    let moved = after - before - held;
    let drift = later - after;
    let skipped = moved > 15.0;
    ensure!(
        skipped,
        "skip forward held 2 s: position moved {moved:.0} s more than playback"
    );
    let stopped = drift < 5.0;
    ensure!(
        stopped,
        "skip forward released: position moved {drift:.0} s in 2 s"
    );
    Ok(format!(
        "skip forward held 2 s moved {moved:.0} s, it stops at the release"
    ))
}

/// Driver log text when the driver ends a held fast forward.
const END_FAST_FORWARD: &str = "end of fast forward";

/// Hold fast forward while content plays, then send `enter_standby` with no release. The library
/// must end the hold, the driver must send the end of the fast forward, and after the wake the
/// Apple TV must not seek. The playback state shows the seek: some apps keep the rate at 1 while
/// they seek.
async fn hold_seek_standby(ctx: &mut Ctx) -> Result<String, Fail> {
    need_content(ctx, Content::Playing, PlaybackSeen::Driver).await?;
    let mark = ctx.driver.log_len();
    hold_button(ctx, "FAST_FORWARD_BEGIN", 1500).await?;
    let held = compare_oracle(ctx).and_then(MrpView::playback_state);
    ctx.client.send_event("enter_standby").await?;
    // The driver sends the end of a seek hold with its lost ends.
    wait_log(ctx, mark, END_FAST_FORWARD, 3).await?;
    ctx.client.listen(3).await?;
    let wake = ctx.driver.log_len();
    ctx.client.send_event("exit_standby").await?;
    wait_joined(ctx, wake, Instant::now(), 8).await?;
    ctx.client.listen(2).await?;
    let after = compare_oracle(ctx).and_then(MrpView::playback_state);
    ensure!(
        after != Some(PlaybackState::Seeking),
        "after the standby the Apple TV still seeks"
    );
    let log = driver_log(&ctx.driver, mark);
    let failed = log.lines_with(&["failed"]);
    ensure!(
        failed.is_empty(),
        "fast forward hold: {}",
        failed.join(" | ")
    );
    Ok(match (held, after) {
        (Some(held), Some(after)) => {
            format!("fast forward held ({held:?}) ends at the standby ({after:?})")
        }
        _ => "fast forward held ends at the standby (state not known: no MRP)".to_owned(),
    })
}

/// Longest time in ms from `enter_standby` to the stopped line of the run in [`standby_run`].
/// The driver waits up to 2 s for a single command, and a long run must not get this wait. The
/// driver logs no line for a connection that it closes on request, so the stopped line is the
/// mark: the run ends before the close.
const STANDBY_RUN_STOP_MS: u128 = 1500;

/// Start the long run `params` of `command`, send `enter_standby` 1.5 s later and wake the Remote
/// again. The driver must stop the run in [`STANDBY_RUN_STOP_MS`]. Returns the ms to the stopped
/// line.
async fn standby_ends_run(ctx: &mut Ctx, command: &str, params: Value) -> Result<u128, Fail> {
    let remote = ctx.remote();
    let mark = ctx.driver.log_len();
    ctx.client
        .command_ok("remote", &remote, command, params)
        .await?;
    ctx.client.listen_ms(1500).await?;
    let start = Instant::now();
    ctx.client.send_event("enter_standby").await?;
    let stopped = format!("{command} stopped");
    let stop = wait_log_any(ctx, mark, &[stopped.as_str(), "not sent: stopped"], 4).await;
    let took = start.elapsed().as_millis();
    ctx.client.listen(2).await?;
    let wake = ctx.driver.log_len();
    ctx.client.send_event("exit_standby").await?;
    stop?;
    wait_joined(ctx, wake, Instant::now(), 8).await?;
    ctx.client.listen(1).await?;
    ensure!(
        took < STANDBY_RUN_STOP_MS,
        "{command}: run stopped {took} ms after enter_standby"
    );
    Ok(took)
}

/// The Remote goes to standby while a long run of the remote entity is active. Only with
/// `--only standby_run`.
///
/// - `send_cmd` with `hold`: the run stops without the 2 s wait, and the owner says whether the key
///   is stuck on the Apple TV.
/// - `send_cmd` with `repeat` and `send_cmd_sequence`: the run stops without the 2 s wait, so no
///   more presses reach the Apple TV.
pub async fn standby_run(ctx: &mut Ctx) -> Check {
    turn_on(ctx).await?;
    press(ctx, "HOME").await?;
    ctx.client.listen_ms(1000).await?;
    let hold = standby_ends_run(
        ctx,
        "send_cmd",
        json!({ "command": "CURSOR_DOWN", "hold": 8000 }),
    )
    .await?;
    let keys = Ask::Question {
        yes: "the focus stands still",
        no: "the focus moves down on its own",
        skip: SKIP_CHECK,
    };
    let text = "Down was held when the Remote went to standby: does the focus stand still now?";
    let stuck = match ask(ctx, keys, text).await? {
        Answer::Yes => "the key is not stuck",
        Answer::No => return Err(Fail::new("held Down is stuck after the standby")),
        _ => "stuck key not checked",
    };
    press(ctx, "HOME").await?;
    ctx.client.listen_ms(1000).await?;
    let repeat = standby_ends_run(
        ctx,
        "send_cmd",
        json!({ "command": "CURSOR_RIGHT", "repeat": 20, "delay": 500 }),
    )
    .await?;
    let sequence = standby_ends_run(
        ctx,
        "send_cmd_sequence",
        json!({ "sequence": ["CURSOR_LEFT", "CURSOR_RIGHT"], "repeat": 10, "delay": 500 }),
    )
    .await?;
    press(ctx, "HOME").await?;
    Ok(format!(
        "standby stops a hold (after {hold} ms, {stuck}), a repeat ({repeat} ms) and a \
         sequence ({sequence} ms)"
    ))
}

/// Press-and-hold when the connection to the Apple TV is lost while a key is held. Only with
/// `--only hold_lost` and with `UC_PRESS_AND_HOLD=1`. The owner cuts and restores the network of
/// this computer. With another remote, for example the Siri Remote or a UC Remote with its own
/// connection, the owner moves the focus to the top during the cut and after it, and says if a
/// stuck Down moved it down again. If the key is still stuck after the reconnect, the sim sends a
/// key down and a key up of Down over the new connection and asks again.
pub async fn hold_lost(ctx: &mut Ctx) -> Check {
    need_press_and_hold(ctx).await?;
    turn_on(ctx).await?;
    press(ctx, "HOME").await?;
    ctx.client.listen_ms(1000).await?;
    let text = "After Enter the sim holds Down for up to 60 s. When the focus moves down, cut \
                the network of this computer (for example turn off Wi-Fi). Keep the Apple TV on \
                the network: the other remote needs it. Then move the focus to the top with \
                another remote, let go and watch for 5 s: a stuck Down moves it down again.";
    let keys = Ask::Action {
        done: "start the hold",
        skip: SKIP_CHECK,
    };
    match ask(ctx, keys, text).await? {
        Answer::Done => {}
        Answer::NoTerminal => return Err(Fail::skip(NO_TERMINAL)),
        _ => return Err(Fail::skip("not started")),
    }
    let mark = ctx.driver.log_len();
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut tail = LogTail::new(mark);
    let mut closed = false;
    while Instant::now() < deadline {
        hold_button(ctx, "CURSOR_DOWN", 1000).await?;
        if tail.read(&ctx.driver).has_any(&CLOSED) {
            closed = true;
            break;
        }
    }
    release_button(ctx).await?;
    ensure!(closed, "no closed line in 60 s of the hold");
    let downs = driver_log(&ctx.driver, mark)
        .lines_with(&["KeyDown(Down)"])
        .len();
    ensure!(downs == 1, "held CURSOR_DOWN: {downs} key downs planned");
    // Before the question: the network can come back before the answer.
    let back = ctx.driver.log_len();
    let keys = Ask::Action {
        done: "the network is back",
        skip: SKIP_CHECK,
    };
    let text = "The driver saw the cut. Move the focus to the top with another remote, let go \
                and watch for 5 s. Then connect this computer to the network again.";
    match ask(ctx, keys, text).await? {
        Answer::Done => {}
        Answer::NoTerminal => return Err(Fail::skip(NO_TERMINAL)),
        _ => return Err(Fail::skip("network not back")),
    }
    wait_joined(ctx, back, Instant::now(), 120).await?;
    let still = Ask::Question {
        yes: "the focus stays at the top",
        no: "it moves down by itself",
        skip: SKIP_CHECK,
    };
    let text = "The driver is connected again. Move the focus to the top with the other remote, \
                let go and watch for 5 s. Does it stay at the top?";
    match ask(ctx, still, text).await? {
        Answer::Yes => return Ok("a stuck key ends at the reconnect".to_owned()),
        Answer::No => {}
        _ => return Err(Fail::skip("not answered")),
    }
    // Probe: a key down and key up of the same key over the new connection.
    hold_key_once(ctx, "CURSOR_DOWN", "Down", 300).await?;
    let text = "The sim sent a key down and a key up of Down. Move the focus to the top with the \
                other remote, let go and watch for 5 s. Does it stay at the top now?";
    match ask(ctx, still, text).await? {
        Answer::Yes => Err(Fail::new(
            "the key stays down after the reconnect; a key up over the new connection ends it",
        )),
        Answer::No => Err(Fail::new(
            "the key stays down after the reconnect, also after a key up over the new connection",
        )),
        _ => Err(Fail::skip("not answered")),
    }
}

/// The keys that the driver can hold, see `LostKeys` of the driver.
const HOLD_KEYS: [ratv::Key; 8] = [
    ratv::Key::Up,
    ratv::Key::Down,
    ratv::Key::Left,
    ratv::Key::Right,
    ratv::Key::Select,
    ratv::Key::Menu,
    ratv::Key::Home,
    ratv::Key::PlayPause,
];

/// A command while the Apple TV cannot be reached gets an answer in time, the log says why it is
/// not sent, and the driver works again when the network is back. Only with
/// `--only unreachable`: the owner cuts the network of this computer.
pub async fn unreachable(ctx: &mut Ctx) -> Check {
    turn_on(ctx).await?;
    let text = "After Enter, cut the network of this computer (for example turn off Wi-Fi) and \
                keep it off until the sim asks for it. The sim then sends Up to the Apple TV \
                each few seconds.";
    let keys = Ask::Action {
        done: "start",
        skip: SKIP_CHECK,
    };
    match ask(ctx, keys, text).await? {
        Answer::Done => {}
        Answer::NoTerminal => return Err(Fail::skip(NO_TERMINAL)),
        _ => return Err(Fail::skip("not started")),
    }
    let remote = ctx.remote();
    let mark = ctx.driver.log_len();
    let deadline = Instant::now() + Duration::from_secs(90);
    let mut tail = LogTail::new(mark);
    let mut answers = Vec::new();
    let mut closed = false;
    // Each command must get an answer: `command` fails after 15 s without one.
    while Instant::now() < deadline && !closed {
        let (response, took) = ctx
            .client
            .command(
                "remote",
                &remote,
                "send_cmd",
                json!({ "command": "CURSOR_UP" }),
            )
            .await?;
        answers.push(format!("{} in {} ms", response["code"], took.as_millis()));
        closed = tail.read(&ctx.driver).has_any(&CLOSED);
        ctx.client.listen(3).await?;
    }
    ensure!(
        closed,
        "no closed line in 90 s. Answers: {}",
        answers.join(", ")
    );
    // A command for an Apple TV that is not connected is answered OK at once. It waits for the
    // connect in the background and is not sent when that fails. The log says why.
    let dropped = ctx.driver.log_len();
    let (response, took) = ctx
        .client
        .command(
            "remote",
            &remote,
            "send_cmd",
            json!({ "command": "CURSOR_UP" }),
        )
        .await?;
    let after = format!("{} in {} ms", response["code"], took.as_millis());
    let quick = response["code"] == 200 && took <= Duration::from_secs(1);
    ensure!(
        quick,
        "the command after the cut: {after}, expected 200 at once"
    );
    wait_log_any(
        ctx,
        dropped,
        &[
            "] send_cmd not sent",
            "] send_cmd failed",
            "] send_cmd waited too long",
        ],
        20,
    )
    .await?;
    let back = ctx.driver.log_len();
    let keys = Ask::Action {
        done: "the network is back",
        skip: SKIP_CHECK,
    };
    let text = "Connect this computer to the network again.";
    match ask(ctx, keys, text).await? {
        Answer::Done => {}
        Answer::NoTerminal => return Err(Fail::skip(NO_TERMINAL)),
        _ => return Err(Fail::skip("network not back")),
    }
    wait_joined(ctx, back, Instant::now(), 120).await?;
    ctx.client
        .command_ok(
            "remote",
            &remote,
            "send_cmd",
            json!({ "command": "CURSOR_UP" }),
        )
        .await?;
    Ok(format!(
        "before the closed line: {}; after it: {after}, not sent with a log line; works again \
         after the reconnect",
        answers.join(", ")
    ))
}

/// Pauses after each skip that [`hold_pace`] tries, in ms.
const PACE_PAUSES_MS: [u64; 7] = [0, 50, 100, 150, 200, 300, 500];
/// Skips that [`hold_pace`] sends for each pause.
const PACE_SKIPS: u32 = 6;
/// Position in seconds where each run of [`hold_pace`] starts.
const PACE_START: f64 = 30.0;
/// How long [`hold_pace`] watches the position after the last skip.
const PACE_WATCH: Duration = Duration::from_secs(3);
/// Longest wait in [`hold_pace`] until the position shows the seek to [`PACE_START`].
const PACE_SEEK_LIMIT: Duration = Duration::from_secs(5);
/// Time between two reads of the position in [`hold_pace`].
const PACE_SAMPLE: Duration = Duration::from_millis(50);

/// Measure skips that are sent one after the other with a pause, as for a held skip button. The
/// skips go over the second connection, so the driver and its press-and-hold switch play no part.
/// For each pause: the skips that the position shows, the time of the calls, and the time of the
/// last position jump after the last call. There is no pass rule: the note gives the numbers.
/// Only with `--only hold_pace`: it seeks in the video that plays.
pub async fn hold_pace(ctx: &mut Ctx) -> Check {
    need_content(ctx, Content::Video, PlaybackSeen::DriverOrOracle).await?;
    let mrp = oracle_mrp(ctx)?;
    let np = mrp.now_playing();
    let interval = np.skip_interval(true);
    let need = PACE_START + f64::from(PACE_SKIPS) * interval + 20.0;
    if np.known_duration().is_some_and(|d| d < need) {
        return Err(Fail::skip(format!("the video is shorter than {need:.0} s")));
    }
    // As ratv chooses: a seek only when the app lists no skip.
    let way = match mrp.listed(Command::SkipForward) {
        Some(false) => "seek or Companion",
        _ => "skip",
    };
    let mut notes = vec![format!("{way} of {interval:.0} s")];
    for pause in PACE_PAUSES_MS {
        let note = pace_run(ctx, interval, Duration::from_millis(pause)).await?;
        crate::say(format_args!("  hold_pace {pause} ms: {note}"));
        notes.push(format!("{pause} ms: {note}"));
    }
    Ok(notes.join("; "))
}

/// One run of [`hold_pace`] with `pause` after each skip.
async fn pace_run(ctx: &mut Ctx, interval: f64, pause: Duration) -> Result<String, Fail> {
    oracle_mrp(ctx)?.seek(PACE_START).await?;
    // Wait until the second connection shows the seek, then 4 s more: the app ignores skips for
    // about 2 to 3 s after a seek.
    let seek = Instant::now();
    while (oracle_position(ctx)?.0 - PACE_START).abs() > 3.0 {
        if seek.elapsed() > PACE_SEEK_LIMIT {
            return Err(Fail::new(format!(
                "position {:.0} s, {PACE_START:.0} s not shown after the seek",
                oracle_position(ctx)?.0
            )));
        }
        sleep(PACE_SAMPLE).await;
    }
    let seek_ms = seek.elapsed().as_millis();
    sleep(Duration::from_secs(4)).await;
    let (start_pos, rate) = oracle_position(ctx)?;
    let start = Instant::now();
    let mut calls = Vec::with_capacity(PACE_SKIPS as usize);
    for i in 0..PACE_SKIPS {
        if i > 0 {
            sleep(pause).await;
        }
        let call = Instant::now();
        oracle_mrp(ctx)?.skip(interval).await?;
        calls.push(call.elapsed());
    }
    let sent = Instant::now();
    let mut prev = (sent, oracle_position(ctx)?.0);
    let mut last_jump = None;
    while sent.elapsed() < PACE_WATCH {
        sleep(PACE_SAMPLE).await;
        let now = Instant::now();
        let pos = oracle_position(ctx)?.0;
        let jump = pos - prev.1 - (now - prev.0).as_secs_f64() * rate;
        if jump.abs() > interval / 2.0 {
            last_jump = Some(now - sent);
        }
        prev = (now, pos);
    }
    let moved = prev.1 - start_pos - (prev.0 - start).as_secs_f64() * rate;
    let shown = moved / interval;
    let total: Duration = calls.iter().sum();
    let avg = total.as_millis() / u128::from(PACE_SKIPS);
    let max = calls.iter().max().map_or(0, Duration::as_millis);
    let send_ms = (sent - start).as_millis();
    let jump = last_jump.map_or_else(|| "none".to_owned(), |d| format!("{} ms", d.as_millis()));
    Ok(format!(
        "{shown:.1} of {PACE_SKIPS} skips shown ({start_pos:.0} s to {:.0} s, rate {rate:.2}, \
         seek shown after {seek_ms} ms), sent in {send_ms} ms (call avg {avg} ms, max {max} ms), \
         last jump after the last call: {jump}",
        prev.1
    ))
}

/// Probe skips as the first command after a pause from playing. The first MRP skip after such
/// a pause does nothing, and repeated MRP skips move the video without a new position report.
/// For each round: play, pause, the way, then one MRP skip. The rounds: an MRP skip as control,
/// `SKIP_FORWARD` of the driver's media player (it seeks while paused), 3 of them 200 ms apart
/// like a held button, 10 MRP skips 2 s apart followed by one 4 s later, and the driver skip
/// again right after that round. The match also has rounds for a seek, a Companion skip and the
/// Right key, for runs that list them. Each play logs the jump from
/// the last paused position after about 4 s of playback, which shows moves that the report did
/// not show. Each action is logged with its time since the step start, its result and the
/// position, rate and state after 0.5, 1, 2 and 4 s. There is no pass rule: the note gives the
/// numbers. Only with `--only skip_ways`: it pauses and seeks in the video that plays.
pub async fn skip_ways(ctx: &mut Ctx) -> Check {
    need_content(ctx, Content::Video, PlaybackSeen::DriverOrOracle).await?;
    let mrp = oracle_mrp(ctx)?;
    let np = mrp.now_playing();
    let interval = np.skip_interval(true);
    // Starts where the video is: early seeks can land in the promo before the show.
    // Each round plays about 8 s and moves at most about 4 skips; the repeated MRP skips can
    // move 12 skips unseen.
    let need = 5.0 * (10.0 + 4.0 * interval) + 12.0 * interval + 30.0;
    let at = oracle_position(ctx)?.0;
    if np.known_duration().is_some_and(|d| d - at < need) {
        return Err(Fail::skip(format!(
            "less than {need:.0} s left in the video: go back to an earlier point"
        )));
    }
    let way = match mrp.listed(Command::SkipForward) {
        Some(false) => "seek or Companion",
        _ => "skip",
    };
    let mut p = Probe {
        name: "skip_ways",
        start: Instant::now(),
        lines: vec![format!("{way} of {interval:.0} s")],
    };
    // The first two driver rounds run in a clean state, the last one right after the repeated
    // MRP skips.
    for way in [
        "MRP skip",
        "driver skip",
        "3 driver skips 200 ms apart",
        "MRP skips every 2 s",
        "driver skip",
    ] {
        p.note(format!("round: {way}"));
        p.play(ctx).await?;
        p.act(ctx, "pause", ProbeAct::Pause).await?;
        let pos = p.pos(ctx)?.0;
        match way {
            "MRP skip" => p.skip(ctx, way, ProbeAct::Skip(interval)).await?,
            "seek" => p.skip(ctx, way, ProbeAct::Seek(pos + interval)).await?,
            "Companion skip" => {
                p.skip(ctx, way, ProbeAct::CompanionSkip(interval)).await?;
            }
            "Right key" => p.skip(ctx, way, ProbeAct::Right).await?,
            "driver skip" => p.skip(ctx, way, ProbeAct::DriverSkip).await?,
            "3 driver skips 200 ms apart" => {
                let start = Instant::now();
                for i in 0..3 {
                    if i > 0 {
                        sleep(Duration::from_millis(200)).await;
                    }
                    mp_command(ctx, "SKIP_FORWARD", json!({})).await?;
                }
                p.note(format!("{way}: sent in {} ms", start.elapsed().as_millis()));
                sleep(Duration::from_secs(4)).await;
                let (end, rate, state) = p.pos(ctx)?;
                p.note(format!(
                    "  {way}: {pos:.1} s to {end:.1} s rate {rate:.2} {state:?}"
                ));
            }
            _ => {
                for _ in 0..10 {
                    let tick = Instant::now();
                    let before = p.pos(ctx)?.0;
                    let result = oracle_mrp(ctx)?.skip(interval).await;
                    let took = tick.elapsed().as_millis();
                    sleep(Duration::from_millis(1500).saturating_sub(tick.elapsed())).await;
                    let moved = p.pos(ctx)?.0 - before;
                    let result = result.map_or_else(|e| format!(" error {e}"), |()| String::new());
                    p.note(format!("  2 s skip: {took} ms{result}, moved {moved:.1} s"));
                    sleep(Duration::from_secs(2).saturating_sub(tick.elapsed())).await;
                }
                sleep(Duration::from_secs(2)).await;
                p.skip(ctx, "MRP skip 4 s later", ProbeAct::Skip(interval))
                    .await?;
            }
        }
        // A second MRP skip shows whether the first action ended the lock.
        p.skip(ctx, "MRP skip after it", ProbeAct::Skip(interval))
            .await?;
    }
    p.play(ctx).await?;
    Ok(p.lines.join("; "))
}

/// How long after `open_url` the Select key is first sent, then again between tries, in s.
const SELECT_WAIT: u64 = 2;
/// Most Select keys that [`open_url`] sends.
const SELECT_TRIES: u32 = 4;

/// Whether the Companion `open_url` call plays an Apple Music album, and how soon the Select key
/// can start it (ADR 0026). It sends the `--music-url` link over the second connection, then the
/// Select key every [`SELECT_WAIT`] s until a new item plays, at most [`SELECT_TRIES`] times. It
/// logs each change of the playback state, app and title, and each key with its time. A Select
/// before the page shows can press another item on the screen. At the end it asks the owner
/// whether the album plays from track 1, then pauses. There is no pass rule: the note gives the
/// log and the answer. Only with `--only open_url`: it starts music on the Apple TV.
pub async fn open_url(ctx: &mut Ctx) -> Check {
    use ratv::Key;
    let Some(url) = ctx.opt.music_url.clone() else {
        return Err(Fail::skip(
            "no --music-url: give the music.apple.com link of an album",
        ));
    };
    reopen_oracle(ctx).await?;
    turn_on(ctx).await?;
    let mut p = Probe {
        name: "open_url",
        start: Instant::now(),
        lines: Vec::new(),
    };
    let before = UrlView::read(ctx)?;
    p.note(format!("before: {before}"));
    let sent = oracle(ctx)?.open_url(&url).await;
    p.note(format!("open_url: {}", sent_text(&sent)));
    sent?;
    let mut new = false;
    for _ in 0..SELECT_TRIES {
        if url_watch(ctx, &mut p, &before, SELECT_WAIT).await? {
            new = true;
            break;
        }
        let sent = oracle_mrp(ctx)?.press(Key::Select).await;
        p.note(format!("Select key: {}", sent_text(&sent)));
    }
    if !new {
        new = url_watch(ctx, &mut p, &before, 4).await?;
    }
    let album = ask(
        ctx,
        Ask::Question {
            yes: "the album from the link plays from track 1",
            no: "it does not play, or another item or track plays",
            skip: SKIP_CHECK,
        },
        "Does the album from the link play from track 1 now?",
    )
    .await?;
    p.note(format!(
        "album plays from track 1: {album:?}, new item seen: {new}"
    ));
    let sent = oracle_mrp(ctx)?.pause().await;
    p.note(format!("MRP pause: {}", sent_text(&sent)));
    Ok(p.lines.join("; "))
}

/// Whether `play_media` with `am:song:<--song-id>` plays one catalog song through the driver,
/// with no developer token, and whether the screen keeps its app. It sends the command, logs it
/// with its time, watches the second connection for a new item, and asks the owner. Then it
/// pauses over the second connection. It fails when the owner answers No. Only with
/// `--only apple_music_play`: it replaces the queue of the Music app.
pub async fn apple_music_play(ctx: &mut Ctx) -> Check {
    let Some(song) = ctx.opt.song_id else {
        return Err(Fail::skip("no --song-id: give the catalog id of a song"));
    };
    reopen_oracle(ctx).await?;
    turn_on(ctx).await?;
    let mut p = Probe {
        name: "apple_music_play",
        start: Instant::now(),
        lines: Vec::new(),
    };
    let before = UrlView::read(ctx)?;
    p.note(format!("before: {before}"));
    let mp = ctx.mp();
    let media_id = format!("am:song:{song}");
    p.note(format!("play_media {media_id}"));
    let code = command_code(
        ctx,
        "media_player",
        &mp,
        "play_media",
        json!({ "media_id": media_id }),
    )
    .await?;
    p.note(format!("play_media answer: {code}"));
    ensure!(code == 200, "play_media answered {code}");
    let new = url_watch(ctx, &mut p, &before, 8).await?;
    let plays = ask(
        ctx,
        Ask::Question {
            yes: "the song plays and the screen shows the same app as before",
            no: "it does not play, or the screen changed to another app",
            skip: SKIP_CHECK,
        },
        "Does the song play, with the same app on the screen as before?",
    )
    .await?;
    p.note(format!(
        "plays, same screen: {plays:?}, new item seen: {new}"
    ));
    let sent = oracle_mrp(ctx)?.pause().await;
    p.note(format!("MRP pause: {}", sent_text(&sent)));
    if plays == Answer::No {
        return Err(Fail::new(format!(
            "the song did not play with the same app on the screen: {}",
            p.lines.join("; ")
        )));
    }
    Ok(p.lines.join("; "))
}

/// Whether `CAPTIONS_TOGGLE` of the remote entity changes the captions of the video that plays.
/// It reads the caption state of the Companion now playing value on the second connection, sends
/// the command through the driver, and waits up to 5 s for the other state. Then it sends the
/// command again and waits for the first state. It logs each command with its time. Only with
/// `--only captions_toggle`: it changes the captions of the video.
pub async fn captions_toggle(ctx: &mut Ctx) -> Check {
    need_content(ctx, Content::Video, PlaybackSeen::DriverOrOracle).await?;
    let Some(first) = oracle(ctx)?.captions_enabled() else {
        return Err(Fail::skip("the Apple TV reports no caption state"));
    };
    let mut p = Probe {
        name: "captions_toggle",
        start: Instant::now(),
        lines: Vec::new(),
    };
    p.note(format!("before: captions {first}"));
    let changed = captions_send(ctx, &mut p, !first).await?;
    // The connection of the driver gets its own now playing event.
    ctx.client.listen_ms(1000).await?;
    let back = captions_send(ctx, &mut p, first).await?;
    Ok(format!(
        "captions {first} -> {} after {changed} ms, back after {back} ms",
        !first
    ))
}

/// Send `CAPTIONS_TOGGLE` through the driver and wait up to 5 s until the second connection
/// shows the caption state `expected`. Returns the time from the answer to the change, in ms.
async fn captions_send(ctx: &mut Ctx, p: &mut Probe, expected: bool) -> Result<u128, Fail> {
    let remote = ctx.remote();
    let code = command_code(
        ctx,
        "remote",
        &remote,
        "send_cmd",
        json!({ "command": "CAPTIONS_TOGGLE" }),
    )
    .await?;
    p.note(format!("CAPTIONS_TOGGLE: code {code}"));
    ensure!(code == 200, "CAPTIONS_TOGGLE: code {code}");
    let sent = Instant::now();
    loop {
        let now = oracle(ctx)?.captions_enabled();
        if now == Some(expected) {
            let took = sent.elapsed().as_millis();
            p.note(format!("captions {expected} after {took} ms"));
            return Ok(took);
        }
        ensure!(
            sent.elapsed() < Duration::from_secs(5),
            "captions {now:?} 5 s after CAPTIONS_TOGGLE, {expected} expected"
        );
        ctx.client.listen_ms(100).await?;
    }
}

/// What the Companion app details call gives: it walks the app list of the Apple TV over the
/// second connection, logs each call with its time, and saves each image as `<bundle id>.png`
/// in `test-results/app-icons`. Then it notes the bundle ids that only the walk or only the app
/// list of the driver has. It passes when at least one image came. Only with `--only app_icons`.
pub async fn app_icons(ctx: &mut Ctx) -> Check {
    if !oracle(ctx)?.has_companion() {
        return Err(Fail::skip("the second connection has no Companion"));
    }
    let folder = crate::repo_root().join("test-results/app-icons");
    std::fs::create_dir_all(&folder)?;
    let mut p = Probe {
        name: "app_icons",
        start: Instant::now(),
        lines: Vec::new(),
    };
    let (mut apps, mut images, mut bytes) = (0_u32, 0_u32, 0_usize);
    let mut walked = Vec::new();
    let mut index = 0;
    loop {
        let call = Instant::now();
        let details = oracle(ctx)?.app_details(index).await;
        let took = call.elapsed().as_millis();
        let details =
            details.map_err(|e| Fail::new(format!("app_details({index}) after {took} ms: {e}")))?;
        let total = details.total;
        let Some(app) = details.app else {
            p.note(format!(
                "app_details({index}) in {took} ms: no app, total {total}"
            ));
            break;
        };
        apps += 1;
        let len = app.image.as_deref().map_or(0, <[u8]>::len);
        let mut file = "";
        if let Some(image) = &app.image {
            images += 1;
            bytes += len;
            let id = &app.bundle_id;
            let safe = !id.is_empty()
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'));
            if safe {
                std::fs::write(folder.join(format!("{id}.png")), image)?;
            } else {
                file = ", image not saved: bundle id not usable as a file name";
            }
        }
        p.note(format!(
            "app_details({index}) in {took} ms: {} '{}', image {len} bytes, app_type {:?}, \
             genre {:?}, total {total}{file}",
            app.bundle_id, app.name, app.app_type, app.genre
        ));
        walked.push(format!("app:{}", app.bundle_id));
        index += 1;
        if index >= total {
            break;
        }
    }
    let walk = p.start.elapsed().as_millis();
    let listed = media_ids(&browse_media(ctx, "apps", Some((1, 100))).await?);
    let only_walk: Vec<_> = walked.iter().filter(|id| !listed.contains(id)).collect();
    let only_driver: Vec<_> = listed.iter().filter(|id| !walked.contains(id)).collect();
    p.note(format!(
        "only in the walk: {only_walk:?}, only in the app list of the driver: {only_driver:?}"
    ));
    ensure!(images > 0, "{apps} apps, no image, walk took {walk} ms");
    Ok(format!(
        "{apps} apps, {images} images, {bytes} bytes of images, walk took {walk} ms, \
         images in {}",
        folder.display()
    ))
}

/// The app icon of the driver: with an item that has no artwork on the Apple TV, the media
/// player shows an image that the driver serves. It skips when nothing plays, the item has
/// artwork, or the second connection has no MRP. Only with `--only icon_fallback`. It sends nothing
/// to the Apple TV.
pub async fn icon_fallback(ctx: &mut Ctx) -> Check {
    let state = ctx.client.text(&ctx.mp(), "state");
    if !matches!(state.as_str(), "PLAYING" | "PAUSED" | "BUFFERING") {
        return Err(Fail::skip(format!("no item shows (state {state})")));
    }
    if !has_mrp(ctx) {
        return Err(Fail::skip("the second connection has no MRP"));
    }
    if device_has_artwork(ctx) {
        return Err(Fail::skip("the item has artwork on the Apple TV"));
    }
    let url = wait_image(ctx, true).await?;
    ensure!(!url.is_empty(), "no image for the item without artwork");
    ensure!(
        driver_artwork_base(ctx, &url).is_some(),
        "the image is not served by the driver: {url}"
    );
    ensure!(
        icon_shown(ctx),
        "the driver log does not show the app icon as the newest image"
    );
    let note = fetch_artwork(ctx, &url).await?;
    let source = ctx.client.text(&ctx.mp(), "source");
    Ok(format!("app '{source}': {note}"))
}

/// Bundle ids that may be system apps of tvOS. Not checked: an id may not exist on the Apple TV.
const LAUNCH_CANDIDATES: [&str; 10] = [
    "com.apple.TVSettings",
    "com.apple.TVSearch",
    "com.apple.TVAppStore",
    "com.apple.TVPhotos",
    "com.apple.TVHomeSharing",
    "com.apple.Arcade",
    "com.apple.TVWatchList",
    "com.apple.TVMusic",
    "com.apple.podcasts",
    "com.apple.Fitness",
];

/// Whether the Apple TV opens an app that its app list does not have. For each id of
/// [`LAUNCH_CANDIDATES`] and of `--launch-ids` that is not in the app list of the second
/// connection, it sends the launch over the second connection, asks the owner if an app opened,
/// and presses Home. The result names the ids that opened. Only with `--only launch_unlisted`:
/// it opens apps on the Apple TV.
pub async fn launch_unlisted(ctx: &mut Ctx) -> Check {
    reopen_oracle(ctx).await?;
    turn_on(ctx).await?;
    let mut p = Probe {
        name: "launch_unlisted",
        start: Instant::now(),
        lines: Vec::new(),
    };
    let mut ids: Vec<String> = LAUNCH_CANDIDATES.iter().map(|&id| id.to_owned()).collect();
    ids.extend(ctx.opt.launch_ids.iter().cloned());
    let (mut opened, mut not_opened, mut listed) = (Vec::new(), Vec::new(), Vec::new());
    for id in ids {
        if oracle(ctx)?.app_name(&id).is_some() {
            listed.push(id);
            continue;
        }
        let sent = oracle(ctx)?.launch_app(&id).await;
        p.note(format!("launch_app({id}): {}", sent_text(&sent)));
        ctx.client.listen_ms(3000).await?;
        let keys = Ask::Question {
            yes: "an app opened",
            no: "nothing opened",
            skip: SKIP_CHECK,
        };
        let text = format!("Launch of {id} was sent: did an app open on the Apple TV?");
        match ask(ctx, keys, &text).await? {
            Answer::Yes => opened.push(id),
            Answer::No => not_opened.push(id),
            answer => return Err(Fail::skip(answer.not_done("no answer"))),
        }
        let sent = oracle(ctx)?.home().await;
        p.note(format!("Home key: {}", sent_text(&sent)));
        ctx.client.listen_ms(1000).await?;
    }
    Ok(format!(
        "not in the app list and opened: {opened:?}; not opened: {not_opened:?}; in the app \
         list, not sent: {listed:?}"
    ))
}

/// Result text of a command that the second connection sent.
fn sent_text(result: &Result<(), ratv::Error>) -> String {
    result
        .as_ref()
        .map_or_else(|e| format!("error {e}"), |()| "sent".to_owned())
}

/// Playback state, app and title on the second connection.
#[derive(PartialEq)]
struct UrlView {
    state: Option<PlaybackState>,
    app: Option<String>,
    title: Option<String>,
}

impl UrlView {
    fn read(ctx: &Ctx) -> Result<Self, Fail> {
        let mrp = oracle_mrp(ctx)?;
        Ok(Self {
            state: mrp.playback_state(),
            app: mrp.app_text(),
            title: mrp.now_playing().title,
        })
    }

    /// True when it plays, and the title or app differs from `before` or `before` did not play.
    fn plays_new(&self, before: &Self) -> bool {
        self.state == Some(PlaybackState::Playing)
            && (before.state != Some(PlaybackState::Playing)
                || self.title != before.title
                || self.app != before.app)
    }
}

impl std::fmt::Display for UrlView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{:?}, app {}, title {}",
            self.state,
            self.app.as_deref().unwrap_or("none"),
            self.title.as_deref().unwrap_or("none")
        )
    }
}

/// Log each change of the [`UrlView`] every 0.5 s for `seconds`. Returns true as soon as a new
/// item plays, see [`UrlView::plays_new`].
async fn url_watch(
    ctx: &mut Ctx,
    p: &mut Probe,
    before: &UrlView,
    seconds: u64,
) -> Result<bool, Fail> {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    let mut last = UrlView::read(ctx)?;
    p.note(format!("now: {last}"));
    while Instant::now() < deadline {
        ctx.client.listen_ms(500).await?;
        let now = UrlView::read(ctx)?;
        if now != last {
            p.note(format!("now: {now}"));
            last = now;
        }
        if last.plays_new(before) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// An action of [`skip_ways`] on the second connection.
#[derive(Clone, Copy)]
enum ProbeAct {
    Play,
    Pause,
    Skip(f64),
    Seek(f64),
    CompanionSkip(f64),
    Right,
    /// `SKIP_FORWARD` of the media player of the driver.
    DriverSkip,
}

/// The now playing fields of ratv that the driver does not show, and the album artist and the
/// composer, which it shows only for some items without an artist. It reads now playing over the
/// second connection and logs one line per field that is set, with the app and the title of the
/// item, and one line with the fields that are not set. It passes when now playing has an item
/// and skips when nothing plays. Only with `--only now_playing_fields`. It sends nothing to the
/// Apple TV.
pub async fn now_playing_fields(ctx: &mut Ctx) -> Check {
    fn show<T: std::fmt::Debug>(value: &Option<T>) -> Option<String> {
        value.as_ref().map(|v| format!("{v:?}"))
    }
    let mut p = Probe {
        name: "now_playing_fields",
        start: Instant::now(),
        lines: Vec::new(),
    };
    let mrp = oracle_mrp(ctx)?;
    if !mrp.has_item() {
        return Err(Fail::skip("nothing plays: now playing has no item"));
    }
    let np = mrp.now_playing();
    let item = format!(
        "{} '{}'",
        np.app.as_deref().unwrap_or("no app"),
        np.title.as_deref().unwrap_or_default()
    );
    p.note(format!("read now playing: {item}, state {:?}", np.state));
    let fields = [
        ("album_artist", show(&np.album_artist)),
        ("composer", show(&np.composer)),
        ("director", show(&np.director)),
        ("album_year", show(&np.album_year)),
        ("release_date", show(&np.release_date)),
        ("track_number", show(&np.track_number)),
        ("track_count", show(&np.track_count)),
        ("disc_number", show(&np.disc_number)),
        ("disc_count", show(&np.disc_count)),
        ("radio_station", show(&np.radio_station)),
        ("is_advertisement", show(&np.is_advertisement)),
        ("is_explicit", show(&np.is_explicit)),
        ("in_wish_list", show(&np.in_wish_list)),
        ("lyrics_available", show(&np.lyrics_available)),
        ("chapter_count", show(&np.chapter_count)),
        (
            "language_options_available",
            show(&np.language_options_available),
        ),
        ("description", show(&np.description)),
        ("content_identifier", show(&np.content_identifier)),
        ("liked", show(&np.liked)),
        ("disliked", show(&np.disliked)),
        ("rating_range", show(&np.rating_range)),
    ];
    let mut not_set = Vec::new();
    for (name, value) in fields {
        match value {
            Some(value) => p.note(format!("{item}: {name} = {value}")),
            None => not_set.push(name),
        }
    }
    p.note(format!("{item}: not set: {}", not_set.join(", ")));
    Ok(p.lines.join("; "))
}

/// All now playing fields of the channels of a live TV app, to see what tells two programs with
/// the same title apart. It takes commands from the terminal: `u` sends `channel_up` and `d`
/// sends `channel_down` of the media player through the driver, an empty line reads again, `q`
/// ends. After each command it waits 3 s, reads now playing over the second connection and logs
/// it, with the size of the image data in place of the data. It has no pass rule. Only with
/// `--only channel_fields`: it changes the channel.
pub async fn channel_fields(ctx: &mut Ctx) -> Check {
    const KEYS: &str = "u + Enter = channel up, d + Enter = channel down, Enter = read again, \
                        q + Enter = end the check";
    if !terminal() {
        return Err(Fail::skip(NO_TERMINAL));
    }
    let mut p = Probe {
        name: "channel_fields",
        start: Instant::now(),
        lines: Vec::new(),
    };
    loop {
        let mut np = oracle_mrp(ctx)?.now_playing();
        let image = np.artwork_data.take().map(|data| data.len());
        p.note(format!("now playing, image data {image:?} bytes: {np:?}"));
        drop_typed_lines(ctx);
        crate::out(format_args!("\n  >>> {KEYS}"));
        let command = loop {
            let Some(line) = read_line(ctx).await? else {
                return Ok(p.lines.join("; "));
            };
            match line.trim().to_ascii_lowercase().as_str() {
                "u" => break Some("channel_up"),
                "d" => break Some("channel_down"),
                "" => break None,
                "q" => return Ok(p.lines.join("; ")),
                _ => crate::out(format_args!("  Unknown command. {KEYS}")),
            }
        };
        if let Some(command) = command {
            let mp = ctx.mp();
            let code = command_code(ctx, "media_player", &mp, command, json!({})).await?;
            p.note(format!("{command}: code {code}"));
            ctx.client.listen(3).await?;
        }
    }
}

/// The title and the image that the driver shows for a paused item around a sleep of the Apple
/// TV. It pauses the item, sends `off`, lets the Remote sleep and wake, sends `on`, and lets the
/// Remote sleep and wake again. After each step it logs the state, the title and the image of
/// the media player. It fails if the title of the item is shown at the end without an image.
/// Only with `--only wake_image`: it needs an item with an image, for example a song.
pub async fn wake_image(ctx: &mut Ctx) -> Check {
    if ctx.opt.no_power {
        return Err(Fail::skip("--no-power"));
    }
    let mp = ctx.mp();
    let shown = |ctx: &Ctx| {
        (
            ctx.client.text(&mp, "media_title"),
            ctx.client.text(&mp, "media_image_url"),
        )
    };
    let (title, image) = shown(ctx);
    if title.is_empty() || image.is_empty() {
        return Err(Fail::skip(
            "the check needs an item with a title and an image",
        ));
    }
    let mut p = Probe {
        name: "wake_image",
        start: Instant::now(),
        lines: Vec::new(),
    };
    let note = |p: &mut Probe, ctx: &Ctx, step: &str| {
        let (title, image) = shown(ctx);
        p.note(format!(
            "{step}: state {}, title {title:?}, image {image:?}",
            mp_state(ctx)
        ));
    };
    note(&mut p, ctx, "start");
    if mp_state(ctx) == "PLAYING" {
        mp_command(ctx, "PAUSE", json!({})).await?;
        ctx.client.listen(2).await?;
        note(&mut p, ctx, "pause");
    }
    mp_command(ctx, "off", json!({})).await?;
    ctx.client.wait_text(&mp, "state", 15, "OFF").await?;
    ctx.client.listen(5).await?;
    note(&mut p, ctx, "off");
    for step in ["Remote wake while asleep", "on", "Remote wake after on"] {
        if step == "on" {
            mp_command(ctx, "on", json!({})).await?;
            ctx.client
                .wait_attr(&mp, "state", ON_STATE_SECS, is_on_state)
                .await?;
        } else {
            remote_sleep(ctx).await?;
            let mark = ctx.driver.log_len();
            ctx.client.send_event("exit_standby").await?;
            wait_joined(ctx, mark, Instant::now(), 15).await?;
            ctx.client.refresh_states().await?;
        }
        ctx.client.listen(5).await?;
        note(&mut p, ctx, step);
    }
    let (end_title, end_image) = shown(ctx);
    ensure!(
        end_title != title || !end_image.is_empty(),
        "title {title:?} is shown without an image: {}",
        p.lines.join("; ")
    );
    Ok(p.lines.join("; "))
}

/// What `play_pause` of the media player (a media command) and `PLAY_PAUSE_KEY` of the remote
/// entity (a key) do right after a change of the app, and on the Home Screen. For each of the
/// two it opens the app that played at the start and sends `PLAY` if it does not play, opens
/// Music, and sends the command up to 3 times until Music plays. Then it sends `PAUSE` and
/// `HOME`, and the command one more time. After each step it logs the state, the app and the
/// title of the second connection. It has no pass rule. Only with `--only play_pause_ways`: it
/// opens apps and starts playback.
pub async fn play_pause_ways(ctx: &mut Ctx) -> Check {
    let (first, music) = play_pause_apps(ctx)?;
    let mut p = Probe {
        name: "play_pause_ways",
        start: Instant::now(),
        lines: Vec::new(),
    };
    for way in ["play_pause", "PLAY_PAUSE_KEY"] {
        mp_command(ctx, "select_source", json!({ "source": first })).await?;
        ctx.client.listen(5).await?;
        if oracle_mrp(ctx)?.playback_state() != Some(PlaybackState::Playing) {
            mp_command(ctx, "PLAY", json!({})).await?;
            ctx.client.listen(3).await?;
        }
        p.note(format!("{way}: {first} opened: {}", UrlView::read(ctx)?));
        mp_command(ctx, "select_source", json!({ "source": music })).await?;
        ctx.client.listen(4).await?;
        p.note(format!("{way}: {music} opened: {}", UrlView::read(ctx)?));
        let mut presses = 0;
        let mut plays = false;
        while presses < 3 && !plays {
            presses += 1;
            let code = send_play_pause(ctx, way).await?;
            ctx.client.listen(3).await?;
            let view = UrlView::read(ctx)?;
            p.note(format!("{way}: press {presses}, code {code}: {view}"));
            plays = view.state == Some(PlaybackState::Playing)
                && view.app.as_deref().is_some_and(|app| app.contains(&music));
        }
        p.note(format!(
            "{way}: {music} plays: {plays}, after {presses} presses"
        ));
        mp_command(ctx, "PAUSE", json!({})).await?;
        ctx.client.listen(2).await?;
        press(ctx, "HOME").await?;
        ctx.client.listen(3).await?;
        p.note(format!(
            "{way}: paused, Home Screen: {}",
            UrlView::read(ctx)?
        ));
        let code = send_play_pause(ctx, way).await?;
        ctx.client.listen(3).await?;
        p.note(format!(
            "{way}: on the Home Screen, code {code}: {}",
            UrlView::read(ctx)?
        ));
        if oracle_mrp(ctx)?.playback_state() == Some(PlaybackState::Playing) {
            mp_command(ctx, "PAUSE", json!({})).await?;
            ctx.client.listen(2).await?;
        }
    }
    Ok(p.lines.join("; "))
}

/// The app that plays at the start and the app that the play/pause probes open: the app of
/// `--play-pause-app`, or Music. Skips when nothing plays in another app, or when the app is not
/// in the source list.
fn play_pause_apps(ctx: &Ctx) -> Result<(String, String), Fail> {
    let mp = ctx.mp();
    let first = ctx.client.text(&mp, "source");
    let target = ctx.opt.play_pause_app.clone().unwrap_or_else(|| {
        ctx.oracle
            .as_ref()
            .and_then(|o| o.app_name(MUSIC))
            .unwrap_or("Music")
            .to_owned()
    });
    if first.is_empty() || first == target || !has_value(ctx, &mp, "source_list", &target) {
        return Err(Fail::skip(format!(
            "the probe needs an app other than {target} that plays, and {target} in the source \
             list"
        )));
    }
    Ok((first, target))
}

/// What `PLAY_PAUSE_KEY` and `play_pause` do on the Home Screen while nothing plays. It opens
/// the app that played at the start, then the app of [`play_pause_apps`], and sends `HOME`. The
/// second app must be closed in the app switcher before the run: it skips when something plays
/// after that app opened. Then it sends the key 3 times and the media command 3 times, and
/// stops when something plays. After each step it logs the state, the app and the title of the
/// second connection. It has no pass rule. Only with `--only play_pause_home`.
pub async fn play_pause_home(ctx: &mut Ctx) -> Check {
    let (first, target) = play_pause_apps(ctx)?;
    let mut p = Probe {
        name: "play_pause_home",
        start: Instant::now(),
        lines: Vec::new(),
    };
    mp_command(ctx, "select_source", json!({ "source": first })).await?;
    ctx.client.listen(5).await?;
    mp_command(ctx, "select_source", json!({ "source": target })).await?;
    ctx.client.listen(4).await?;
    let view = UrlView::read(ctx)?;
    p.note(format!("{target} opened: {view}"));
    if view.state.is_some() || view.title.is_some() {
        return Err(Fail::skip(format!(
            "something plays after {target} opened: close {target} in the app switcher before \
             the run"
        )));
    }
    press(ctx, "HOME").await?;
    ctx.client.listen(3).await?;
    p.note(format!("Home Screen: {}", UrlView::read(ctx)?));
    'ways: for way in ["PLAY_PAUSE_KEY", "play_pause"] {
        for n in 1..=3 {
            let code = send_play_pause(ctx, way).await?;
            ctx.client.listen(3).await?;
            let view = UrlView::read(ctx)?;
            p.note(format!("{way}: press {n}, code {code}: {view}"));
            if view.state == Some(PlaybackState::Playing) {
                mp_command(ctx, "PAUSE", json!({})).await?;
                ctx.client.listen(2).await?;
                break 'ways;
            }
        }
    }
    Ok(p.lines.join("; "))
}

/// What a new connection sees of a paused item on the Home Screen, and what `play_pause` and
/// `PLAY_PAUSE_KEY` do then. An app must play at the start, for example a third-party app. It
/// sends `PAUSE` and `HOME`, opens a new second connection, and starts the driver again so that
/// the driver has a new connection too. Then it sends the media command and, if nothing plays
/// after it, the key. After each step it logs the state, the app and the title of the second
/// connection, and the state and the title of the media player. It has no pass rule. Only with
/// `--only play_pause_reconnect`.
pub async fn play_pause_reconnect(ctx: &mut Ctx) -> Check {
    let mut p = Probe {
        name: "play_pause_reconnect",
        start: Instant::now(),
        lines: Vec::new(),
    };
    let view = UrlView::read(ctx)?;
    if view.state != Some(PlaybackState::Playing) {
        return Err(Fail::skip("the probe needs an app that plays"));
    }
    p.note(format!("start: {view}"));
    mp_command(ctx, "PAUSE", json!({})).await?;
    ctx.client.listen(2).await?;
    press(ctx, "HOME").await?;
    ctx.client.listen(3).await?;
    p.note(format!(
        "paused, Home Screen, old second connection: {}",
        UrlView::read(ctx)?
    ));
    reconnect_oracle(ctx).await?;
    p.note(format!("new second connection: {}", UrlView::read(ctx)?));
    ctx.driver.stop().await;
    restart(ctx).await?;
    entity_ids(ctx).await?;
    subscribe_all(ctx).await?;
    wait_available(ctx, 30).await?;
    ctx.client.listen(5).await?;
    let mp = ctx.mp();
    p.note(format!(
        "new driver connection: media player {}, title {:?}",
        ctx.client.text(&mp, "state"),
        ctx.client.text(&mp, "media_title")
    ));
    for way in ["play_pause", "PLAY_PAUSE_KEY"] {
        let code = send_play_pause(ctx, way).await?;
        ctx.client.listen(3).await?;
        let view = UrlView::read(ctx)?;
        p.note(format!(
            "{way}: code {code}: {view}; media player {}, title {:?}",
            ctx.client.text(&mp, "state"),
            ctx.client.text(&mp, "media_title")
        ));
        if view.state == Some(PlaybackState::Playing) {
            mp_command(ctx, "PAUSE", json!({})).await?;
            ctx.client.listen(2).await?;
            break;
        }
    }
    Ok(p.lines.join("; "))
}

/// Send `play_pause` of the media player, or the simple command `way` of the remote entity.
/// Returns the response code.
async fn send_play_pause(ctx: &mut Ctx, way: &str) -> Result<u64, Fail> {
    if way == "play_pause" {
        let mp = ctx.mp();
        command_code(ctx, "media_player", &mp, way, json!({})).await
    } else {
        let remote = ctx.remote();
        command_code(
            ctx,
            "remote",
            &remote,
            "send_cmd",
            json!({ "command": way }),
        )
        .await
    }
}

/// What the Mute key does, for example while HDMI-CEC controls the volume. Control first: `mute`
/// and `unmute` of the media player through the driver. Then `mute_toggle` two times through the
/// driver, and `Key::Mute` two times over the second connection. After each command it logs the
/// volume state of the second connection and asks whether the sound plays. Then
/// [`mute_toggle_after_wake`]. It has no pass rule. Only with `--only mute_key`: it can leave the
/// sound off.
pub async fn mute_key(ctx: &mut Ctx) -> Check {
    const KEY: &str = "Key::Mute";
    if !terminal() {
        return Err(Fail::skip(NO_TERMINAL));
    }
    if oracle_mrp(ctx)?.playback_state() != Some(PlaybackState::Playing) {
        return Err(Fail::skip("nothing plays: the probe needs sound"));
    }
    let mut p = Probe {
        name: "mute_key",
        start: Instant::now(),
        lines: Vec::new(),
    };
    p.note(format!("before: {}", volume_text(ctx)));
    let mut answered = true;
    for (command, which) in [
        ("mute", ""),
        ("unmute", ""),
        ("mute_toggle", " First toggle."),
        ("mute_toggle", " Second toggle."),
        (KEY, " First press."),
        (KEY, " Second press."),
    ] {
        let sent = if command == KEY {
            sent_text(&oracle_mrp(ctx)?.press(ratv::Key::Mute).await)
        } else {
            let mp = ctx.mp();
            let code = command_code(ctx, "media_player", &mp, command, json!({})).await?;
            format!("code {code}")
        };
        p.note(format!("{command}: {sent}"));
        ctx.client.listen(2).await?;
        p.note(format!("2 s after {command}: {}", volume_text(ctx)));
        answered = ask_sound(ctx, &mut p, command, which).await?;
        if !answered {
            break;
        }
    }
    if answered {
        mute_toggle_after_wake(ctx, &mut p).await?;
    }
    p.note("if the sound is still off, turn it on with your own remote".to_owned());
    Ok(p.lines.join("; "))
}

/// Ask whether the sound plays after `command` and note the answer: yes, it plays, or no, it
/// is off. `which` names the command when the step sends it more than once. False if it was not
/// answered.
async fn ask_sound(ctx: &mut Ctx, p: &mut Probe, command: &str, which: &str) -> Result<bool, Fail> {
    let (yes, no) = ("the sound plays", "the sound is off");
    let keys = Ask::Question {
        yes,
        no,
        skip: SKIP_CHECK,
    };
    let text = format!("{command} was sent.{which} Does the sound play now?");
    match ask(ctx, keys, &text).await? {
        Answer::Yes => p.note(format!("{command}: {yes}")),
        Answer::No => p.note(format!("{command}: {no}")),
        other => {
            p.note(format!("stopped: {}", other.not_done("not answered")));
            return Ok(false);
        }
    }
    Ok(true)
}

/// Driver log line with the planned calls of `mute_toggle`.
const MUTE_PLANNED: &str = "] mute_toggle -> ";
/// Driver log line with the wait of `mute_toggle` for the volume capabilities.
const MUTE_WAITED: &str = "mute_toggle: waited ";

/// The part of [`mute_key`] for the first `mute_toggle` on a new connection: the driver can plan
/// it before it has read the volume capabilities. It sends `enter_standby`, so the driver closes
/// its connection, then `exit_standby` and `mute_toggle` with no wait for the connect, like a
/// Remote that wakes on its mute button. It logs the calls that the driver planned and how long
/// the driver waited for the volume capabilities, from the driver log, and asks whether the
/// sound plays. Then one more `mute_toggle`, the same way.
async fn mute_toggle_after_wake(ctx: &mut Ctx, p: &mut Probe) -> Result<(), Fail> {
    remote_sleep(ctx).await?;
    p.note("3 s after enter_standby".to_owned());
    let mut mark = ctx.driver.log_len();
    ctx.client.send_event("exit_standby").await?;
    let start = Instant::now();
    p.note("exit_standby sent".to_owned());
    for (i, which) in [
        " First toggle after the wake.",
        " Second toggle after the wake.",
    ]
    .into_iter()
    .enumerate()
    {
        let mp = ctx.mp();
        let code = command_code(ctx, "media_player", &mp, "mute_toggle", json!({})).await?;
        p.note(format!("mute_toggle: code {code}"));
        if i == 0 {
            let took = wait_joined(ctx, mark, start, 15).await?;
            p.note(format!("full connect {took} ms after exit_standby"));
        }
        ctx.client.listen(2).await?;
        let log = driver_log(&ctx.driver, mark);
        let planned: Vec<&str> = log.matches(&[MUTE_PLANNED]).map(|l| l.message).collect();
        let waited: Vec<&str> = log.matches(&[MUTE_WAITED]).map(|l| l.message).collect();
        p.note(format!(
            "2 s after mute_toggle: driver planned {planned:?}, driver waited {waited:?}, {}",
            volume_text(ctx)
        ));
        if !ask_sound(ctx, p, "mute_toggle", which).await? {
            break;
        }
        mark = ctx.driver.log_len();
    }
    Ok(())
}

/// Volume state on the second connection as text.
fn volume_text(ctx: &Ctx) -> String {
    match oracle_mrp(ctx).ok().and_then(MrpView::volume) {
        Some(v) => format!(
            "muted {:?}, level {:?}, available {:?}, capabilities {:?}",
            v.muted, v.level, v.available, v.capabilities
        ),
        None => "no volume state".to_owned(),
    }
}

/// Log of [`skip_ways`], [`open_url`], [`captions_toggle`], [`app_icons`], [`launch_unlisted`],
/// [`now_playing_fields`], [`channel_fields`], [`wake_image`], [`play_pause_ways`],
/// [`play_pause_home`], [`play_pause_reconnect`], [`mute_key`] and [`features`].
struct Probe {
    /// Step name at the start of each printed line.
    name: &'static str,
    start: Instant,
    lines: Vec<String>,
}

impl Probe {
    /// Print `text` with the time since the start and keep it for the note.
    fn note(&mut self, text: String) {
        self.note_at(Instant::now(), text);
    }

    /// [`Self::note`] with the time of `at`, for example the receive time of an event.
    fn note_at(&mut self, at: Instant, text: String) {
        let ms = at.saturating_duration_since(self.start).as_millis();
        let line = format!("{ms} ms {text}");
        crate::say(format_args!("  {} {line}", self.name));
        self.lines.push(line);
    }

    /// Position, rate and playback state on the second connection. The position is NaN and
    /// the rate 1 when the Apple TV reports no position.
    fn pos(&self, ctx: &Ctx) -> Result<(f64, f64, Option<PlaybackState>), Fail> {
        let state = oracle_mrp(ctx)?.playback_state();
        let (pos, rate) = oracle_position(ctx).unwrap_or((f64::NAN, 1.0));
        Ok((pos, rate, state))
    }

    /// Run `action`, log it, then log the position after 0.5, 1, 2 and 4 s. Returns the
    /// positions after 0.5 s and after 4 s.
    async fn act(
        &mut self,
        ctx: &mut Ctx,
        name: &str,
        action: ProbeAct,
    ) -> Result<(f64, f64), Fail> {
        let (pos, rate, state) = self.pos(ctx)?;
        let call = Instant::now();
        let result = if let ProbeAct::DriverSkip = action {
            mp_command(ctx, "SKIP_FORWARD", json!({}))
                .await
                .map_err(|e| e.msg)
        } else {
            let m = oracle_mrp(ctx)?;
            match action {
                ProbeAct::Play => m.play().await,
                ProbeAct::Pause => m.pause().await,
                ProbeAct::Skip(s) => m.skip(s).await,
                ProbeAct::Seek(to) => m.seek(to).await,
                ProbeAct::CompanionSkip(s) => m.companion_skip(s).await,
                ProbeAct::Right => m.press(ratv::Key::Right).await,
                ProbeAct::DriverSkip => unreachable!("sent through the driver above"),
            }
            .map_err(|e| e.to_string())
        };
        let took = call.elapsed().as_millis();
        let result = result.map_or_else(|e| format!("error {e}"), |()| "ok".to_owned());
        self.note(format!(
            "{name}: {result} in {took} ms, before {pos:.1} s rate {rate:.2} {state:?}"
        ));
        let (mut first, mut last) = (pos, pos);
        let mut read = Vec::with_capacity(4);
        for ms in [500, 1000, 2000, 4000] {
            let wait = Duration::from_millis(ms).saturating_sub(call.elapsed());
            sleep(wait).await;
            let (pos, rate, state) = self.pos(ctx)?;
            read.push(format!("{ms} ms {pos:.1} s rate {rate:.2} {state:?}"));
            if ms == 500 {
                first = pos;
            }
            last = pos;
        }
        self.note(format!("  after {name}: {}", read.join(", ")));
        Ok((first, last))
    }

    /// Run the skip `action` and log how far the position moved beyond normal playback in 4 s.
    async fn skip(&mut self, ctx: &mut Ctx, name: &str, action: ProbeAct) -> Result<(), Fail> {
        let (pos, rate, _) = self.pos(ctx)?;
        let start = Instant::now();
        let (_, end) = self.act(ctx, name, action).await?;
        let moved = end - pos - start.elapsed().as_secs_f64() * rate;
        self.note(format!("  {name}: moved {moved:.1} s"));
        Ok(())
    }

    /// Play and log the jump between the last paused position and the position 4 s after the
    /// play, less the 4 s of playback. A jump shows that the video moved while the
    /// position report stayed old.
    async fn play(&mut self, ctx: &mut Ctx) -> Result<(), Fail> {
        let (before, _, state) = self.pos(ctx)?;
        let paused = !matches!(state, Some(PlaybackState::Playing));
        let (_, end) = self.act(ctx, "play", ProbeAct::Play).await?;
        if paused {
            // About 4 s of playback until the last read.
            self.note(format!("  play: jump {:.1} s", end - before - 4.0));
        }
        Ok(())
    }
}

/// Position and rate of the item on the second connection. The rate is 1 when unknown.
fn oracle_position(ctx: &Ctx) -> Result<(f64, f64), Fail> {
    let mrp = oracle_mrp(ctx)?;
    let rate = f64::from(mrp.rate().unwrap_or(1.0));
    let pos = mrp
        .now_playing()
        .position(ratv::mrp::cocoa_time(SystemTime::now()))
        .ok_or_else(|| Fail::new("no position on the second connection"))?;
    Ok((pos, rate))
}

/// Which ends with no begin wake the Apple TV in standby. The driver sends such ends at a
/// connect for keys and seeks that can still be active after a lost connection, and holds the
/// ends that wake it while it sleeps. Expected: only the key ups of Menu and Home wake it. Only
/// with `--only key_up_standby`: it turns the Apple TV off. No person is needed.
pub async fn key_up_standby(ctx: &mut Ctx) -> Check {
    if ctx.opt.no_power {
        return Err(Fail::skip("--no-power"));
    }
    oracle(ctx)?;
    turn_on(ctx).await?;
    let mp = ctx.mp();
    mp_command(ctx, "off", json!({})).await?;
    ctx.client.wait_text(&mp, "state", 15, "OFF").await?;
    wait_power(ctx, false, 10).await?;
    let mut woke = Vec::new();
    let mut seen = Vec::new();
    // Each end goes alone: sleep, send it, watch for 6 s.
    for end in HOLD_KEYS
        .iter()
        .map(|&k| Some(k))
        .chain([None, None])
        .enumerate()
    {
        let (i, key) = end;
        if i > 0 {
            mp_command(ctx, "off", json!({})).await?;
            ctx.client.wait_text(&mp, "state", 15, "OFF").await?;
        }
        wait_power(ctx, false, 10).await?;
        // tvOS ignores input for about 5 s after the sleep command.
        ctx.client.listen(8).await?;
        let o = oracle(ctx)?;
        let name = match key {
            Some(k) => format!("key up of {k:?}"),
            None if i == HOLD_KEYS.len() => "end of fast forward".to_owned(),
            None => "end of rewind".to_owned(),
        };
        let sent = match key {
            Some(k) => o.key_up(k).await,
            None => o.seek_end(i > HOLD_KEYS.len()).await,
        };
        if let Err(e) = sent {
            seen.push(format!("{name}: not sent: {e}"));
            continue;
        }
        let deadline = Instant::now() + Duration::from_secs(6);
        let mut awake = false;
        while Instant::now() < deadline && !awake {
            ctx.client.listen_ms(500).await?;
            awake = oracle(ctx)?.power().await?.is_on();
        }
        seen.push(format!("{name}: {}", if awake { "woke" } else { "asleep" }));
        if awake {
            woke.push(name);
        }
    }
    turn_on(ctx).await?;
    let seen = seen.join("; ");
    let expected = ["key up of Menu", "key up of Home"];
    ensure!(
        woke == expected,
        "ends that woke the Apple TV: {}; expected: {}. All: {seen}",
        woke.join(", "),
        expected.join(", ")
    );
    Ok(format!(
        "only the key ups of Menu and Home woke the Apple TV. All: {seen}"
    ))
}

/// Whether a lone key up of Menu or Home changes anything on an awake Apple TV. The driver can
/// send such a key up at a connect, for a key hold that a new command stopped before the key
/// went down. For each case the tool sets the screen (Music paused, or the Home Screen), sends
/// the key up over the second connection, waits 4 s and asks the owner whether the screen
/// changed. Only with `--only key_up_awake`.
pub async fn key_up_awake(ctx: &mut Ctx) -> Check {
    use ratv::Key;
    if !terminal() {
        return Err(Fail::skip(NO_TERMINAL));
    }
    reopen_oracle(ctx).await?;
    turn_on(ctx).await?;
    let mp = ctx.mp();
    let remote = ctx.remote();
    let mut changed = Vec::new();
    let mut seen = Vec::new();
    for (in_music, key) in [
        (true, Key::Menu),
        (true, Key::Home),
        (false, Key::Menu),
        (false, Key::Home),
    ] {
        let scene = if in_music {
            if let Err(why) = music_plays(ctx, &mp).await? {
                return Err(Fail::skip(why));
            }
            mp_command(ctx, "PAUSE", json!({})).await?;
            "Music paused"
        } else {
            let code = command_code(
                ctx,
                "remote",
                &remote,
                "send_cmd",
                json!({ "command": "HOME" }),
            )
            .await?;
            ensure!(code == 200, "HOME: code {code}");
            "the Home Screen"
        };
        // The screen settles after the app opens or the Home Screen shows.
        ctx.client.listen(3).await?;
        let before = awake_screen(ctx);
        oracle(ctx)?
            .key_up(key)
            .await
            .map_err(|e| Fail::new(format!("key up of {key:?} not sent: {e}")))?;
        ctx.client.listen(4).await?;
        let after = awake_screen(ctx);
        let name = format!("{key:?} in {scene}");
        let text = format!(
            "A lone key up of {key:?} was sent while the Apple TV showed {scene}. Did the screen \
             stay the same?"
        );
        let keys = Ask::Question {
            yes: "the screen stayed the same",
            no: "something changed on the screen",
            skip: SKIP_CHECK,
        };
        match ask(ctx, keys, &text).await? {
            Answer::Yes => seen.push(format!("{name}: no change ({after})")),
            Answer::No => {
                seen.push(format!(
                    "{name}: changed (before: {before}; after: {after})"
                ));
                changed.push(name);
            }
            other => return Err(Fail::skip(other.not_done("not answered"))),
        }
    }
    let seen = seen.join("; ");
    ensure!(
        changed.is_empty(),
        "a lone key up changed the screen: {}. All: {seen}",
        changed.join(", ")
    );
    Ok(format!("no lone key up changed the screen. All: {seen}"))
}

/// What the second connection sees, for [`key_up_awake`].
fn awake_screen(ctx: &Ctx) -> String {
    let home = ctx.oracle.as_ref().is_some_and(Oracle::home_screen);
    format!("{}, Home Screen {home}", oracle_now(ctx))
}

/// Start of the run plan in the driver debug line `[<device>] <command> -> [<calls>]`, after the
/// command name.
const PLAN_START: &str = " -> [";

/// Wait up to 3 s for the run plan of the command `name` in the driver log after `mark`. Returns
/// the number of key presses and of waits in the first plan.
async fn planned(ctx: &mut Ctx, mark: LogMark, name: &str) -> Result<(usize, usize), Fail> {
    let head = format!("] {name}{PLAN_START}");
    wait_log(ctx, mark, &head, 3).await?;
    let log = driver_log(&ctx.driver, mark);
    let lines = log.lines_with(&[head.as_str()]);
    let calls = lines
        .first()
        .and_then(|l| l.split_once(&head))
        .map_or("", |(_, calls)| calls);
    Ok((
        calls.matches("Press(").count(),
        calls.matches("Sleep(").count(),
    ))
}

/// The `toggle` command of the remote entity turns the Apple TV off, and then on again.
async fn remote_toggle(ctx: &mut Ctx) -> Result<(), Fail> {
    let remote = ctx.remote();
    let mp = ctx.mp();
    ctx.client
        .command_ok("remote", &remote, "toggle", json!({}))
        .await?;
    ctx.client.wait_text(&mp, "state", 15, "OFF").await?;
    wait_power(ctx, false, 10).await?;
    ctx.client
        .command_ok("remote", &remote, "toggle", json!({}))
        .await?;
    ctx.client
        .wait_attr(&mp, "state", ON_STATE_SECS, is_on_state)
        .await?;
    wait_power(ctx, true, 10).await
}

pub async fn simple_commands(ctx: &mut Ctx) -> Check {
    turn_on(ctx).await?;
    let mp = ctx.mp();
    let mut failed = Vec::new();
    // Each command with the command that closes what it opened. LIKE and DISLIKE are left
    // out: they change the ratings of the user.
    let pairs: [(&str, Option<&str>); 7] = [
        ("APP_SWITCHER", Some("HOME")),
        ("CONTROL_CENTER", Some("BACK")),
        ("SWIPE_DOWN", None),
        ("SWIPE_UP", None),
        ("SWIPE_RIGHT", None),
        ("SWIPE_LEFT", None),
        ("SCREENSAVER", Some("BACK")),
    ];
    for (command, close) in pairs {
        let code = command_code(ctx, "media_player", &mp, command, json!({})).await?;
        if code != 200 {
            failed.push(format!("{command}: {code}"));
        }
        ctx.client.listen_ms(800).await?;
        if let Some(close) = close {
            press(ctx, close).await?;
            ctx.client.listen_ms(500).await?;
        }
    }
    press(ctx, "HOME").await?;
    ensure!(failed.is_empty(), "{}", failed.join(", "));
    Ok("navigation commands work".into())
}

/// Driver log line when the driver refuses `select_option`.
const SELECT_REFUSED: &str = "select_option not run";

pub async fn app_select(ctx: &mut Ctx) -> Check {
    turn_on(ctx).await?;
    let mp = ctx.mp();
    let select = ctx.select("app");
    let options = strings(ctx.client.attr(&select, "options").unwrap_or(&Value::Null));
    ensure!(!options.is_empty(), "no apps");
    let current = ctx.client.text(&mp, "source");
    // Settings is on every Apple TV and plays nothing.
    let target = ctx
        .oracle
        .as_ref()
        .and_then(|o| o.app_name(SETTINGS))
        .map(str::to_owned)
        .or_else(|| options.iter().find(|o| **o != current).cloned())
        .ok_or_else(|| Fail::new("no other app"))?;
    // From the Home Screen the select must open the app, also when it is the current source.
    press(ctx, "HOME").await?;
    ctx.client.listen_ms(800).await?;
    // The driver clears the source some seconds after HOME. While the target is the source, the
    // select cannot be seen.
    let deadline = Instant::now() + Duration::from_secs(8);
    while ctx.client.text(&mp, "source") == target {
        if Instant::now() >= deadline {
            return Err(Fail::skip(format!(
                "{target} is still the source 8 s after HOME: the select cannot be seen"
            )));
        }
        ctx.client.listen_ms(200).await?;
    }
    let start = Instant::now();
    ctx.client
        .command_ok(
            "select",
            &select,
            "select_option",
            json!({ "option": target }),
        )
        .await?;
    ctx.client.wait_text(&mp, "source", 10, &target).await?;
    let took = start.elapsed().as_millis();
    ctx.client
        .wait_text(&select, "current_option", 2, &target)
        .await?;
    // The app list is device state: the command answers at once and the refusal is logged.
    let mark = ctx.driver.log_len();
    let code = command_code(
        ctx,
        "select",
        &select,
        "select_option",
        json!({ "option": "Not an app" }),
    )
    .await?;
    ensure!(code == 200, "unknown app: code {code}");
    wait_log(ctx, mark, SELECT_REFUSED, 10).await?;
    press(ctx, "HOME").await?;
    Ok(format!(
        "{target} shown after {took} ms, unknown app refused in the log"
    ))
}

/// The driver sends volume_down and shows a lower volume. The check sends only volume_down, so
/// it cannot raise the volume: the volume stays one step lower after the run. volume_up is not
/// tested.
pub async fn volume(ctx: &mut Ctx) -> Check {
    turn_on(ctx).await?;
    let mp = ctx.mp();
    let control = ctx.client.text(&ctx.sensor("volume_control"), "value");
    if control == "off" {
        // Volume keys go to the Apple TV, which drops them without volume control (CEC or a
        // receiver). There is nothing to check.
        return Err(Fail::skip(
            "the driver shows no volume control: its volume_control sensor is off (CEC or a \
             receiver is needed)",
        ));
    }
    // With HDMI CEC the Apple TV has volume control but no level, so volume_down changes no
    // volume that the driver shows.
    let no_level = ctx
        .oracle
        .as_ref()
        .and_then(Oracle::mrp)
        .and_then(MrpView::volume)
        .and_then(|v| v.capabilities)
        .is_some_and(|c| !c.contains(VolumeCapabilities::ABSOLUTE));
    let before = match ctx.client.attr(&mp, "volume").and_then(Value::as_f64) {
        _ if no_level => {
            return Err(Fail::skip(
                "the Apple TV has no volume level (HDMI CEC), so a lower volume cannot be seen",
            ));
        }
        Some(v) => v,
        None => {
            return Err(Fail::new(
                "no volume (with HDMI CEC there is none: run with a second connection to skip)",
            ));
        }
    };
    // No command at volume 0: volume_down would change nothing.
    if before <= 0.0 {
        return Err(Fail::skip(
            "the volume is 0, so volume_down changes nothing: set a volume above 0 before the run",
        ));
    }
    mp_command(ctx, "volume_down", json!({})).await?;
    let lower = ctx
        .client
        .wait_attr(&mp, "volume", 5, |v| v.as_f64().is_some_and(|v| v < before))
        .await;
    let end = match lower {
        Ok(end) => end.as_f64().unwrap_or_default(),
        Err(e) => {
            let now = ctx.client.text(&mp, "volume");
            return Err(Fail::new(format!(
                "no lower volume after volume_down: start value {before}, now {now}: {}",
                e.msg
            )));
        }
    };
    if ctx.oracle.is_some() {
        verify(ctx, 3).await?.note_only();
    }
    Ok(format!(
        "volume {before} -> {end} after one volume_down. The volume stays one step lower: the \
         check sends no volume_up"
    ))
}

// ---------------------------------------------------------------- playback

/// Which side can show that something plays.
#[derive(Clone, Copy)]
enum PlaybackSeen {
    /// Only the driver state counts.
    Driver,
    /// The driver state, or the second connection when there is one with an open MRP
    /// connection. The driver can clear now playing on the Home Screen while the Apple TV still
    /// has an item.
    DriverOrOracle,
}

fn need_playback(ctx: &Ctx, seen: PlaybackSeen) -> Result<(), Fail> {
    let oracle_plays = matches!(seen, PlaybackSeen::DriverOrOracle)
        && compare_oracle(ctx).is_some_and(|o| plays(o.playback_state()));
    if playing(ctx) || oracle_plays {
        Ok(())
    } else {
        Err(Fail::skip(format!(
            "nothing is playing: start {} before the run",
            Content::Movie.text()
        )))
    }
}

/// Wait until the second connection reports the playback state. Compared as media player
/// states, so Paused also accepts Interrupted. Without the second connection or its MRP, also
/// when MRP closes during the wait, it returns [`Seen::NotCompared`] at once.
async fn wait_playback(ctx: &mut Ctx, expected: PlaybackState) -> Result<Seen, Fail> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let Some(oracle) = compare_oracle(ctx) else {
            return Ok(Seen::NotCompared);
        };
        if entity_state(oracle.playback_state()) == entity_state(Some(expected)) {
            return Ok(Seen::Yes);
        }
        ensure!(
            Instant::now() < deadline,
            "the Apple TV is not {expected:?} after 5 s"
        );
        ctx.client.listen_ms(200).await?;
    }
}

/// Wait until the second connection reports the playback rate. Without the second connection
/// or its MRP, also when MRP closes during the wait, it returns [`Seen::NotCompared`] at once.
/// [`WaitError::Timeout`] means that the Apple TV did not show the rate in 5 s.
async fn wait_rate(ctx: &mut Ctx, expected: f32) -> Result<Seen, WaitError> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let Some(oracle) = compare_oracle(ctx) else {
            return Ok(Seen::NotCompared);
        };
        let rate = oracle.rate();
        if rate.is_some_and(|r| same_rate(r, expected)) {
            return Ok(Seen::Yes);
        }
        if Instant::now() >= deadline {
            return Err(WaitError::Timeout(Fail::new(format!(
                "Apple TV rate {rate:?} after 5 s, expected {expected}"
            ))));
        }
        ctx.client.listen_ms(200).await?;
    }
}

/// True if the list attribute `attr` of `entity` has the text `name`.
fn has_value(ctx: &Ctx, entity: &str, attr: &str, name: &str) -> bool {
    ctx.client
        .attr(entity, attr)
        .and_then(Value::as_array)
        .is_some_and(|l| l.iter().any(|v| v.as_str() == Some(name)))
}

/// Driver log line when the Home Screen clears now playing.
const HOME_CLEAR: &str = "Home Screen: clearing now playing";
/// Driver log line when a wake from sleep clears now playing. It ends like a Home Screen clear.
const WAKE_CLEAR: &str = "woke from sleep: clearing now playing";
/// Driver log line of the Home Screen check at a connect without a player.
const NO_PLAYER_CHECK: &str = "no player at the connect";
/// Driver log line when now playing shows again after the Home Screen clear.
const HOME_LEFT: &str = "now playing again after the Home Screen";
/// Driver log line when the connection closes during the Home Screen clear.
const HOME_CLOSED: &str = "Home Screen clear ended: connection closed";

/// True if the last Home Screen or wake clear in the driver log since the driver start was not
/// ended.
fn home_clear_active(ctx: &Ctx) -> bool {
    let log = driver_log(&ctx.driver, ctx.driver.log_start());
    let Some(clear) = log.last_with(&[HOME_CLEAR, WAKE_CLEAR]) else {
        return false;
    };
    let ended = log.last_with(&[HOME_LEFT, HOME_CLOSED]);
    ended.is_none_or(|end| clear > end)
}

/// Open the app that plays, so it is in front and not the Home Screen. Waits until the driver
/// shows the app and the same state as the second connection. Returns a note, or a skip when
/// there is no app, the driver names an app that is not in its source list, the source list is
/// empty, the app stopped playback, the Apple TV stays in BUFFERING, or the driver keeps the
/// Home Screen clear. An app from the Apple TV that is not in a non-empty source list is a FAIL.
/// `standby` is true if the driver state was STANDBY or OFF at the start of the check.
///
/// The Home Screen skip needs STANDBY or OFF at the start and a clear that had not ended before
/// the app was opened and is still active at the time limit. A Home Screen clear after the app
/// was opened is a FAIL, a wake clear after it is a skip.
///
/// When the Apple TV has no item, it skips if the driver shows no title and no image. A title
/// or image on the driver after 3 seconds is a FAIL.
///
/// `app` is the app to open, for example the app that played before HOME. `None` takes the app
/// of now playing. A given app that is not in the source list is a skip.
async fn bring_to_front(ctx: &mut Ctx, standby: bool, app: Option<String>) -> Result<String, Fail> {
    let mp = ctx.mp();
    let app = front_app(ctx, &mp, app)?;
    let title = media_title(&ctx.client, &mp);
    let clear_at_start = standby && home_clear_active(ctx);
    let front_mark = ctx.driver.log_len();
    mp_command(ctx, "select_source", json!({ "source": app })).await?;
    ctx.client.listen(1).await?;
    ctx.client.wait_text(&mp, "source", 10, &app).await?;
    // The steps below use the state after the app was opened.
    wait_front_state(ctx, &app, clear_at_start, front_mark).await?;
    // Some apps close a paused player when opened: the state stays, the item is gone. Only the
    // second connection tells this apart. An empty title on the driver can also be an app that
    // sends no title, or a driver error that this check must find.
    if compare_oracle(ctx).map(MrpView::has_item) == Some(false) {
        wait_item_cleared(ctx, &mp, &app, &title).await?;
    }
    let now = media_title(&ctx.client, &mp);
    Ok(if now == title {
        format!("{app} in front")
    } else if title.is_empty() {
        format!("{app} in front, item {now:?}")
    } else {
        format!("{app} in front, item changed from {title:?} to {now:?}")
    })
}

/// The app for [`bring_to_front`]: `app`, else the app of now playing of the second connection
/// with MRP, else the source of the driver. An app that is not in the source list is a skip, or
/// a FAIL when only the Apple TV names it and the list has entries.
fn front_app(ctx: &Ctx, mp: &str, app: Option<String>) -> Result<String, Fail> {
    let device_app = app.clone().or_else(|| {
        compare_oracle(ctx)
            .and_then(MrpView::playing_app)
            .map(str::to_owned)
    });
    let from_driver = device_app.is_none() || app.is_some();
    let app = device_app.unwrap_or_else(|| ctx.client.text(mp, "source"));
    if app.is_empty() {
        return Err(Fail::skip(if compare_oracle(ctx).is_some() {
            "no app to open: the Apple TV and the driver name no app that plays"
        } else {
            "no app to open: the driver names no app that plays, and the Apple TV was not \
             asked: no second connection with MRP"
        }));
    }
    if has_value(ctx, mp, "source_list", &app) {
        return Ok(app);
    }
    let empty = ctx
        .client
        .attr(mp, "source_list")
        .and_then(Value::as_array)
        .is_none_or(Vec::is_empty);
    if empty || from_driver {
        return Err(Fail::skip(format!(
            "no app to open: {app:?} is not in the source list"
        )));
    }
    Err(Fail::new(format!(
        "{app} plays on the Apple TV but is not in the driver's source list"
    )))
}

/// Waits until the states agree on PLAYING or PAUSED after `app` was opened. Opening the app can
/// restart the item, for example a live channel. A scan rate is set back to 1x once.
async fn wait_front_state(
    ctx: &mut Ctx,
    app: &str,
    clear_at_start: bool,
    front_mark: LogMark,
) -> Result<(), Fail> {
    let total = Duration::from_secs(15);
    let start = Instant::now();
    let deadline = start + total;
    let mut rate_reset = false;
    let hold = |s: &str| Duration::from_secs(if s == "STANDBY" { 5 } else { 1 });
    loop {
        let state = match wait_agree(ctx, start, total, hold, NoOracle::AnyStable).await {
            Ok(state) => state,
            Err(WaitError::Other(e)) => return Err(e),
            Err(WaitError::Timeout(e)) => {
                return Err(front_timeout(ctx, app, clear_at_start, front_mark, &e));
            }
        };
        match state.as_str() {
            "PLAYING" | "PAUSED" => return Ok(()),
            "STANDBY" => return Err(Fail::skip("app stopped playback when opened")),
            // BUFFERING: a scan rate, or the item loads.
            "BUFFERING" => {
                if Instant::now() >= deadline {
                    return Err(Fail::skip(format!(
                        "the driver stays in BUFFERING, Apple TV: {}",
                        device_text(compare_oracle(ctx).map(MrpView::playback_state))
                    )));
                }
                if !rate_reset && scan_rate(ctx) {
                    rate_reset = true;
                    speed_to_normal(ctx).await?;
                }
            }
            _ => return Err(Fail::new(format!("{app} in front: state {state:?}"))),
        }
    }
}

/// Result of [`wait_front_state`] when the states did not agree in time.
fn front_timeout(
    ctx: &Ctx,
    app: &str,
    clear_at_start: bool,
    front_mark: LogMark,
    e: &Fail,
) -> Fail {
    let device = compare_oracle(ctx).map(MrpView::playback_state);
    let shown = mp_state(ctx);
    if shown == "BUFFERING" {
        match device {
            Some(Some(PlaybackState::Seeking)) => {
                return Fail::skip("Apple TV stays in BUFFERING");
            }
            None => {
                return Fail::skip(
                    "the driver stays in BUFFERING, the state of the Apple TV is not known: no \
                     second connection with MRP",
                );
            }
            Some(_) => {}
        }
    }
    // A Home Screen clear stays until an app has new media controls or now playing changes. A
    // wake clear stays until the item changes, plays or seeks.
    let paused = device
        .is_some_and(|d| matches!(d, Some(PlaybackState::Paused | PlaybackState::Interrupted)));
    if shown == "STANDBY" && paused {
        let front_log = driver_log(&ctx.driver, front_mark);
        if front_log.contains(HOME_CLEAR) {
            return Fail::new(format!("Home Screen clear fired with {app} in front"));
        }
        if front_log.contains(WAKE_CLEAR) {
            return Fail::skip(format!(
                "driver keeps the wake clear: driver {shown}, Apple TV {}",
                device_text(device)
            ));
        }
        if clear_at_start && home_clear_active(ctx) {
            return Fail::skip(format!(
                "driver keeps the Home Screen clear: driver {shown}, Apple TV {}",
                device_text(device)
            ));
        }
    }
    Fail::new(format!("{app} in front: {}", e.msg))
}

/// The Apple TV plays at a rate other than 1x, for example while it scans forward.
fn scan_rate(ctx: &Ctx) -> bool {
    compare_oracle(ctx)
        .and_then(MrpView::rate)
        .is_some_and(|r| r > 0.0 && !same_rate(r, 1.0))
}

/// Selects the 1x playback speed, if the driver offers it.
async fn speed_to_normal(ctx: &mut Ctx) -> Result<(), Fail> {
    let speed = ctx.select("playback_speed");
    if has_value(ctx, &speed, "options", "1x") {
        ctx.client
            .command_ok("select", &speed, "select_option", json!({ "option": "1x" }))
            .await?;
    }
    Ok(())
}

/// The Apple TV has no item: the driver must clear the title and the image within 3 seconds.
/// It sends "" for both. A cleared driver is a skip, because the check cannot go on.
async fn wait_item_cleared(ctx: &mut Ctx, mp: &str, app: &str, title: &str) -> Result<(), Fail> {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        // The Apple TV can send the item again: then check it as usual.
        if compare_oracle(ctx).map(MrpView::has_item) != Some(false) {
            return Ok(());
        }
        let no_title = no_media_title(&ctx.client, mp);
        let no_image = cleared(ctx.client.attr(mp, "media_image_url"));
        if no_title && no_image {
            return Err(Fail::skip(if title.is_empty() {
                format!("{app} has no item")
            } else {
                format!("{app} closed the player when opened")
            }));
        }
        if Instant::now() >= deadline {
            if !no_title {
                let shown = ctx.client.text(mp, "media_title");
                return Err(Fail::new(format!(
                    "driver shows {shown:?}, Apple TV has no item"
                )));
            }
            return Err(Fail::new("driver shows an image, Apple TV has no item"));
        }
        ctx.client.listen_ms(200).await?;
    }
}

/// Media player state for a playback state of the Apple TV. Copy of the playback part of
/// `state` in `src/entities/media_player.rs` of the driver.
fn entity_state(state: Option<PlaybackState>) -> &'static str {
    match state {
        Some(PlaybackState::Playing) => "PLAYING",
        Some(PlaybackState::Paused | PlaybackState::Interrupted) => "PAUSED",
        Some(PlaybackState::Seeking) => "BUFFERING",
        _ => "STANDBY",
    }
}

/// Text for the state of the second connection: `None` when there is no second connection or
/// it has no open MRP connection.
fn device_text(device: Option<Option<PlaybackState>>) -> String {
    match device {
        None => "not known: no second connection with MRP".into(),
        Some(None) => "oracle reports nothing".into(),
        Some(Some(state)) => format!("{state:?}"),
    }
}

/// What `wait_agree` accepts without the second connection or without its MRP connection.
#[derive(Clone, Copy)]
enum NoOracle {
    /// Any driver state that does not change.
    AnyStable,
    /// Only PLAYING.
    Playing,
}

/// Error of `wait_agree` and `wait_rate`. A caller that makes a skip from it must match on
/// `Timeout` or call [`WaitError::skip_timeout`]. A caller that fails in both cases calls
/// [`WaitError::fail`] or [`WaitError::prefixed`].
enum WaitError {
    /// The expected value did not show in time.
    Timeout(Fail),
    /// Another error, for example the connection closed.
    Other(Fail),
}

impl From<Fail> for WaitError {
    fn from(e: Fail) -> Self {
        Self::Other(e)
    }
}

impl WaitError {
    /// The error of a check that fails in both cases. Text and skip flag stay.
    fn fail(self) -> Fail {
        let (Self::Timeout(e) | Self::Other(e)) = self;
        e
    }

    /// The error with `prefix` before the message.
    fn prefixed(self, prefix: &str) -> Fail {
        let (Self::Timeout(e) | Self::Other(e)) = self;
        Fail {
            msg: format!("{prefix}: {}", e.msg),
            skip: e.skip,
        }
    }

    /// A skip with `text(message)` for a timeout. Another error is returned as it is.
    fn skip_timeout(self, text: impl FnOnce(&str) -> String) -> Fail {
        match self {
            Self::Timeout(e) => Fail::skip(text(&e.msg)),
            Self::Other(e) => e,
        }
    }
}

/// Wait until the driver shows the playback state of the second connection for `hold(state)`.
/// Returns the state. Times out `total` after `start`.
async fn wait_agree(
    ctx: &mut Ctx,
    start: Instant,
    total: Duration,
    hold: impl Fn(&str) -> Duration,
    no_oracle: NoOracle,
) -> Result<String, WaitError> {
    let deadline = start + total;
    let mut agreed: Option<(String, Instant)> = None;
    loop {
        let shown = mp_state(ctx);
        let device = compare_oracle(ctx).map(MrpView::playback_state);
        let expected = match device {
            Some(d) => entity_state(d),
            None => match no_oracle {
                NoOracle::AnyStable => shown.as_str(),
                NoOracle::Playing => "PLAYING",
            },
        };
        if shown == expected {
            if agreed.as_ref().is_none_or(|(s, _)| *s != shown) {
                agreed = Some((shown.clone(), Instant::now()));
            }
            if agreed
                .as_ref()
                .is_some_and(|(_, t)| t.elapsed() >= hold(&shown))
            {
                return Ok(shown);
            }
        } else {
            agreed = None;
        }
        if Instant::now() >= deadline {
            return Err(WaitError::Timeout(Fail::new(format!(
                "driver state {shown}, expected {expected} ({}): not the same long enough in {} s",
                device_text(device),
                total.as_secs()
            ))));
        }
        ctx.client.listen_ms(200).await?;
    }
}

fn position(ctx: &Ctx) -> Option<f64> {
    ctx.client
        .attr(&ctx.mp(), "media_position")
        .and_then(Value::as_f64)
}

/// Wait after a play state change before the next PLAY, PAUSE or play_pause. The Apple TV can
/// ignore such a command right after a change.
const TOGGLE_SETTLE_MS: u64 = 700;

/// Attribute with the time of `media_position`.
const POSITION_UPDATED_AT: &str = "media_position_updated_at";

/// Longest wait in s for the new title after `next`.
const NEXT_ITEM_SECS: u64 = 15;

/// `next` two times. Each `entity_change` with a new title must have `media_position` and a new
/// `media_position_updated_at`, also when the position is the same as before, for example 0.
pub async fn item_position(ctx: &mut Ctx) -> Check {
    // A power toggle right before pauses the item, and the driver clears it at the wake. Start it
    // again, as a person would.
    if !playing(ctx)
        && compare_oracle(ctx).is_some_and(|o| o.playback_state() == Some(PlaybackState::Paused))
    {
        mp_command(ctx, "play_pause", json!({})).await?;
    }
    need_content(ctx, Content::Playing, PlaybackSeen::Driver).await?;
    need_next(ctx).await?;
    let mp = ctx.mp();
    ctx.client.watch(&mp);
    let mut notes = Vec::with_capacity(2);
    let mut result = Ok(());
    for _ in 0..2 {
        match next_item_position(ctx, &mp).await {
            Ok(note) => notes.push(note),
            Err(e) => {
                result = Err(e);
                break;
            }
        }
    }
    ctx.client.unwatch();
    result?;
    Ok(notes.join(", "))
}

/// Skips if the app that plays does not list the next track command, after the owner was asked
/// to start content with a next item. Goes on if it is not known: no command list or no second
/// connection with MRP.
async fn need_next(ctx: &mut Ctx) -> Result<(), Fail> {
    let listed =
        |ctx: &Ctx| compare_oracle(ctx).and_then(|o| o.listed(ratv::mrp::Command::NextTrack));
    if listed(ctx) != Some(false) {
        return Ok(());
    }
    ask_next_content(ctx).await?;
    if listed(ctx) == Some(false) {
        return Err(Fail::skip("the app that plays has no next item"));
    }
    driver_plays(ctx, PlaybackSeen::Driver).await
}

/// Ask the owner for music with a next item. The text says what plays now and why the check
/// needs it.
async fn ask_next_content(ctx: &mut Ctx) -> Result<(), Fail> {
    let now = match compare_oracle(ctx).and_then(MrpView::now_text) {
        Some(now) => format!("Now playing: {now}. It has no next item."),
        None => "Nothing plays.".to_owned(),
    };
    let text = format!(
        "{now} This check sends `next` and needs a next item. Start music with more than one \
         song, for example an album in the Music app, and wait until it plays."
    );
    let keys = Ask::Action {
        done: "it plays",
        skip: SKIP_CHECK,
    };
    let answer = ask(ctx, keys, &text).await?;
    if answer != Answer::Done {
        return Err(Fail::skip(format!(
            "{}: no content with a next item",
            answer.not_done("not started (no input)")
        )));
    }
    // Time for now playing of the new item.
    ctx.client.listen(3).await?;
    reopen_mrp(ctx).await;
    Ok(())
}

/// Send `next` and check the `entity_change` with the new title. Needs [`Client::watch`] of
/// `mp`. Returns a note.
///
/// [`Client::watch`]: crate::ws::Client::watch
async fn next_item_position(ctx: &mut Ctx, mp: &str) -> Result<String, Fail> {
    let title = ctx.client.text(mp, "media_title");
    // The app name is the title without a media title.
    let app = ctx.client.text(mp, "source");
    let stamp = ctx.client.text(mp, POSITION_UPDATED_AT);
    let before = position(ctx);
    mp_command(ctx, "next", json!({})).await?;
    let new_title = |attrs: &serde_json::Map<String, Value>| {
        attrs
            .get("media_title")
            .and_then(Value::as_str)
            .is_some_and(|t| !t.is_empty() && t != title && t != app)
    };
    let Some(attrs) = ctx.client.wait_change(NEXT_ITEM_SECS, new_title).await? else {
        return Err(Fail::skip(format!(
            "no new title {NEXT_ITEM_SECS} s after next, title {title:?}: the app may have no \
             next item"
        )));
    };
    let shown = attrs["media_title"].as_str().unwrap_or_default();
    let at = attrs.get("media_position").and_then(Value::as_f64);
    let Some(at) = at else {
        return Err(Fail::new(format!(
            "the entity_change with the new title {shown:?} has no media_position: {attrs:?}"
        )));
    };
    let new_stamp = attrs.get(POSITION_UPDATED_AT).and_then(Value::as_str);
    ensure!(
        new_stamp.is_some_and(|s| s != stamp),
        "the entity_change with the new title {shown:?} has {POSITION_UPDATED_AT} {new_stamp:?}, \
         before next {stamp:?}"
    );
    let same = if before == Some(at) {
        ", same position as before"
    } else {
        ""
    };
    Ok(format!("{shown:?} at {at} s with a new time{same}"))
}

pub async fn playback(ctx: &mut Ctx) -> Check {
    need_content(ctx, Content::Movie, PlaybackSeen::DriverOrOracle).await?;
    let standby = matches!(mp_state(ctx).as_str(), "STANDBY" | "OFF");
    let mut notes = vec![bring_to_front(ctx, standby, None).await?];
    let mp = ctx.mp();
    mp_command(ctx, "PAUSE", json!({})).await?;
    ctx.client.wait_text(&mp, "state", 5, "PAUSED").await?;
    wait_playback(ctx, PlaybackState::Paused).await?.note_only();
    ctx.client.listen_ms(TOGGLE_SETTLE_MS).await?;
    mp_command(ctx, "PLAY", json!({})).await?;
    ctx.client.wait_text(&mp, "state", 5, "PLAYING").await?;
    wait_playback(ctx, PlaybackState::Playing)
        .await?
        .note_only();
    ctx.client.listen_ms(TOGGLE_SETTLE_MS).await?;
    mp_command(ctx, "play_pause", json!({})).await?;
    ctx.client.wait_text(&mp, "state", 5, "PAUSED").await?;
    wait_playback(ctx, PlaybackState::Paused).await?.note_only();
    ctx.client.listen_ms(TOGGLE_SETTLE_MS).await?;
    mp_command(ctx, "play_pause", json!({})).await?;
    ctx.client.wait_text(&mp, "state", 5, "PLAYING").await?;
    wait_playback(ctx, PlaybackState::Playing)
        .await?
        .note_only();

    let duration = ctx
        .client
        .attr(&mp, "media_duration")
        .and_then(Value::as_f64)
        .unwrap_or_default();
    let live = compare_oracle(ctx).is_some_and(MrpView::is_live);
    if live {
        notes.push("seek not tested: the Apple TV reports live content".into());
    } else if duration <= 0.0 {
        notes.push("seek not tested: no duration".into());
    } else if duration <= 120.0 {
        notes.push(format!(
            "seek not tested: duration {duration:.0} s, needs more than 120 s"
        ));
    } else if let Some(start) = position(ctx) {
        let target = (start + 60.0).min(duration - 30.0);
        mp_command(ctx, "seek", json!({ "media_position": target })).await?;
        ctx.client
            .wait_attr(&mp, "media_position", 5, |v| {
                v.as_f64().is_some_and(|p| (p - target).abs() < 5.0)
            })
            .await?;
        mp_command(ctx, "SKIP_BACKWARD", json!({})).await?;
        ctx.client
            .wait_attr(&mp, "media_position", 5, |v| {
                v.as_f64().is_some_and(|p| p < target - 5.0)
            })
            .await?;
        notes.push(format!("seek to {target:.0} s and skip back work"));
    } else {
        notes.push("seek not tested: no position".into());
    }

    let mut agreed = None;
    if live {
        notes.push("fast forward not tested: the Apple TV reports live content".into());
    } else if duration <= 0.0 {
        // An item without a duration can be live: the Apple TV can stop fast forward and pause.
        notes.push("fast forward not tested: no duration".into());
    } else {
        // Fast forward runs until the end command.
        mp_command(ctx, "FAST_FORWARD_BEGIN", json!({})).await?;
        ctx.client.listen(2).await?;
        mp_command(ctx, "FAST_FORWARD_END", json!({})).await?;
        ctx.client.listen(1).await?;
        let total = Duration::from_secs(5);
        let after = wait_agree(
            ctx,
            Instant::now(),
            total,
            |_| Duration::from_secs(1),
            NoOracle::Playing,
        )
        .await
        .map_err(|e| e.prefixed("after fast forward"))?;
        notes.push(format!("state after fast forward {after}"));
        agreed = Some(after);
    }

    // The speed step needs playback. First the states must agree (known after fast forward).
    // Then send PLAY, not play_pause: a toggle could pause.
    let state = match agreed {
        Some(state) => state,
        None => {
            let total = Duration::from_secs(5);
            wait_agree(
                ctx,
                Instant::now(),
                total,
                |_| Duration::from_secs(1),
                NoOracle::AnyStable,
            )
            .await
            .map_err(|e| e.prefixed("before the speed step"))?
        }
    };
    let plays = match state.as_str() {
        "PLAYING" => true,
        "STANDBY" => false,
        "PAUSED" | "BUFFERING" => {
            mp_command(ctx, "PLAY", json!({})).await?;
            let played = match ctx.client.wait_text(&mp, "state", 5, "PLAYING").await {
                Ok(_) => wait_playback(ctx, PlaybackState::Playing)
                    .await
                    .map(Seen::note_only),
                Err(e) => Err(e),
            };
            played.map_err(|e| Fail::new(format!("PLAY before the speed step: {}", e.msg)))?;
            notes.push("PLAY before the speed step".into());
            true
        }
        _ => return Err(Fail::new(format!("before the speed step: state {state:?}"))),
    };

    let speed = ctx.select("playback_speed");
    // Options are rates such as "1.5x". Find 1x and the highest rate above 1x, else the first
    // other rate above 0.
    let mut has_1x = false;
    let mut found: Option<(&str, f32)> = None;
    let options = ctx.client.attr(&speed, "options").and_then(Value::as_array);
    for o in options.into_iter().flatten().filter_map(Value::as_str) {
        if o == "1x" {
            has_1x = true;
        } else if let Some(rate) = o.strip_suffix('x').and_then(|r| r.parse::<f32>().ok())
            && rate > 0.0
            && found.is_none_or(|(_, f)| (f <= 1.0 && rate > 1.0) || (f > 1.0 && rate > f))
        {
            found = Some((o, rate));
        }
    }
    let other = if !plays {
        notes.push("speed not tested: nothing plays".into());
        None
    } else if !has_1x {
        notes.push("speed not tested: no 1x option".into());
        None
    } else if found.is_none() {
        notes.push("speed not tested: no speed other than 1x".into());
        None
    } else {
        found.map(|(o, rate)| (o.to_owned(), rate))
    };
    if let Some((other, rate)) = other {
        let tried = async {
            ctx.client
                .command_ok(
                    "select",
                    &speed,
                    "select_option",
                    json!({ "option": other }),
                )
                .await?;
            ctx.client
                .wait_text(&speed, "current_option", 5, &other)
                .await?;
            let seen = wait_rate(ctx, rate).await.map_err(WaitError::fail)?;
            // A listed rate above 1x is a playback speed, not a scan: PLAYING, not BUFFERING.
            if rate > 1.0 {
                let shown = wait_agree(
                    ctx,
                    Instant::now(),
                    Duration::from_secs(5),
                    |_| Duration::from_secs(2),
                    NoOracle::Playing,
                )
                .await
                .map_err(|e| e.prefixed(&format!("at {other}")))?;
                ensure!(
                    shown == "PLAYING",
                    "state {shown} at {other}, expected PLAYING"
                );
            }
            Ok(seen)
        }
        .await;
        // Always go back to 1x, also after an error. The first error is returned.
        let reset = async {
            ctx.client
                .command_ok("select", &speed, "select_option", json!({ "option": "1x" }))
                .await?;
            ctx.client
                .wait_text(&speed, "current_option", 5, "1x")
                .await?;
            wait_rate(ctx, 1.0).await.map_err(WaitError::fail)
        }
        .await;
        let seen = tried?.and(reset?);
        notes.push(match seen {
            Seen::Yes => format!("speed {other} and back, the Apple TV shows the rates"),
            Seen::NotCompared => format!(
                "speed {other} and back on the driver, the rate of the Apple TV is not compared"
            ),
        });
        if rate <= 1.0 {
            notes.push("PLAYING above 1x not tested: no option above 1x".into());
        }
    }
    if ctx.oracle.is_some() {
        verify(ctx, 3).await?.note_only();
    }
    Ok(notes.join(", "))
}

/// Choose each option of a select and wait until it is shown. Returns the options tested.
async fn sweep(ctx: &mut Ctx, kind: &str) -> Result<usize, Fail> {
    let id = ctx.select(kind);
    let options = strings(ctx.client.attr(&id, "options").unwrap_or(&Value::Null));
    if options.len() < 2 {
        return Ok(0);
    }
    let original = ctx.client.text(&id, "current_option");
    for option in options.iter().filter(|o| **o != original) {
        ctx.client
            .command_ok("select", &id, "select_option", json!({ "option": option }))
            .await?;
        ctx.client
            .wait_text(&id, "current_option", 8, option)
            .await
            .map_err(|e| Fail::new(format!("{kind}: {e}")))?;
    }
    if !original.is_empty() {
        ctx.client
            .command_ok(
                "select",
                &id,
                "select_option",
                json!({ "option": original }),
            )
            .await?;
        ctx.client
            .wait_text(&id, "current_option", 8, &original)
            .await?;
    }
    Ok(options.len())
}

pub async fn languages(ctx: &mut Ctx) -> Check {
    need_content(ctx, Content::Movie, PlaybackSeen::Driver).await?;
    let swept_audio = sweep(ctx, "audio_language").await?;
    // The Apple TV does not list Auto, so a sweep cannot set it back.
    let auto = ctx.client.text(&ctx.select("subtitles"), "current_option") == "Auto";
    let subtitles = if auto {
        0
    } else {
        sweep(ctx, "subtitles").await?
    };
    let subtitles_id = ctx.select("subtitles");
    wait_subtitles_sensor(ctx, &subtitles_id).await?;
    let (audio, shown_subtitles) = language_counts(ctx, &subtitles_id).await?;
    // Languages that came after the sweep were not tested.
    if !auto && subtitles == 0 && shown_subtitles > 0 {
        return Err(Fail::skip("subtitles came after the sweep"));
    }
    if swept_audio < 2 && audio >= 2 {
        return Err(Fail::skip("audio languages came after the sweep"));
    }
    // Use the sweep result (0 or at least 2), also when the item changed after the sweep.
    if auto && swept_audio == 0 {
        return Err(Fail::skip("subtitles are on Auto and were not swept"));
    }
    if !auto && swept_audio == 0 && subtitles == 0 {
        let no_item = match compare_oracle(ctx).map(MrpView::has_item) {
            Some(item) => !item,
            None => no_media_title(&ctx.client, &ctx.mp()),
        };
        return Err(Fail::skip(if audio == 1 {
            "the video has one audio language and no subtitles"
        } else if no_item {
            "no item plays"
        } else {
            "no audio or subtitle languages"
        }));
    }
    // The sweep gives 0 for a single option, so show the option count then.
    let tested = if swept_audio >= 2 { swept_audio } else { audio };
    let s = plural(tested);
    let audio_note = if swept_audio >= 2 {
        format!("{tested} audio language{s}")
    } else {
        format!("audio not swept: {tested} language{s}")
    };
    Ok(if auto {
        format!("{audio_note}, subtitles on Auto and not swept")
    } else {
        format!("{audio_note}, {subtitles} subtitle options")
    })
}

/// Waits until the subtitles sensor shows the option of the subtitles select. The driver sends
/// each entity in its own message, the select first. The sensor can be one message behind.
async fn wait_subtitles_sensor(ctx: &mut Ctx, subtitles_id: &str) -> Result<(), Fail> {
    let sensor_id = ctx.sensor("subtitles");
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let sensor = ctx.client.text(&sensor_id, "value");
        let select = ctx.client.text(subtitles_id, "current_option");
        if sensor == select {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "subtitles sensor {sensor:?}, select {select:?}"
        );
        ctx.client.listen_ms(200).await?;
    }
}

/// Option counts of the audio and subtitles selects, checked against the Apple TV.
async fn language_counts(ctx: &mut Ctx, subtitles_id: &str) -> Result<(usize, usize), Fail> {
    // The driver has one audio option for each audio language of the Apple TV. The subtitles
    // select has no options without subtitles, else "Off" and one option for each subtitle (the
    // Auto entry is renamed, not added). A driver that is behind shows other counts for a short
    // time, so wait until the counts match.
    let audio_id = ctx.select("audio_language");
    let count = |c: &Client, id: &str| {
        c.attr(id, "options")
            .and_then(Value::as_array)
            .map_or(0, Vec::len)
    };
    let expected_subtitles = |n: usize| if n == 0 { 0 } else { n + 1 };
    let deadline = Instant::now() + Duration::from_secs(3);
    let (device, audio, shown_subtitles) = loop {
        let device = compare_oracle(ctx).map(MrpView::language_counts);
        let audio = count(&ctx.client, &audio_id);
        let shown_subtitles = count(&ctx.client, subtitles_id);
        let ok = device.is_none_or(|(a, s)| audio == a && shown_subtitles == expected_subtitles(s));
        if ok || Instant::now() >= deadline {
            break (device, audio, shown_subtitles);
        }
        ctx.client.listen_ms(200).await?;
    };
    if let Some((device_audio, device_subtitles)) = device {
        let s = plural(device_audio);
        ensure!(
            device_audio == audio,
            "Apple TV has {device_audio} audio language{s}, driver {audio} options"
        );
        let expected = expected_subtitles(device_subtitles);
        let s = plural(device_subtitles);
        ensure!(
            shown_subtitles == expected,
            "Apple TV has {device_subtitles} subtitle language{s}, driver {shown_subtitles} \
             options, expected {expected}"
        );
    }
    Ok((audio, shown_subtitles))
}

/// "s" for a count other than 1.
fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// Read a URL of the driver. Returns the status line with the headers, and the body size in
/// bytes.
async fn http_get(url: &str) -> Result<(String, usize), Fail> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| Fail::new(format!("not an http URL: {url}")))?;
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let mut stream = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(host))
        .await
        .map_err(|_| Fail::new("no connect in 5 s"))??;
    stream
        .write_all(format!("GET /{path} HTTP/1.0\r\nHost: {host}\r\n\r\n").as_bytes())
        .await?;
    let mut body = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut body))
        .await
        .map_err(|_| Fail::new("no answer in 5 s"))??;
    let end = body
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| Fail::new("no HTTP header"))?;
    let head = String::from_utf8_lossy(&body[..end]).into_owned();
    Ok((head, body.len() - end - 4))
}

/// The base of an artwork URL of the driver, with the `/` at its end: the driver serves artwork
/// on the address and port of its WebSocket, as `/artwork/<name>/normal`. `None` for a URL of
/// the app.
fn driver_artwork_base<'a>(ctx: &Ctx, url: &'a str) -> Option<&'a str> {
    let at = url.find("/artwork/")?;
    // For example `127.0.0.1:0` or `[::1]:0`.
    let host = std::net::SocketAddr::new(ctx.driver.interface, 0).to_string();
    let prefix = format!("http://{}", host.strip_suffix('0')?);
    (url.starts_with(&prefix) && url.ends_with("/normal")).then(|| &url[..=at])
}

/// Read an artwork URL of the driver. Returns a note. A URL of the app is not read.
async fn fetch_artwork(ctx: &Ctx, url: &str) -> Result<String, Fail> {
    if driver_artwork_base(ctx, url).is_none() {
        return Ok(format!("URL of the app: {url}"));
    }
    let (head, size) = http_get(url).await?;
    let lower = head.to_ascii_lowercase();
    ensure!(head.contains(" 200 "), "artwork: {head}");
    ensure!(
        lower.contains("content-type: image/"),
        "artwork type: {head}"
    );
    ensure!(size > 0, "empty artwork");
    Ok(format!("image of {size} bytes from the driver"))
}

/// The image URL of the media player. It waits up to 5 s for it if `wait` is true or the second
/// connection has MRP: the driver can need a short time for the image of a new item. Empty if
/// there is none.
async fn wait_image(ctx: &mut Ctx, wait: bool) -> Result<String, Fail> {
    let mp = ctx.mp();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let url = ctx.client.text(&mp, "media_image_url");
        if !url.is_empty() || !(wait || has_mrp(ctx)) || Instant::now() >= deadline {
            return Ok(url);
        }
        ctx.client.listen_ms(200).await?;
    }
}

/// True if MRP of the second connection shows a video with artwork now. False without the
/// second connection or its MRP.
fn device_has_artwork(ctx: &Ctx) -> bool {
    compare_oracle(ctx).is_some_and(|o| o.missing(Content::Video).is_none())
}

pub async fn artwork(ctx: &mut Ctx) -> Check {
    need_content(ctx, Content::Video, PlaybackSeen::Driver).await?;
    let url = wait_image(ctx, false).await?;
    if url.is_empty() {
        ensure!(
            !device_has_artwork(ctx),
            "the Apple TV has artwork, the driver shows no image after 5 s"
        );
        return Err(Fail::skip("no artwork"));
    }
    ensure_item_image(ctx).await?;
    if icon_shown(ctx) {
        return Err(Fail::skip("no artwork, the app icon shows"));
    }
    fetch_artwork(ctx, &url).await
}

// ---------------------------------------------------------------- at wake

/// Part of the driver log line of each connect: a new connect, or protocols that are added to
/// a connection.
const CONNECTED: &str = " connected in ";

/// Part of the driver log line at WARN for a protocol that is not open after a connect. The
/// driver logs it right after the connect line.
const PROTOCOL_MISSING: &str = "] not connected: ";

/// Part of the driver log lines when a protocol does not connect.
const DID_NOT_CONNECT: &str = "did not connect";

/// True if the driver lines of `log` show a full connect, with Companion and MRP open: the last
/// connect line is not a Companion connect with MRP next, and no [`PROTOCOL_MISSING`] line comes
/// after it.
///
/// A new connect whose MRP connect ended with an AirPlay password error is not a full connect.
/// The driver logs the [`MRP_NOT_CONNECTED`] warning before the line of that connect, and no
/// [`PROTOCOL_MISSING`] line for MRP after it.
fn joined(log: &DriverLog) -> bool {
    let mut full = false;
    // The last connect had a password error, and its connect line has not come yet.
    let mut refused = false;
    for line in log.entries() {
        let message = line.message;
        if message.contains(MRP_NOT_CONNECTED) {
            refused = true;
        } else if message.contains(CONNECTED) {
            full = !message.contains(MRP_NEXT) && !(refused && message.contains(CONNECTED_IN));
            refused = false;
        } else if message.contains(PROTOCOL_MISSING) {
            full = false;
        } else if has_any(message, &CONNECT_FAILED) || has_any(message, &CLOSED) {
            // The connect of the password error failed, or its connection is closed.
            refused = false;
        }
    }
    full
}

/// Tells when a full connect in the driver log counts. The driver logs a protocol that is not
/// connected right after the connect line, so a full connect counts when the next read of the
/// log still shows it.
#[derive(Default)]
struct FullConnect {
    /// The ms of the read that first showed the full connect.
    seen: Option<u128>,
}

impl FullConnect {
    /// Takes the result of [`joined`] for one read of the log. Returns the ms from `start` to
    /// the first read that showed the full connect, when this read shows it again.
    fn confirmed(&mut self, joined: bool, start: Instant) -> Option<u128> {
        match (joined, self.seen) {
            (true, Some(ms)) => Some(ms),
            (true, None) => {
                self.seen = Some(start.elapsed().as_millis());
                None
            }
            (false, _) => {
                self.seen = None;
                None
            }
        }
    }

    /// True if one read showed a full connect and the next read must show it again.
    const fn waits(&self) -> bool {
        self.seen.is_some()
    }
}

/// Send `enter_standby` like a Remote that sleeps. The driver closes its connection to the Apple
/// TV.
async fn remote_sleep(ctx: &mut Ctx) -> Result<(), Fail> {
    ctx.client.send_event("enter_standby").await?;
    ctx.client.listen(3).await
}

/// Wait until the driver log after `mark` shows a full connect. Returns the ms since `start`.
async fn wait_joined(
    ctx: &mut Ctx,
    mark: LogMark,
    start: Instant,
    secs: u64,
) -> Result<u128, Fail> {
    let deadline = start + Duration::from_secs(secs);
    let mut tail = LogTail::new(mark);
    let mut full = FullConnect::default();
    loop {
        let log = tail.read(&ctx.driver);
        if let Some(ms) = full.confirmed(joined(log), start) {
            return Ok(ms);
        }
        if !full.waits() && Instant::now() >= deadline {
            let mut msg = format!("no full connect {secs} s after exit_standby");
            for line in log.lines_with(&[DID_NOT_CONNECT]) {
                msg.push_str(" | ");
                msg.push_str(line);
            }
            return Err(Fail::new(msg));
        }
        ctx.client.listen_ms(100).await?;
    }
}

/// Wait until the driver and the second connection agree on PLAYING or PAUSED. Returns the
/// state. Skips for another state.
async fn stable_playback(ctx: &mut Ctx) -> Result<String, Fail> {
    let state = wait_agree(
        ctx,
        Instant::now(),
        Duration::from_secs(10),
        |_| Duration::from_secs(1),
        NoOracle::AnyStable,
    )
    .await
    .map_err(|e| e.prefixed("before the check"))?;
    match state.as_str() {
        "PLAYING" | "PAUSED" => Ok(state),
        _ => Err(Fail::skip(format!("nothing plays: state {state}"))),
    }
}

/// Playback state of the Apple TV for a media player state.
fn playback_of(state: &str) -> PlaybackState {
    if state == "PLAYING" {
        PlaybackState::Playing
    } else {
        PlaybackState::Paused
    }
}

/// Send PLAY or PAUSE and wait until the driver shows `state`, and the Apple TV too if the
/// second connection has MRP.
async fn set_play_state(ctx: &mut Ctx, state: &str) -> Result<(), Fail> {
    let mp = ctx.mp();
    let cmd = if state == "PLAYING" { "PLAY" } else { "PAUSE" };
    mp_command(ctx, cmd, json!({})).await?;
    ctx.client.wait_text(&mp, "state", 10, state).await?;
    wait_playback(ctx, playback_of(state)).await?.note_only();
    Ok(())
}

/// Driver log line when play_pause is sent again after a closed connection.
const SENT_AGAIN: &str = "play_pause not sent, sending again";

/// Driver log line when play_pause is sent.
const PLAY_PAUSE_SENT: &str = "] play_pause -> ";

/// Driver log line when play_pause is not sent.
const PLAY_PAUSE_NOT_SENT: &str = "play_pause not sent:";

/// Driver log line when play_pause fails.
const PLAY_PAUSE_FAILED: &str = "play_pause failed";

/// Driver log line when play_pause fails, with the `:` before the error.
const PLAY_PAUSE_FAILED_ERROR: &str = "play_pause failed:";

/// Driver log text when a command is answered OK but not done because the Apple TV is not
/// connected.
const NOT_CONNECTED: &str = "not done, the answer is OK: Apple TV is not connected";
/// Driver log line when a command connects a device that is not connected.
const CONNECT_FOR_COMMAND: &str = "command while disconnected, connecting";

/// Parts of driver log lines when play_pause after a wake does not work.
const WAKE_COMMAND_BAD: [&str; 3] = [NOT_CONNECTED, DID_NOT_CONNECT, PLAY_PAUSE_NOT_SENT];

/// Make sure the video plays: send PLAY if needed, then wait until the driver and the second
/// connection show PLAYING for 3 s. Skips if it does not play. Another error of that wait, for
/// example a closed connection, is a FAIL.
async fn ensure_playing(ctx: &mut Ctx) -> Result<(), Fail> {
    if stable_playback(ctx).await? != "PLAYING" {
        set_play_state(ctx, "PLAYING")
            .await
            .map_err(|e| Fail::skip(format!("the video does not play: {}", e.msg)))?;
    }
    let state = wait_agree(
        ctx,
        Instant::now(),
        Duration::from_secs(10),
        |_| Duration::from_secs(3),
        NoOracle::Playing,
    )
    .await
    .map_err(|e| match e {
        WaitError::Timeout(e) => Fail::skip(format!("the video does not play: PLAY: {}", e.msg)),
        e @ WaitError::Other(_) => e.prefixed("PLAY"),
    })?;
    if state != "PLAYING" {
        return Err(Fail::skip(format!(
            "the video does not play: state {state}"
        )));
    }
    Ok(())
}

/// play_pause right after `exit_standby` runs once, after the connect. The driver must not clear
/// now playing as if the Home Screen showed.
pub async fn wake_command(ctx: &mut Ctx) -> Check {
    need_content(ctx, Content::Playing, PlaybackSeen::Driver).await?;
    let was = stable_playback(ctx).await?;
    let result = wake_toggle(ctx).await;
    // Set the play state from before the check back, on all paths. The first error is returned.
    let restore = set_play_state(ctx, &was).await;
    let note = result?;
    restore?;
    Ok(note)
}

/// The part of [`wake_command`] after the content check. It leaves the video paused.
async fn wake_toggle(ctx: &mut Ctx) -> Check {
    // A paused video can pause again after PLAY, for example without a player on the screen:
    // start from PLAYING.
    ensure_playing(ctx).await?;
    let before = "PLAYING";
    let toggled = "PAUSED";
    remote_sleep(ctx).await?;
    let mark = ctx.driver.log_len();
    ctx.client.send_event("exit_standby").await?;
    let start = Instant::now();
    // Like a Remote that wakes on a key press: no wait for the connect.
    mp_command(ctx, "play_pause", json!({})).await?;
    let took = wait_joined(ctx, mark, start, 15).await?;
    ctx.client.refresh_states().await?;
    let mp = ctx.mp();
    ctx.client.wait_text(&mp, "state", 10, toggled).await?;
    wait_playback(ctx, playback_of(toggled)).await?.note_only();
    // A second toggle comes within a short time.
    ctx.client.listen(3).await?;
    let log = driver_log(&ctx.driver, mark);
    let sent = log.count(&[PLAY_PAUSE_SENT]);
    let again = log.contains(SENT_AGAIN);
    ensure!(
        sent == 1 || (sent == 2 && again),
        "{sent} 'play_pause ->' lines in the log, expected 1"
    );
    // The first try logs "play_pause failed" before it is sent again: that line is allowed.
    let split = log.first_with(&[SENT_AGAIN]).unwrap_or(0);
    let (head, tail) = (log.lines_before(split), log.lines_from(split));
    let mut bad: Vec<&str> = head
        .matches(&WAKE_COMMAND_BAD)
        .filter(|l| !l.message.contains(PLAY_PAUSE_FAILED_ERROR))
        .map(|l| l.line)
        .collect();
    bad.extend(tail.lines_with(&WAKE_COMMAND_BAD));
    bad.extend(tail.lines_with(&[PLAY_PAUSE_FAILED]));
    ensure!(bad.is_empty(), "{}", bad.join(" | "));
    ensure!(
        !log.contains(HOME_CLEAR) && !log.contains(WAKE_CLEAR),
        "the driver cleared now playing as if the Home Screen showed"
    );
    let shown = mp_state(ctx);
    ensure!(
        shown == toggled,
        "state {shown} 3 s later, expected {toggled}"
    );
    if let Some(o) = compare_oracle(ctx) {
        let device = o.playback_state();
        ensure!(
            entity_state(device) == toggled,
            "the Apple TV is {} 3 s later, expected {toggled}",
            device_text(Some(device))
        );
    }
    let again = if again {
        ", sent again after a closed connection"
    } else {
        ""
    };
    Ok(format!(
        "{before} -> {toggled} once, connected after {took} ms{again}"
    ))
}

/// play_pause in the screensaver with a paused video wakes the Apple TV and plays the video.
pub async fn screensaver_play(ctx: &mut Ctx) -> Check {
    // The screensaver shows only in the Companion power state, the paused video only over MRP.
    // `need_content` goes on without them.
    reopen_oracle(ctx).await?;
    if !oracle_mrp(ctx)?.oracle().has_companion() {
        return Err(Fail::skip(
            "the second connection has no Companion: the screensaver is not seen",
        ));
    }
    need_content(ctx, Content::Playing, PlaybackSeen::Driver).await?;
    let was = stable_playback(ctx).await?;
    let result = screensaver_toggle(ctx).await;
    // A screensaver that is still shown would block the next checks.
    let left = leave_screensaver(ctx).await;
    // Set the play state from before the check back, on all paths. The first error is returned.
    let restore = set_play_state(ctx, &was).await;
    let note = result?;
    left?;
    restore?;
    Ok(note)
}

/// The part of [`screensaver_play`] after the content check. It leaves the video playing.
async fn screensaver_toggle(ctx: &mut Ctx) -> Check {
    set_play_state(ctx, "PAUSED").await?;
    let mp = ctx.mp();
    mp_command(ctx, "SCREENSAVER", json!({})).await?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        // From the power events, like the driver reads it.
        let power = oracle(ctx)?.last_power_state();
        if power == AttentionState::Screensaver {
            break;
        }
        if Instant::now() >= deadline {
            return Err(Fail::skip(format!(
                "no screensaver 5 s after SCREENSAVER: power state {power:?}"
            )));
        }
        ctx.client.listen_ms(250).await?;
    }
    // Time for the same event to reach the driver.
    ctx.client.listen_ms(500).await?;
    let mark = ctx.driver.log_len();
    let start = Instant::now();
    mp_command(ctx, "play_pause", json!({})).await?;
    ctx.client.wait_text(&mp, "state", 10, "PLAYING").await?;
    wait_playback(ctx, PlaybackState::Playing)
        .await?
        .note_only();
    let took = start.elapsed().as_millis();
    // A second Menu would go back a screen and stop the video: it must still play 3 s later.
    ctx.client.listen(3).await?;
    // Asked, not from the events: a play without the wake can keep the screensaver on the screen.
    let power = oracle(ctx)?.power().await.map_err(|e| Fail {
        msg: format!("power state 3 s after play_pause: {}", e.msg),
        ..e
    })?;
    ensure!(
        power != AttentionState::Screensaver,
        "the Apple TV still shows the screensaver"
    );
    let shown = mp_state(ctx);
    ensure!(
        shown == "PLAYING",
        "state {shown} 3 s later, expected PLAYING"
    );
    if let Some(o) = compare_oracle(ctx) {
        let device = o.playback_state();
        ensure!(
            entity_state(device) == "PLAYING",
            "the Apple TV is {} 3 s later, expected PLAYING",
            device_text(Some(device))
        );
    }
    let log = driver_log(&ctx.driver, mark);
    let sent = log.count(&[PLAY_PAUSE_SENT]);
    ensure!(
        sent == 1,
        "{sent} 'play_pause ->' lines in the log, expected 1"
    );
    ensure!(
        !log.contains(HOME_CLEAR) && !log.contains(WAKE_CLEAR),
        "the driver cleared now playing as if the Home Screen showed"
    );
    Ok(format!(
        "PAUSED in the screensaver -> PLAYING after {took} ms"
    ))
}

/// Press BACK once if the Apple TV still shows the screensaver. BACK on another screen would
/// leave the player, so the power state is asked, and an error gives no BACK.
async fn leave_screensaver(ctx: &mut Ctx) -> Result<(), Fail> {
    let shown = match ctx.oracle.as_ref() {
        Some(o) => matches!(o.power().await, Ok(AttentionState::Screensaver)),
        None => false,
    };
    if shown {
        press(ctx, "BACK").await?;
        ctx.client.listen_ms(500).await?;
    }
    Ok(())
}

/// Driver log line when the media player shows the icon of the app for an item without an
/// image.
const APP_ICON_SHOWN: &str = "showing the app icon";

/// Driver log lines when the media player shows an image of the item.
const ITEM_IMAGE_SHOWN: [&str; 2] = ["artwork image: ", "artwork url: "];

/// True if the newest image line of the driver log is the app icon.
fn icon_shown(ctx: &Ctx) -> bool {
    let log = driver_log(&ctx.driver, ctx.driver.log_start());
    let icon = log.last_with(&[APP_ICON_SHOWN]);
    icon.is_some() && icon > log.last_with(&ITEM_IMAGE_SHOWN)
}

/// Fails when the Apple TV has artwork for the item and the driver still shows the app icon
/// after 5 s: the driver lost the image of the item. The icon can show until the image of a
/// new item is loaded.
async fn ensure_item_image(ctx: &mut Ctx) -> Result<(), Fail> {
    let deadline = Instant::now() + Duration::from_secs(5);
    while icon_shown(ctx) && device_has_artwork(ctx) && Instant::now() < deadline {
        ctx.client.listen_ms(200).await?;
    }
    ensure!(
        !(icon_shown(ctx) && device_has_artwork(ctx)),
        "the Apple TV has artwork, the driver shows the app icon"
    );
    Ok(())
}

/// Driver log line when the artwork cannot be fetched.
const ARTWORK_FAILED: &str = "artwork failed";

/// Driver log line when the Apple TV answers the artwork fetch with "no app plays".
const ARTWORK_NO_PLAYER: &str = "no artwork: no app plays";

/// Driver log line when the artwork waits for MRP.
const ARTWORK_AT_MRP: &str = "is fetched when MRP connects";

/// The image shows again after a standby and wake.
pub async fn wake_artwork(ctx: &mut Ctx) -> Check {
    need_content(ctx, Content::Video, PlaybackSeen::Driver).await?;
    stable_playback(ctx).await?;
    let mp = ctx.mp();
    let before = wait_image(ctx, false).await?;
    if before.is_empty() {
        ensure!(
            !device_has_artwork(ctx),
            "the Apple TV has artwork, the driver shows no image after 5 s"
        );
        return Err(Fail::skip("no artwork before the standby"));
    }
    remote_sleep(ctx).await?;
    let mark = ctx.driver.log_len();
    ctx.client.send_event("exit_standby").await?;
    let start = Instant::now();
    let took = wait_joined(ctx, mark, start, 15).await?;
    // The driver keeps the entity states over the standby. Read them again, so only what the
    // driver shows after the connect counts, not the cache of this client.
    ctx.client.forget_states();
    ctx.client.refresh_states().await?;
    // An image showed before the standby, so one is expected now.
    let url = wait_image(ctx, true).await?;
    ensure!(!url.is_empty(), "no image 5 s after the connect");
    let shown = start.elapsed().as_millis();
    fetch_artwork(ctx, &url).await?;
    // An artwork error or a new image can come after the first image.
    ctx.client.listen(2).await?;
    let log = driver_log(&ctx.driver, mark);
    let failed = log.lines_with(&[ARTWORK_FAILED, ARTWORK_NO_PLAYER]);
    ensure!(failed.is_empty(), "{}", failed.join(" | "));
    let after = ctx.client.text(&mp, "media_image_url");
    ensure!(!after.is_empty(), "the image went away 2 s after it showed");
    ensure_item_image(ctx).await?;
    let note = fetch_artwork(ctx, &after).await?;
    let later = if log.contains(ARTWORK_AT_MRP) {
        ", fetched after the MRP join"
    } else {
        ""
    };
    // The driver keeps the URL from before the standby when the item did not change.
    let image = if after == before && url == before {
        "the URL from before the standby is kept".to_owned()
    } else {
        format!("new URL after {shown} ms")
    };
    Ok(format!("connected after {took} ms, {image}{later}, {note}"))
}

/// Parts of driver log lines when the item or the playback state is cleared.
const ITEM_CLEARED: [&str; 2] = ["] item: None / None / None", " -> None at rate "];

/// Start of the item text in a driver log line.
const ITEM_LINE: &str = "] item: ";

/// The first two item log lines in `lines` that have the same title and not the same text: the
/// fields of one item changed. The title ends at the first `") / "`.
fn item_blink<'a>(lines: &[&'a str]) -> Option<(&'a str, &'a str)> {
    let item = |l: &'a str| l.split_once(ITEM_LINE).map(|(_, item)| item);
    let title = |item: &'a str| item.split_once("\") / ").map(|(title, _)| title);
    let items: Vec<&str> = lines.iter().filter_map(|l| item(l)).collect();
    items.iter().enumerate().find_map(|(i, a)| {
        let t = title(a)?;
        items[i + 1..]
            .iter()
            .find(|b| title(b) == Some(t) && *b != a)
            .map(|b| (*a, *b))
    })
}

/// Position in s before the standby above which a position 0 after the wake fails.
const WAKE_ZERO_MIN_POSITION: f64 = 5.0;

/// The first media player `entity_change` in `changes` that sets `media_position` or
/// `media_duration` to 0 while an item plays or is paused (title not empty before and after the
/// change). Position 0 counts only if `position` before the standby was more than
/// [`WAKE_ZERO_MIN_POSITION`], duration 0 only if `duration` was not 0. `title` and `state` are
/// the values before the first change. Each change has the ms since the wake. Returns the text.
fn zero_after_wake(
    changes: &[(u128, Map<String, Value>)],
    mut title: String,
    mut state: String,
    position: Option<f64>,
    duration: Option<f64>,
) -> Option<String> {
    let num = |attrs: &Map<String, Value>, key| attrs.get(key).and_then(Value::as_f64);
    for (ms, attrs) in changes {
        let had_title = !title.is_empty();
        if let Some(t) = attrs.get("media_title") {
            title = t.as_str().unwrap_or_default().to_owned();
        }
        if let Some(s) = attrs.get("state").and_then(Value::as_str) {
            s.clone_into(&mut state);
        }
        if !had_title || title.is_empty() {
            continue;
        }
        let zero_position = num(attrs, "media_position") == Some(0.0)
            && position.is_some_and(|p| p > WAKE_ZERO_MIN_POSITION);
        let zero_duration =
            num(attrs, "media_duration") == Some(0.0) && duration.is_some_and(|d| d != 0.0);
        let (key, before) = match (zero_position, zero_duration) {
            (true, _) => ("media_position", position),
            (_, true) => ("media_duration", duration),
            _ => continue,
        };
        let before = before.unwrap_or_default();
        return Some(format!(
            "{key} 0 {ms} ms after the wake, state {state}, {before} s before the standby"
        ));
    }
    None
}

/// A standby and wake does not clear the item, and does not change the fields of the same item:
/// once while the video plays, once while it is paused. No `entity_change` after the wake sets the
/// position or duration of the item to 0 (see [`zero_after_wake`]).
pub async fn wake_flicker(ctx: &mut Ctx) -> Check {
    need_content(ctx, Content::Video, PlaybackSeen::Driver).await?;
    stable_playback(ctx).await?;
    let mp = ctx.mp();
    let app = ctx.client.text(&mp, "source");
    ctx.client.watch(&mp);
    let mut notes = vec![format!("app {app:?}")];
    let mut result = Ok(());
    for state in ["PLAYING", "PAUSED"] {
        match wake_without_flicker(ctx, &mp, state).await {
            Ok(note) => notes.push(note),
            Err(e) => {
                result = Err(e);
                break;
            }
        }
    }
    ctx.client.unwatch();
    result.map_err(|mut e| {
        e.msg = format!("app {app:?}, {}", e.msg);
        e
    })?;
    set_play_state(ctx, "PLAYING").await?;
    notes.push(wake_while_awake(ctx).await?);
    Ok(notes.join(", "))
}

/// Largest difference in s between the position of the driver and of the second connection.
const POSITION_GAP_LIMIT: f64 = 1.0;

/// Difference in s between the position that the driver shows now (`media_position` plus the
/// time since `media_position_updated_at`, at rate 1) and the position of the second connection
/// now. For an item that plays. `None` without a position on either side.
fn position_gap(ctx: &Ctx) -> Option<f64> {
    let mp = ctx.mp();
    let shown = position(ctx)?;
    let updated = sends::time_of(&ctx.client.text(&mp, POSITION_UPDATED_AT))?;
    let now = SystemTime::now();
    let now_us = i64::try_from(now.duration_since(std::time::UNIX_EPOCH).ok()?.as_micros()).ok()?;
    let driver = shown + (now_us - updated) as f64 / 1e6;
    let device = compare_oracle(ctx)?
        .now_playing()
        .position(ratv::mrp::cocoa_time(now))?;
    Some((driver - device).abs())
}

/// FAIL if [`position_gap`] is more than [`POSITION_GAP_LIMIT`]. Returns a note with the gap.
fn check_position_gap(ctx: &Ctx, what: &str) -> Result<String, Fail> {
    match position_gap(ctx) {
        Some(gap) => {
            if gap > POSITION_GAP_LIMIT {
                return Err(Fail::new(format!(
                    "{what}: the driver position is {gap:.2} s from the second connection"
                )));
            }
            Ok(format!(
                "{what}: position {gap:.2} s from the second connection"
            ))
        }
        None => Ok(format!("{what}: position not compared")),
    }
}

/// `exit_standby` without an `enter_standby` before it, while the video plays and the driver is
/// connected. The item must not be cleared, and the position must agree with the second
/// connection.
async fn wake_while_awake(ctx: &mut Ctx) -> Result<String, Fail> {
    let mark = ctx.driver.log_len();
    ctx.client.send_event("exit_standby").await?;
    ctx.client.listen(3).await?;
    let log = driver_log(&ctx.driver, mark);
    let cleared = log.lines_with(&ITEM_CLEARED);
    ensure!(
        cleared.is_empty(),
        "wake while awake: cleared: {}",
        cleared.join(" | ")
    );
    check_position_gap(ctx, "wake while awake")
}

/// One standby and wake of [`wake_flicker`] in `state`. Needs [`Client::watch`] of `mp`.
/// Returns a note.
///
/// [`Client::watch`]: crate::ws::Client::watch
async fn wake_without_flicker(ctx: &mut Ctx, mp: &str, state: &str) -> Result<String, Fail> {
    set_play_state(ctx, state).await?;
    let position = position(ctx);
    let duration = ctx
        .client
        .attr(mp, "media_duration")
        .and_then(Value::as_f64);
    remote_sleep(ctx).await?;
    let title = ctx.client.text(mp, "media_title");
    let state_before = ctx.client.text(mp, "state");
    ctx.client.take_changes();
    let mark = ctx.driver.log_len();
    ctx.client.send_event("exit_standby").await?;
    let woke = Instant::now();
    let took = wait_joined(ctx, mark, woke, 15).await?;
    // Late clears and the first MRP values.
    ctx.client.listen(3).await?;
    let log = driver_log(&ctx.driver, mark);
    let cleared = log.lines_with(&ITEM_CLEARED);
    ensure!(
        cleared.is_empty(),
        "{state}: cleared after the wake: {}",
        cleared.join(" | ")
    );
    if let Some((a, b)) = item_blink(&log.lines_with(&[ITEM_LINE])) {
        return Err(Fail::new(format!(
            "{state}: the item changed after the wake: {a} | {b}"
        )));
    }
    let changes: Vec<_> = ctx
        .client
        .take_changes()
        .into_iter()
        .map(|(at, attrs)| (at.saturating_duration_since(woke).as_millis(), attrs))
        .collect();
    if let Some(text) = zero_after_wake(&changes, title, state_before, position, duration) {
        return Err(Fail::new(format!("{state}: {text}")));
    }
    let gap = if state == "PLAYING" {
        format!(", {}", check_position_gap(ctx, state)?)
    } else {
        String::new()
    };
    Ok(format!(
        "{state}: no clear, no position or duration 0 in {} changes, connected after {took} \
         ms{gap}",
        changes.len()
    ))
}

#[cfg(test)]
mod item_blink_tests {
    use super::item_blink;

    #[test]
    fn same_title_with_other_fields_is_a_blink() {
        let short = r#"[t] [A] item: Some("x") / None / None, artwork id None"#;
        let full = r#"[t] [A] item: Some("x") / Some("b") / Some("c"), artwork id Some("u")"#;
        let other = r#"[t] [A] item: Some("y") / None / None, artwork id None"#;
        assert!(item_blink(&[short, full]).is_some());
        assert!(item_blink(&[full, other, "[t] [A] no item"]).is_none());
        assert!(item_blink(&[full, full]).is_none());
    }
}

#[cfg(test)]
mod zero_after_wake_tests {
    use super::zero_after_wake;
    use serde_json::{Map, Value, json};

    fn change(ms: u128, v: Value) -> (u128, Map<String, Value>) {
        let Value::Object(attrs) = v else {
            unreachable!("test data is an object")
        };
        (ms, attrs)
    }

    fn check(changes: &[(u128, Map<String, Value>)]) -> Option<String> {
        zero_after_wake(
            changes,
            "x".to_owned(),
            "PLAYING".to_owned(),
            Some(60.0),
            Some(600.0),
        )
    }

    #[test]
    fn zero_position_or_duration_with_a_title_fails() {
        let pos = [change(
            120,
            json!({ "media_position": 0, "state": "PAUSED" }),
        )];
        assert_eq!(
            check(&pos).as_deref(),
            Some("media_position 0 120 ms after the wake, state PAUSED, 60 s before the standby")
        );
        let dur = [change(80, json!({ "media_duration": 0.0 }))];
        assert_eq!(
            check(&dur).as_deref(),
            Some("media_duration 0 80 ms after the wake, state PLAYING, 600 s before the standby")
        );
    }

    #[test]
    fn zero_without_a_title_or_short_position_passes() {
        let cleared = [change(
            10,
            json!({ "media_title": "", "media_position": 0 }),
        )];
        assert!(check(&cleared).is_none());
        let new = [
            change(10, json!({ "media_title": "" })),
            change(20, json!({ "media_title": "x", "media_position": 0 })),
        ];
        assert!(check(&new).is_none());
        let pos = [change(10, json!({ "media_position": 0 }))];
        let early = zero_after_wake(&pos, "x".to_owned(), String::new(), Some(4.0), Some(0.0));
        assert!(early.is_none());
        assert!(check(&[change(10, json!({ "media_position": 61 }))]).is_none());
    }
}

/// Set the rate on the Apple TV, like the speed menu of the player. If tvOS refuses
/// (`CommandFailed`) or ignores it, ask the owner to choose it on the TV. No second connection,
/// a second connection without MRP or a rate that the app does not list (ratv does not send it)
/// skips. Other errors fail. `skip` is the text for the s key of that prompt.
/// Returns how the rate was set.
async fn set_device_rate(
    ctx: &mut Ctx,
    rate: f32,
    skip: &'static str,
) -> Result<&'static str, Fail> {
    let refused = match oracle_mrp(ctx)?.set_rate(rate).await {
        Ok(()) => match wait_rate(ctx, rate).await {
            Ok(Seen::Yes) => return Ok("set by the second connection"),
            Ok(Seen::NotCompared) => {
                return Err(Fail::skip(format!(
                    "rate {rate} sent, not seen: {NO_ORACLE_MRP}"
                )));
            }
            Err(WaitError::Other(e)) => return Err(e),
            Err(WaitError::Timeout(e)) => {
                let now = compare_oracle(ctx).and_then(MrpView::rate);
                match now.filter(|r| !same_rate(*r, 1.0)) {
                    // Another rate, for example a scan: end it with PLAY before the owner acts.
                    Some(other) => {
                        mp_command(ctx, "PLAY", json!({})).await?;
                        let _ = wait_rate(ctx, 1.0).await;
                        format!("tvOS set rate {other} instead of {rate}")
                    }
                    None => format!("tvOS ignored rate {rate}: {}", e.msg),
                }
            }
        },
        Err(e @ ratv::Error::CommandFailed { .. }) => format!("tvOS refused rate {rate}: {e}"),
        Err(ratv::Error::NotListed(_)) => {
            return Err(Fail::skip(format!("rate {rate} is not listed by the app")));
        }
        // The MRP connection of the second connection closed: not an error of the driver.
        Err(e) if e.is_closed() || matches!(e, ratv::Error::NotConnected(_)) => {
            return Err(Fail::skip(format!("rate {rate}: {e}")));
        }
        Err(e) => return Err(Fail::new(format!("rate {rate}: {e}"))),
    };
    let text = format!("{refused}. Choose {rate}x in the speed menu of the player on the TV.");
    match ask(ctx, Ask::Action { done: "done", skip }, &text).await? {
        Answer::Done => {}
        Answer::NoTerminal => {
            return Err(Fail::skip(format!("{refused}, {NO_TERMINAL}")));
        }
        Answer::NoInput => return Err(Fail::skip(format!("{refused} (no input)"))),
        Answer::Skip | Answer::Yes | Answer::No => return Err(Fail::skip(refused)),
    }
    match wait_rate(ctx, rate).await {
        Ok(Seen::Yes) => Ok("set on the TV"),
        Ok(Seen::NotCompared) => Err(Fail::skip(format!(
            "{refused}. Set on the TV, not seen: {NO_ORACLE_MRP}"
        ))),
        Err(e) => Err(e.skip_timeout(|msg| format!("{refused}. Set on the TV: {msg}"))),
    }
}

/// Speeds set on the Apple TV: 1.5x shows PLAYING, 2x is shown as information.
pub async fn speed(ctx: &mut Ctx) -> Check {
    // ratv sets the rate over MRP, so skip without it. `need_content` goes on without it.
    reopen_oracle(ctx).await?;
    need_content(ctx, Content::Playing, PlaybackSeen::Driver).await?;
    let before = stable_playback(ctx).await?;
    let result = speeds(ctx, before == "PAUSED").await;
    // Set the play state back on all paths. The first error is returned.
    let restore = if before == "PAUSED" {
        set_play_state(ctx, "PAUSED").await
    } else {
        Ok(())
    };
    let note = result?;
    restore?;
    Ok(note)
}

/// The rates of [`speed`]. `paused`: send PLAY first.
async fn speeds(ctx: &mut Ctx, paused: bool) -> Check {
    // ratv sends only rates that the app lists, and only with the rate command enabled.
    let oracle = oracle_mrp(ctx)?;
    if !oracle.accepts_rate(1.5) {
        return Err(Fail::skip(format!(
            "the app does not accept 1.5x, its speeds: {:?}",
            oracle.playback_speeds()
        )));
    }
    if paused {
        set_play_state(ctx, "PLAYING").await?;
    }
    let result = async {
        let how = set_device_rate(ctx, 1.5, SKIP_CHECK).await?;
        // Rate 1.5 is a playback speed, not a scan: PLAYING, not BUFFERING.
        let shown = wait_agree(
            ctx,
            Instant::now(),
            Duration::from_secs(5),
            |_| Duration::from_secs(2),
            NoOracle::Playing,
        )
        .await
        .map_err(|e| e.prefixed("at 1.5x"))?;
        ensure!(
            shown == "PLAYING",
            "state {shown} at 1.5x, expected PLAYING"
        );
        let mut notes = vec![format!("1.5x PLAYING ({how})")];
        match compare_oracle(ctx).map(|o| o.accepts_rate(2.0)) {
            Some(true) => {}
            Some(false) => {
                notes.push("2x not tested: the app does not accept 2x".to_owned());
                return Ok(notes);
            }
            None => {
                notes.push(format!("2x not tested: {NO_ORACLE_MRP}"));
                return Ok(notes);
            }
        }
        match set_device_rate(ctx, 2.0, "skip the 2x test").await {
            Ok(how) => {
                ctx.client.listen(3).await?;
                let device = compare_oracle(ctx).map(MrpView::playback_state);
                notes.push(format!(
                    "2x: driver {}, Apple TV {} ({how})",
                    mp_state(ctx),
                    device_text(device)
                ));
            }
            Err(e) if e.skip => notes.push(format!("2x not tested: {}", e.msg)),
            Err(e) => return Err(e),
        }
        Ok(notes)
    }
    .await;
    // Always go back to 1x, also after an error. The first error is returned. PLAY ends a speed
    // or a scan; ratv sends rate 1.0 only when the app lists other speeds.
    let reset = async {
        // Without MRP the second connection does not see the rate: PLAY is sent, and the note
        // says that 1x is not checked.
        let at_1x = compare_oracle(ctx)
            .and_then(MrpView::rate)
            .is_some_and(|r| same_rate(r, 1.0));
        let mut note = "back to 1x";
        if !at_1x {
            mp_command(ctx, "PLAY", json!({})).await?;
            let seen = match wait_rate(ctx, 1.0).await {
                Ok(seen) => Some(seen),
                Err(WaitError::Timeout(_)) => None,
                Err(WaitError::Other(e)) => return Err(e),
            };
            if seen == Some(Seen::NotCompared) {
                note = "1x not checked: the second connection has no MRP";
            } else if seen.is_none() {
                let rate = compare_oracle(ctx).and_then(MrpView::rate);
                let rate = rate.map_or_else(|| "unknown".to_owned(), |r| format!("{r}x"));
                let text = format!(
                    "The rate is still {rate} after PLAY. Choose 1x (normal speed) in the \
                         speed menu of the player on the TV."
                );
                let keys = Ask::Action {
                    done: "done",
                    skip: SKIP_CHECK,
                };
                let answer = ask(ctx, keys, &text).await?;
                if answer != Answer::Done {
                    let why = answer.not_done("not set (no input)");
                    return Err(Fail::skip(format!("the rate is not 1x, {why}")));
                }
                // If the owner's change on the TV did not work, it is not a driver fault.
                let seen = wait_rate(ctx, 1.0)
                    .await
                    .map_err(|e| e.skip_timeout(|msg| format!("set 1x on the TV: {msg}")))?;
                if seen == Seen::NotCompared {
                    return Err(Fail::skip(format!(
                        "1x set on the TV, not seen: {NO_ORACLE_MRP}"
                    )));
                }
            }
        }
        let mp = ctx.mp();
        ctx.client.wait_text(&mp, "state", 5, "PLAYING").await?;
        Ok(note)
    }
    .await;
    let notes = result?;
    let reset = reset?;
    Ok(notes.join(", ") + ", " + reset)
}

/// Longest time for the answer to a command that the app does not list. Nothing goes to the
/// Apple TV, so only the work of the driver and ratv counts. 500 ms is well under the 1 s that
/// ratv waits for the command list after the MRP connect, so such a wait fails the check. It is
/// also far under the 10 s command limit of the driver.
const REFUSE_LIMIT: Duration = Duration::from_millis(500);

/// Rate for the rate part of [`unlisted`]. The Apple TV app on tvOS 27.2.1 lists only scan
/// rates.
const UNLISTED_RATE: f32 = 1.5;

/// Media player commands and the MRP commands that the driver sends for them.
const MODE_COMMANDS: [(&str, ratv::mrp::Command); 2] = [
    ("shuffle", ratv::mrp::Command::ChangeShuffleMode),
    ("repeat", ratv::mrp::Command::ChangeRepeatMode),
];

/// Names of the [`MODE_COMMANDS`] that the app does not list. `None` if the app lists no
/// command: the driver then only logs that nothing plays.
fn unlisted_names(
    listed: impl Fn(ratv::mrp::Command) -> Option<bool>,
) -> Option<Vec<&'static str>> {
    let mut names = Vec::new();
    for (name, command) in MODE_COMMANDS {
        if !listed(command)? {
            names.push(name);
        }
    }
    Some(names)
}

/// Parameters of the media player command `name` that change the mode `before`, and the
/// parameters that set it back. Albums shuffle is set back as songs shuffle: the media player
/// has only on and off.
fn mode_params(name: &str, before: Modes) -> (Value, Value) {
    use ratv::mrp::{RepeatMode, ShuffleMode};
    if name == "shuffle" {
        let on = matches!(before.0, Some(ShuffleMode::Songs | ShuffleMode::Albums));
        (json!({ "shuffle": !on }), json!({ "shuffle": on }))
    } else {
        let now = match before.1 {
            Some(RepeatMode::All) => "ALL",
            Some(RepeatMode::One) => "ONE",
            _ => "OFF",
        };
        let other = if now == "OFF" { "ALL" } else { "OFF" };
        (json!({ "repeat": other }), json!({ "repeat": now }))
    }
}

/// Check the response to the media player command `name` that the app does not list: code 200,
/// in less than [`REFUSE_LIMIT`]. Returns the time in ms.
fn accepted(name: &str, response: &Value, took: Duration) -> Result<u128, Fail> {
    ensure!(
        response["code"] == 200,
        "{name}: code {}, {}, expected 200",
        response["code"],
        response["msg_data"]
    );
    ensure!(
        took < REFUSE_LIMIT,
        "{name} answered after {} ms, limit {} ms",
        took.as_millis(),
        REFUSE_LIMIT.as_millis()
    );
    Ok(took.as_millis())
}

/// Shuffle, repeat and a rate that the playing app does not list: the driver answers shuffle
/// and repeat with OK at once and logs that they are not run, ratv refuses the rate at once,
/// and nothing changes on the Apple TV.
pub async fn unlisted(ctx: &mut Ctx) -> Check {
    // The command list comes over MRP, so skip without it. `need_content` goes on without it.
    reopen_oracle(ctx).await?;
    let (names, state) = need_unlisted(ctx).await?;
    let mut notes = Vec::with_capacity(names.len() + 1);
    for name in names {
        notes.push(refused_mode(ctx, name).await?);
    }
    notes.push(unlisted_rate(ctx, state == "PAUSED").await?);
    Ok(notes.join(", "))
}

/// Wait for content whose app lists commands, but not shuffle or not repeat. Until then, ask the
/// owner to start a video in the Apple TV app, or skip. Returns the names of the
/// [`MODE_COMMANDS`] that the app does not list, and the state from [`stable_playback`].
async fn need_unlisted(ctx: &mut Ctx) -> Result<(Vec<&'static str>, String), Fail> {
    let mut keys = Ask::Action {
        done: "it plays",
        skip: SKIP_CHECK,
    };
    loop {
        need_content(ctx, Content::Playing, PlaybackSeen::Driver).await?;
        // The driver and the second connection agree on the play state.
        let state = stable_playback(ctx).await?;
        // Without MRP there is no command list, and another video does not help.
        let oracle = oracle_mrp(ctx)?;
        let names = unlisted_names(|c| oracle.listed(c));
        let why = match names {
            Some(names) if !names.is_empty() => return Ok((names, state)),
            Some(_) => "lists shuffle and repeat",
            None => "lists no commands",
        };
        let now = oracle.now_text().unwrap_or_else(|| "an item".to_owned());
        let reason = format!("{now}: the app {why}");
        let text = format!(
            "Now playing: {now}. The app {why}. Open a video in the Apple TV app, start it and \
             wait until it plays."
        );
        match ask(ctx, keys, &text).await? {
            Answer::Done => {}
            Answer::NoTerminal => return Err(Fail::skip(format!("{reason}, {NO_TERMINAL}"))),
            Answer::NoInput => return Err(Fail::skip(format!("{reason} (no input)"))),
            Answer::Skip | Answer::Yes | Answer::No => {
                return Err(Fail::skip(format!("{reason}, the owner skipped")));
            }
        }
        // Time for the new item to load.
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            let o = oracle_mrp(ctx)?;
            if unlisted_names(|c| o.listed(c)).is_some_and(|n| !n.is_empty()) {
                break;
            }
            ctx.client.listen_ms(500).await?;
        }
        keys = Ask::Action {
            done: "check again",
            skip: SKIP_CHECK,
        };
    }
}

/// Send the media player command `name` (shuffle or repeat) that the app does not list. The
/// driver must answer OK, see [`accepted`], log that the command is not run, and the modes on
/// the Apple TV must not change, see [`same_modes`]. On any other outcome, the old mode is sent
/// back.
async fn refused_mode(ctx: &mut Ctx, name: &'static str) -> Result<String, Fail> {
    let before = oracle_mrp(ctx)?.shuffle_repeat();
    let (params, restore) = mode_params(name, before);
    let mp = ctx.mp();
    let mark = ctx.driver.log_len();
    let outcome: Result<String, Fail> = async {
        let (response, took) = ctx
            .client
            .command("media_player", &mp, name, params)
            .await?;
        let ms = accepted(name, &response, took)?;
        let line = format!("not run: {APP_LACKS}{name}");
        wait_log(ctx, mark, &line, 3).await?;
        // Time for a mode change to show on the second connection.
        ctx.client.listen(1).await?;
        let after = oracle_mrp(ctx)?.shuffle_repeat();
        ensure!(
            same_modes(before, after),
            "{name}: the modes changed on the Apple TV: {before:?} -> {after:?}"
        );
        Ok(format!("{name} not run, OK in {ms} ms"))
    }
    .await;
    if outcome.is_err() {
        // An error of this set back is ignored, the first error is returned. The driver does
        // not run the old mode either if the app does not list the command.
        let _ = ctx.client.command("media_player", &mp, name, restore).await;
    }
    outcome
}

/// True if the modes are the same. An unknown mode counts as off, as on the driver, so a late
/// report of off is not a change.
fn same_modes(a: Modes, b: Modes) -> bool {
    use ratv::mrp::{RepeatMode, ShuffleMode};
    let off = |m: Modes| {
        (
            m.0.unwrap_or(ShuffleMode::Off),
            m.1.unwrap_or(RepeatMode::Off),
        )
    };
    off(a) == off(b)
}

/// True if both rates are known and not [`same_rate`]. A rate that is reported late is not
/// a change.
fn rate_changed(a: Option<f32>, b: Option<f32>) -> bool {
    matches!((a, b), (Some(a), Some(b)) if !same_rate(a, b))
}

/// Set [`UNLISTED_RATE`] through the second connection when the app does not list it. ratv must
/// refuse it in less than [`REFUSE_LIMIT`] with `NotListed(ChangePlaybackRate)`, and the rate on
/// the Apple TV must not change, see [`rate_changed`]. On any other outcome, the rate is set
/// back: PLAY, then PAUSE if `paused`. Returns a note, also when the app lists the rate and this
/// part does not run.
async fn unlisted_rate(ctx: &mut Ctx, paused: bool) -> Result<String, Fail> {
    let oracle = oracle_mrp(ctx)?;
    let rates = oracle.supported_rates();
    if oracle.accepts_rate(UNLISTED_RATE) {
        return Ok(format!(
            "rate not tested: the app lists {UNLISTED_RATE}x, its rates: {rates:?}"
        ));
    }
    let before = oracle.rate();
    let outcome: Result<String, Fail> = async {
        let start = Instant::now();
        let result = oracle_mrp(ctx)?.set_rate(UNLISTED_RATE).await;
        let took = start.elapsed();
        match result {
            Err(ratv::Error::NotListed(ratv::mrp::Command::ChangePlaybackRate)) => {}
            // The MRP connection of the second connection closed: not an error of the driver.
            Err(e) if e.is_closed() || matches!(e, ratv::Error::NotConnected(_)) => {
                return Err(Fail::skip(NO_ORACLE_MRP));
            }
            Ok(()) => {
                return Err(Fail::new(format!(
                    "rate {UNLISTED_RATE}x was sent, the app lists {rates:?}"
                )));
            }
            Err(e) => {
                return Err(Fail::new(format!(
                    "rate {UNLISTED_RATE}x: {e}, expected NotListed(ChangePlaybackRate)"
                )));
            }
        }
        ensure!(
            took < REFUSE_LIMIT,
            "rate {UNLISTED_RATE}x refused after {} ms, limit {} ms",
            took.as_millis(),
            REFUSE_LIMIT.as_millis()
        );
        // Time for a rate change to show on the second connection.
        ctx.client.listen(1).await?;
        let after = oracle_mrp(ctx)?.rate();
        ensure!(
            !rate_changed(before, after),
            "rate {UNLISTED_RATE}x refused, but the rate changed: {before:?} -> {after:?}"
        );
        Ok(format!(
            "rate {UNLISTED_RATE}x refused in {} ms (listed: {rates:?})",
            took.as_millis()
        ))
    }
    .await;
    if outcome.is_err() {
        // Errors of this set back are ignored, the first error is returned. PLAY ends any rate.
        let _ = mp_command(ctx, "PLAY", json!({})).await;
        let _ = wait_rate(ctx, 1.0).await;
        if paused {
            let _ = set_play_state(ctx, "PAUSED").await;
        }
    }
    outcome
}

/// Driver log text when the features of the media player change.
const FEATURES_LINE: &str = "] media player features: ";

/// Longest wait in seconds until the media player lists the features that the second connection
/// shows.
const FEATURES_SECS: u64 = 5;

/// [`FEATURES_SECS`] after a wake: the driver connects again first.
const FEATURES_WAKE_SECS: u64 = 20;

/// The media player features that follow the Apple TV (ADR 0035).
const FOLLOWED: [&str; 7] = [
    "volume",
    "volume_up_down",
    "mute_toggle",
    "mute",
    "unmute",
    "shuffle",
    "repeat",
];

/// Whether the media player must list each of [`FOLLOWED`], in that order, from the values of
/// the second connection: the volume control `available`, the volume capabilities `caps`, and
/// whether the app lists shuffle and repeat (`None` without a command list). `None` for a feature
/// whose value is not known: the driver then keeps the feature as it was.
fn expected_features(
    available: Option<bool>,
    caps: Option<VolumeCapabilities>,
    shuffle: Option<bool>,
    repeat: Option<bool>,
) -> [Option<bool>; 7] {
    let with = |flag: VolumeCapabilities| match available {
        Some(true) => caps.map(|c| c.contains(flag)),
        other => other,
    };
    let mute = with(VolumeCapabilities::MUTE);
    [
        with(VolumeCapabilities::ABSOLUTE),
        available,
        available,
        mute,
        mute,
        shuffle,
        repeat,
    ]
}

/// The features of [`FOLLOWED`] that `listed` has or lacks against `expected`, and the features
/// that are not compared because their value is not known.
fn feature_mismatches(
    expected: &[Option<bool>; 7],
    listed: &[String],
) -> (Vec<String>, Vec<&'static str>) {
    let mut wrong = Vec::new();
    let mut unknown = Vec::new();
    for (name, want) in FOLLOWED.into_iter().zip(expected) {
        let has = listed.iter().any(|f| f == name);
        match *want {
            None => unknown.push(name),
            Some(want) if want != has => {
                let how = if has { "listed" } else { "missing" };
                wrong.push(format!("{name} {how}"));
            }
            Some(_) => {}
        }
    }
    (wrong, unknown)
}

/// The features of [`FOLLOWED`] that `listed` has.
fn followed(listed: &[String]) -> Vec<&'static str> {
    FOLLOWED
        .into_iter()
        .filter(|name| listed.iter().any(|f| f == name))
        .collect()
}

/// The features of the media player in the entity list of the driver.
async fn mp_features(ctx: &mut Ctx) -> Result<Vec<String>, Fail> {
    let mp = ctx.mp();
    let list = entity_list(ctx).await?;
    let entity = list.iter().find(|e| e["entity_id"] == mp.as_str());
    let entity = entity.ok_or_else(|| Fail::new("no media player entity"))?;
    Ok(strings(&entity["features"]))
}

/// What [`features`] keeps while it runs.
struct FeatureWatch {
    p: Probe,
    /// A second Remote connection that gets the `entity_available` events.
    hear: Client,
    /// The features of [`FOLLOWED`] in the last definition.
    last: Vec<&'static str>,
    /// The number of media player definitions per item, by the title that the driver showed
    /// when the definition was read.
    per_item: Vec<(String, usize)>,
}

impl FeatureWatch {
    /// Read the media player definitions that came, log each change of the features with its
    /// receive time, and count it for the item that the driver shows.
    async fn read(&mut self, ctx: &Ctx) -> Result<(), Fail> {
        self.hear.listen_ms(50).await?;
        let mp = ctx.mp();
        let title = ctx.client.text(&mp, "media_title");
        for (at, def) in self.hear.take_definitions() {
            if def["entity_id"] != mp.as_str() {
                continue;
            }
            let now = followed(&strings(&def["features"]));
            let added: Vec<_> = now.iter().filter(|f| !self.last.contains(f)).collect();
            let removed: Vec<_> = self.last.iter().filter(|f| !now.contains(f)).collect();
            self.p.note_at(
                at,
                format!("definition for {title:?}: added {added:?}, removed {removed:?}"),
            );
            self.last = now;
            match self.per_item.last_mut() {
                Some((t, n)) if *t == title => *n += 1,
                _ => self.per_item.push((title.clone(), 1)),
            }
        }
        Ok(())
    }
}

/// Wait up to `secs` until the media player lists the features that the second connection
/// shows, see [`expected_features`]. Returns a note. Without MRP of the second connection
/// nothing is compared.
async fn features_match(
    ctx: &mut Ctx,
    w: &mut FeatureWatch,
    label: &str,
    secs: u64,
) -> Result<String, Fail> {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        w.read(ctx).await?;
        let listed = mp_features(ctx).await?;
        let Some(o) = compare_oracle(ctx) else {
            return Ok(format!("{label}: not compared, {NO_ORACLE_MRP}"));
        };
        let volume = o.volume();
        let expected = expected_features(
            volume.as_ref().and_then(|v| v.available),
            volume.as_ref().and_then(|v| v.capabilities),
            o.listed(Command::ChangeShuffleMode),
            o.listed(Command::ChangeRepeatMode),
        );
        let (wrong, unknown) = feature_mismatches(&expected, &listed);
        let unknown = if unknown.is_empty() {
            String::new()
        } else {
            format!(", not compared (value not known): {}", unknown.join(", "))
        };
        if wrong.is_empty() {
            w.p.note(format!(
                "{label}: the media player lists {:?}{unknown}",
                followed(&listed)
            ));
            return Ok(format!("{label}: features match{unknown}"));
        }
        if Instant::now() >= deadline {
            return Err(Fail::new(format!(
                "{label}: {} after {secs} s{unknown}; the media player lists {:?}; second \
                 connection: {}, shuffle listed {:?}, repeat listed {:?}",
                wrong.join(", "),
                followed(&listed),
                volume_text(ctx),
                expected[5],
                expected[6]
            )));
        }
        ctx.client.listen_ms(500).await?;
    }
}

/// The volume, mute, shuffle and repeat features of the media player follow what the Apple TV
/// reports (ADR 0035). The step compares them with the volume state and the command list of the
/// second connection at the start, after a `next` and, without `--no-power`, after a sleep and a
/// wake that it sends. A second Remote connection gets the new definitions: the step logs each
/// one with its time and counts them per item.
pub async fn features(ctx: &mut Ctx) -> Check {
    // The command list and the volume come over MRP.
    reopen_oracle(ctx).await?;
    need_content(ctx, Content::Playing, PlaybackSeen::Driver).await?;
    need_next(ctx).await?;
    let before = driver_log(&ctx.driver, ctx.driver.log_start()).count(&[FEATURES_LINE]);
    let mark = ctx.driver.log_len();
    let p = Probe {
        name: "features",
        start: Instant::now(),
        lines: Vec::new(),
    };
    let hear = Client::connect_with_types(ctx.driver.addr(), HEARING_TYPES).await?;
    let last = followed(&mp_features(ctx).await?);
    let mut w = FeatureWatch {
        p,
        hear,
        last,
        per_item: Vec::new(),
    };
    let result = features_steps(ctx, &mut w).await;
    let read = w.read(ctx).await;
    w.hear.close().await;
    let in_step = driver_log(&ctx.driver, mark).count(&[FEATURES_LINE]);
    let counts: Vec<String> = w
        .per_item
        .iter()
        .map(|(title, n)| format!("{title:?} {n}"))
        .collect();
    ctx.notes.push(format!(
        "media player definitions per item: [{}]; driver feature lines: {before} before the \
         step, {in_step} in it; {}",
        counts.join(", "),
        w.p.lines.join("; ")
    ));
    let note = result?;
    read?;
    Ok(note)
}

/// The part of [`features`] after the second Remote connection is open.
async fn features_steps(ctx: &mut Ctx, w: &mut FeatureWatch) -> Check {
    let mut notes = Vec::with_capacity(3);
    notes.push(features_match(ctx, w, "start", FEATURES_SECS).await?);
    let mp = ctx.mp();
    let title = ctx.client.text(&mp, "media_title");
    // The app name is the title without a media title.
    let app = ctx.client.text(&mp, "source");
    w.p.note("next sent".to_owned());
    mp_command(ctx, "next", json!({})).await?;
    w.p.note("next answered".to_owned());
    let new_title = |v: &Value| {
        v.as_str()
            .is_some_and(|t| !t.is_empty() && t != title && t != app)
    };
    if ctx
        .client
        .wait_attr(&mp, "media_title", NEXT_ITEM_SECS, new_title)
        .await
        .is_err()
    {
        return Err(Fail::skip(format!(
            "no new title {NEXT_ITEM_SECS} s after next, title {title:?}: the app may have no \
             next item"
        )));
    }
    w.p.note(format!(
        "new title {:?}",
        ctx.client.text(&mp, "media_title")
    ));
    notes.push(features_match(ctx, w, "after next", FEATURES_SECS).await?);
    if ctx.opt.no_power {
        notes.push("sleep and wake not tested: --no-power".to_owned());
        return Ok(notes.join(", "));
    }
    if !oracle(ctx)?.has_companion() {
        notes.push(
            "sleep and wake not tested: the second connection has no Companion, so the sleep \
             is not seen"
                .to_owned(),
        );
        return Ok(notes.join(", "));
    }
    w.p.note("off sent".to_owned());
    mp_command(ctx, "off", json!({})).await?;
    ctx.client.wait_text(&mp, "state", 15, "OFF").await?;
    let asleep = wait_asleep(ctx).await?;
    w.read(ctx).await?;
    // Asleep, the driver can have no MRP, so its features keep: only logged.
    let listed = followed(&mp_features(ctx).await?);
    w.p.note(format!(
        "asleep {asleep} ms after off, the media player lists {listed:?}"
    ));
    w.p.note("on sent".to_owned());
    mp_command(ctx, "on", json!({})).await?;
    ctx.client
        .wait_attr(&mp, "state", ON_STATE_SECS, is_on_state)
        .await?;
    w.p.note("the driver shows the Apple TV on".to_owned());
    if let Err(e) = reopen_oracle(ctx).await {
        if !e.skip {
            return Err(e);
        }
        notes.push(format!("after the wake: {e}"));
    }
    notes.push(features_match(ctx, w, "after the wake", FEATURES_WAKE_SECS).await?);
    Ok(notes.join(", "))
}

/// Driver log line when the Apple TV reports a new screen.
const SCREEN_CHANGED: &str = "screen changed";
/// Driver log text of the read after a screen change.
const SCREEN_READ: &str = "the screen changed: reading the state again";

/// HOME while an app plays clears now playing on the driver, or the Apple TV stops the app.
/// When the Apple TV keeps the media controls of the app, the driver reads the state again and
/// must show what a new second connection shows.
pub async fn home_playing(ctx: &mut Ctx) -> Check {
    need_content(ctx, Content::Playing, PlaybackSeen::Driver).await?;
    let before = stable_playback(ctx).await?;
    let mp = ctx.mp();
    if ctx.client.text(&mp, "source").is_empty() {
        return Err(Fail::skip("the driver shows no app"));
    }
    // The app to open again after HOME, not the item that now playing shows after it.
    let app_before = ctx.client.text(&mp, "source");
    let title_before = media_title(&ctx.client, &mp);
    let mark = ctx.driver.log_len();
    let start = Instant::now();
    press(ctx, "HOME").await?;
    let result = async {
        // The Apple TV can also stop the app: then now playing shows another app or nothing,
        // and the driver has nothing to clear.
        // Without a title before HOME, another item cannot be told apart: only the clear counts.
        let left_app = |ctx: &Ctx| {
            let source = ctx.client.text(&mp, "source");
            let title = media_title(&ctx.client, &mp);
            !title_before.is_empty()
                && mp_state(ctx) != "PLAYING"
                && (source.is_empty()
                    || title.is_empty()
                    || source != app_before
                    || title != title_before)
        };
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut tail = LogTail::new(mark);
        let cleared_by_driver = loop {
            if tail.read(&ctx.driver).contains(HOME_CLEAR) {
                break true;
            }
            if left_app(ctx) {
                break false;
            }
            if Instant::now() >= deadline {
                break true;
            }
            ctx.client.listen_ms(200).await?;
        };
        if !cleared_by_driver {
            let shown = mp_state(ctx);
            let stopped = if let Some(o) = compare_oracle(ctx) {
                ensure!(
                    o.playback_state() != Some(PlaybackState::Playing),
                    "the Apple TV plays on the Home Screen"
                );
                format!("the Apple TV stopped {app_before} ({title_before:?})")
            } else {
                format!(
                    "the driver left {app_before} ({title_before:?}), the Apple TV is not \
                     compared"
                )
            };
            return Ok(format!(
                "{stopped} {} ms after HOME, driver shows {:?} / {:?}, state {shown}",
                start.elapsed().as_millis(),
                ctx.client.text(&mp, "source"),
                ctx.client.text(&mp, "media_title")
            ));
        }
        if !driver_log(&ctx.driver, mark).contains(HOME_CLEAR) {
            // An app that plays audio in the background keeps playing on the Home Screen.
            let plays = compare_oracle(ctx)
                .is_some_and(|o| o.playback_state() == Some(PlaybackState::Playing));
            if plays {
                return Err(Fail::skip("the app keeps playing on the Home Screen"));
            }
            // The Apple TV can keep the media controls of a paused app after Home. The driver
            // then reads the state again and shows what the Apple TV has.
            if ctx.oracle.is_some() && driver_log(&ctx.driver, mark).contains(SCREEN_READ) {
                reconnect_oracle(ctx).await?;
                verify(ctx, 10)
                    .await
                    .map_err(|e| Fail::new(format!("{} (with a new second connection)", e.msg)))?
                    .note_only();
                return Ok(format!(
                    "no Home Screen clear, the driver read the state again and shows {:?} / \
                     {:?}, state {}, as a new second connection",
                    ctx.client.text(&mp, "source"),
                    ctx.client.text(&mp, "media_title"),
                    mp_state(ctx)
                ));
            }
            // The comma leaves out the line of the read, which has the same words.
            if !driver_log(&ctx.driver, mark).contains(&format!("{SCREEN_CHANGED}, ")) {
                return Err(Fail::skip(
                    "HOME did not reach the Home Screen: the driver logged no screen change",
                ));
            }
            // With a second connection whose MRP is closed, it is not known if the app keeps
            // playing, which would be a skip: so this is a skip too. A run without any second
            // connection compares nothing with the Apple TV from its start, as the `states`
            // result says, and a missing Home Screen clear must still show as a failure there.
            if ctx.oracle.is_some() && !has_mrp(ctx) {
                return Err(Fail::skip(format!(
                    "no Home Screen clear in 10 s and the driver still shows {app_before}, \
                     driver state {}. It is not known if the app keeps playing: {NO_ORACLE_MRP}",
                    mp_state(ctx)
                )));
            }
            let device = compare_oracle(ctx).map(MrpView::playback_state);
            return Err(Fail::new(format!(
                "no Home Screen clear in 10 s and the driver still shows {app_before}, driver \
                 state {}, Apple TV {}",
                mp_state(ctx),
                device_text(device)
            )));
        }
        let seen = start.elapsed().as_millis();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let left = item_left(ctx, &mp);
            if left.is_empty() {
                break;
            }
            ensure!(
                Instant::now() < deadline,
                "5 s after the Home Screen clear the driver shows {}",
                left.join(", ")
            );
            ctx.client.listen_ms(200).await?;
        }
        let shown = mp_state(ctx);
        ensure!(
            shown != "PLAYING",
            "driver state PLAYING on the Home Screen"
        );
        if let Some(o) = compare_oracle(ctx) {
            ensure!(
                o.playback_state() != Some(PlaybackState::Playing),
                "the Apple TV plays on the Home Screen"
            );
        }
        Ok(format!(
            "Home Screen clear {seen} ms after HOME, state {shown}"
        ))
    }
    .await;
    open_again(ctx, app_before, &before, result).await
}

/// The item fields that the driver still shows, as `name "value"`. Empty if source, title and
/// image are cleared.
fn item_left(ctx: &Ctx, mp: &str) -> Vec<String> {
    ["source", "media_title", "media_image_url"]
        .into_iter()
        .filter(|a| !cleared(ctx.client.attr(mp, a)))
        .map(|a| format!("{a} {:?}", ctx.client.text(mp, a)))
        .collect()
}

/// Open `app` again and set the play state `state`, for the later checks. Runs also after an
/// error of the check. Returns `result` with a note on the reopen added. A FAIL of `result`
/// comes first; a failed reopen is added to its text. A skip of `result` becomes a FAIL if the
/// reopen fails, else it stays as it is, with no note. If `result` is OK, a skip of the reopen is
/// only a note and a failed reopen is a FAIL.
async fn open_again(ctx: &mut Ctx, app: String, state: &str, result: Check) -> Check {
    let back = match bring_to_front(ctx, true, Some(app)).await {
        Ok(_) if mp_state(ctx) != state => set_play_state(ctx, state)
            .await
            .map(|()| "app open again")
            .map_err(|e| Fail {
                msg: format!("play state not restored: {}", e.msg),
                skip: e.skip,
            }),
        Ok(_) => Ok("app open again"),
        Err(e) => Err(Fail {
            msg: format!("app not open again: {}", e.msg),
            skip: e.skip,
        }),
    };
    let note = match result {
        Err(e) => {
            let join = if e.skip { "but" } else { "and" };
            return match back {
                Err(b) if !b.skip => Err(Fail::new(format!("{}, {join} {}", e.msg, b.msg))),
                _ => Err(e),
            };
        }
        Ok(note) => note,
    };
    match back {
        Ok(back) => Ok(format!("{note}, {back}")),
        Err(e) if e.skip => Ok(format!("{note}, {}", e.msg)),
        Err(e) => Err(Fail::new(format!("{note}, but {}", e.msg))),
    }
}

/// After a wake onto the Home Screen, the driver shows no old paused item. The video is paused
/// and HOME is pressed, so the Apple TV keeps the paused item in now playing.
pub async fn wake_home(ctx: &mut Ctx) -> Check {
    need_content(ctx, Content::Playing, PlaybackSeen::Driver).await?;
    let before = stable_playback(ctx).await?;
    let mp = ctx.mp();
    let app = ctx.client.text(&mp, "source");
    if app.is_empty() {
        return Err(Fail::skip("the driver shows no app"));
    }
    let result = wake_home_steps(ctx).await;
    open_again(ctx, app, &before, result).await
}

/// The part of [`wake_home`] after the content check. When it gets past HOME, it leaves the Apple
/// TV on the Home Screen.
async fn wake_home_steps(ctx: &mut Ctx) -> Check {
    ensure_playing(ctx).await?;
    set_play_state(ctx, "PAUSED").await?;
    let mp = ctx.mp();
    if no_media_title(&ctx.client, &mp) && cleared(ctx.client.attr(&mp, "media_image_url")) {
        return Err(Fail::skip(
            "the driver shows no title and no image before HOME",
        ));
    }
    let mark = ctx.driver.log_len();
    press(ctx, "HOME").await?;
    let home = wait_home(ctx, mark).await?;
    remote_sleep(ctx).await?;
    let mark = ctx.driver.log_len();
    ctx.client.send_event("exit_standby").await?;
    let start = Instant::now();
    let took = wait_joined(ctx, mark, start, 15).await?;
    // The driver keeps the entity states over the standby. Read them again, so only what the
    // driver shows after the connect counts, not the cache of this client.
    ctx.client.forget_states();
    ctx.client.refresh_states().await?;
    // The driver clears the item 1.5 s after the connect, and again after an MRP join that shows
    // the item again. The states can show cleared from before the standby, so after a Home Screen
    // check at the connect the log after the wake must also have a clear that did not end.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut tail = LogTail::new(mark);
    loop {
        home_screen_or_skip(ctx)?;
        let left = item_left(ctx, &mp);
        let log = tail.read(&ctx.driver);
        let ended = clear_ended(log);
        let clear_missing = log.contains(NO_PLAYER_CHECK)
            && (!(log.contains(HOME_CLEAR) || log.contains(WAKE_CLEAR)) || ended);
        if left.is_empty() && !clear_missing {
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "old item after the wake onto the Home Screen: {}",
            if left.is_empty() && ended {
                "the driver log shows that the Home Screen clear after the wake ended, and no new \
                 clear after it"
                    .to_owned()
            } else if left.is_empty() {
                "5 s after the full connect the driver log has the Home Screen check at the \
                 connect but no clear after the wake"
                    .to_owned()
            } else if ended {
                format!(
                    "the driver shows {} again and does not clear it",
                    left.join(", ")
                )
            } else {
                format!(
                    "5 s after the full connect the driver shows {}{}",
                    left.join(", "),
                    no_check_note(ctx, mark)
                )
            }
        );
        ctx.client.listen_ms(200).await?;
    }
    let cleared_ms = start.elapsed().as_millis();
    // The item must stay cleared. A late MRP join can show it again until the next Home Screen
    // check clears it 1.5 s later, so a short show is accepted. After 5 s, wait up to 2.5 s more
    // until the item is cleared and each show has a later clear.
    let deadline = Instant::now() + Duration::from_secs(5);
    let last = deadline + Duration::from_millis(2500);
    loop {
        ctx.client.listen_ms(200).await?;
        home_screen_or_skip(ctx)?;
        let shown_again = clear_ended(tail.read(&ctx.driver));
        let left = item_left(ctx, &mp);
        let now = Instant::now();
        if now >= deadline && !shown_again && left.is_empty() {
            break;
        }
        ensure!(
            now < last,
            "old item after the wake onto the Home Screen: {}",
            if left.is_empty() {
                "the driver log shows that the Home Screen clear ended, and no new clear after \
                 it"
                .to_owned()
            } else if shown_again {
                format!(
                    "the driver shows {} again and does not clear it",
                    left.join(", ")
                )
            } else {
                format!(
                    "the driver shows {} again{}",
                    left.join(", "),
                    no_check_note(ctx, mark)
                )
            }
        );
    }
    let checked = if driver_log(&ctx.driver, mark).contains(NO_PLAYER_CHECK) {
        "Home Screen check at the connect"
    } else {
        "no Home Screen check at the connect"
    };
    Ok(format!(
        "{home}, connected after {took} ms, no old item {cleared_ms} ms after exit_standby, \
         {checked}"
    ))
}

/// Skips if the second connection shows that the Apple TV left the Home Screen, plays, or gives
/// no media control flags. Without a second connection it does not skip.
fn home_screen_or_skip(ctx: &Ctx) -> Result<(), Fail> {
    match ctx.oracle.as_ref() {
        Some(o) if !o.home_screen() => Err(Fail::skip(format!(
            "the Apple TV left the Home Screen, plays again, or gives no media control flags \
             after the wake (media control flags {})",
            flags_text(o)
        ))),
        _ => Ok(()),
    }
}

/// The media control flags of the second connection as `0x..`, or `none`.
fn flags_text(oracle: &Oracle) -> String {
    oracle
        .media_flags()
        .map_or_else(|| "none".to_owned(), |f| format!("{f:#x}"))
}

/// True if the last Home Screen or wake clear in `log` ended (now playing again, or the
/// connection closed) and no new clear came after that. Also true for an end line without a
/// clear before it.
fn clear_ended(log: &DriverLog) -> bool {
    log.last_with(&[HOME_LEFT, HOME_CLOSED]) > log.last_with(&[HOME_CLEAR, WAKE_CLEAR])
}

/// Wait up to 10 s after HOME until the driver clears now playing or the second connection
/// shows the Home Screen. Skips if the Apple TV does not reach the Home Screen, plays on it, or
/// has no item left. Returns a note.
async fn wait_home(ctx: &mut Ctx, mark: LogMark) -> Result<String, Fail> {
    let start = Instant::now();
    let deadline = start + Duration::from_secs(10);
    let mut tail = LogTail::new(mark);
    loop {
        let clear = tail.read(&ctx.driver).contains(HOME_CLEAR);
        if clear || ctx.oracle.as_ref().is_some_and(Oracle::home_screen) {
            break;
        }
        if Instant::now() >= deadline {
            let plays = compare_oracle(ctx)
                .is_some_and(|o| o.playback_state() == Some(PlaybackState::Playing));
            return Err(Fail::skip(match ctx.oracle.as_ref() {
                _ if plays => "the app plays on the Home Screen".to_owned(),
                Some(o) if !o.has_mrp() => format!(
                    "no Home Screen 10 s after HOME: no clear in the driver log and no Home \
                     Screen on the second connection (media control flags {}). It is not known \
                     if the app plays: {NO_ORACLE_MRP}",
                    flags_text(o)
                ),
                Some(o) => format!(
                    "no Home Screen 10 s after HOME: no clear in the driver log and no Home \
                     Screen on the second connection (media control flags {})",
                    flags_text(o)
                ),
                None => "no Home Screen 10 s after HOME: no clear in the driver log".to_owned(),
            }));
        }
        ctx.client.listen_ms(200).await?;
    }
    let seen = start.elapsed().as_millis();
    // An app can drop its item a short time after HOME.
    ctx.client.listen(2).await?;
    let Some(oracle) = ctx.oracle.as_ref() else {
        return Ok(format!("Home Screen clear {seen} ms after HOME"));
    };
    match oracle.mrp().map(MrpView::has_item) {
        Some(true) => Ok(format!(
            "Home Screen {seen} ms after HOME with the paused item"
        )),
        Some(false) => Err(Fail::skip(
            "the app removed its item on HOME: no old item is left to test",
        )),
        None => Ok(format!(
            "Home Screen {seen} ms after HOME, item not known: {NO_ORACLE_MRP}"
        )),
    }
}

/// Driver log line when the Apple TV wakes and the driver reads now playing again.
const WOKE_READ_AGAIN: &str = "the Apple TV woke: reading the state again";

/// Longest wait in s until the second connection shows the Apple TV asleep after `off`.
const SLEEP_SECS: u64 = 180;

/// Time in s that the wake clear must hold after the title is cleared.
const WAKE_HOLD_SECS: u64 = 3;

/// A paused video, then `off` until the Apple TV sleeps, then `on`. The driver sees the wake on
/// the same Companion connection: it clears the paused item, reads the state again, and the
/// title stays cleared. PLAY brings the item back. Then the video is paused and HOME is pressed:
/// with nothing playing on the Home Screen, artist and album are empty. Skips with `--no-power`,
/// without the Companion connection of the second connection, which shows the sleep, and when
/// the Apple TV removed the paused item before the wake.
pub async fn sleep_clear(ctx: &mut Ctx) -> Check {
    if ctx.opt.no_power {
        return Err(Fail::skip("--no-power"));
    }
    need_content(ctx, Content::Playing, PlaybackSeen::Driver).await?;
    if !oracle(ctx)?.has_companion() {
        return Err(Fail::skip(
            "the second connection has no Companion: the sleep of the Apple TV is not seen",
        ));
    }
    let before = stable_playback(ctx).await?;
    let mp = ctx.mp();
    let app = ctx.client.text(&mp, "source");
    if app.is_empty() {
        return Err(Fail::skip("the driver shows no app"));
    }
    let result = sleep_clear_steps(ctx).await;
    open_again(ctx, app, &before, result).await
}

/// The part of [`sleep_clear`] after the content check. It leaves the Apple TV on the Home
/// Screen when it gets past HOME.
async fn sleep_clear_steps(ctx: &mut Ctx) -> Check {
    ensure_playing(ctx).await?;
    set_play_state(ctx, "PAUSED").await?;
    let mp = ctx.mp();
    let title = media_title(&ctx.client, &mp);
    if title.is_empty() {
        return Err(Fail::skip("the driver shows no title before the sleep"));
    }
    let sleep_mark = ctx.driver.log_len();
    mp_command(ctx, "off", json!({})).await?;
    ctx.client.wait_text(&mp, "state", 15, "OFF").await?;
    let asleep = wait_asleep(ctx).await?;
    let mark = ctx.driver.log_len();
    mp_command(ctx, "on", json!({})).await?;
    ctx.client
        .wait_attr(&mp, "state", ON_STATE_SECS, is_on_state)
        .await?;
    let start = Instant::now();
    if let Err(e) = wait_log(ctx, mark, WAKE_CLEAR, 10).await {
        let closed = driver_log(&ctx.driver, sleep_mark)
            .lines_with(&CLOSED[..2])
            .join(" | ");
        if !closed.is_empty() {
            return Err(Fail::skip(format!(
                "the Companion connection of the driver closed during the sleep, so the wake \
                 is not on the same connection: {closed}"
            )));
        }
        if compare_oracle(ctx).is_some_and(|o| o.playback_state() == Some(PlaybackState::Playing)) {
            return Err(Fail::skip("the item plays after the wake"));
        }
        // tvOS can remove the paused item during the sleep. Then the wake has nothing to clear.
        if wait_log(ctx, mark, WOKE_READ_AGAIN, 10).await.is_ok()
            && no_media_title(&ctx.client, &mp)
        {
            return Err(Fail::skip(
                "the Apple TV removed the paused item before the wake: no old item is left to clear",
            ));
        }
        return Err(e);
    }
    wait_log(ctx, mark, WOKE_READ_AGAIN, 10).await?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !no_media_title(&ctx.client, &mp) {
        ensure!(
            Instant::now() < deadline,
            "{mp} media_title: no clear in 5 s, last: {:?}",
            ctx.client.text(&mp, "media_title")
        );
        ctx.client.listen_ms(200).await?;
    }
    let cleared_ms = start.elapsed().as_millis();
    // The answers of the state read and an MRP join must not show the paused item again.
    let hold = Instant::now() + Duration::from_secs(WAKE_HOLD_SECS);
    while Instant::now() < hold {
        ctx.client.listen_ms(200).await?;
        ensure!(
            no_media_title(&ctx.client, &mp),
            "the driver shows {:?} again after the wake clear",
            ctx.client.text(&mp, "media_title")
        );
    }
    let start = Instant::now();
    mp_command(ctx, "PLAY", json!({})).await?;
    ctx.client
        .wait_text(&mp, "media_title", 15, &title)
        .await
        .map_err(|e| Fail::new(format!("PLAY after the wake clear: {}", e.msg)))?;
    let back = start.elapsed().as_millis();
    let home = home_artist_album(ctx).await?;
    Ok(format!(
        "Apple TV said asleep {asleep} ms after off, {title:?} cleared {cleared_ms} ms after the wake and \
         stayed cleared {WAKE_HOLD_SECS} s, back {back} ms after PLAY, {home}"
    ))
}

/// Wait until the second connection shows the Apple TV asleep. Returns the ms of the wait.
async fn wait_asleep(ctx: &mut Ctx) -> Result<u128, Fail> {
    crate::out(format_args!(
        "  Waits up to {SLEEP_SECS} s until the second connection shows the Apple TV asleep."
    ));
    let start = Instant::now();
    let deadline = start + Duration::from_secs(SLEEP_SECS);
    while oracle(ctx)?.power().await? != AttentionState::Asleep {
        ensure!(
            Instant::now() < deadline,
            "the Apple TV is not asleep {SLEEP_SECS} s after off"
        );
        ctx.client.listen_ms(1000).await?;
    }
    Ok(start.elapsed().as_millis())
}

/// Pause, press HOME and wait until the Home Screen shows with nothing playing. Then the driver
/// must show no artist and no album within 5 s. Skips if the Home Screen does not show in 10 s.
/// Returns a note.
async fn home_artist_album(ctx: &mut Ctx) -> Result<String, Fail> {
    let mp = ctx.mp();
    let artist = ctx.client.text(&mp, "media_artist");
    let album = ctx.client.text(&mp, "media_album");
    set_play_state(ctx, "PAUSED").await?;
    let mark = ctx.driver.log_len();
    press(ctx, "HOME").await?;
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut tail = LogTail::new(mark);
    loop {
        let clear = tail.read(&ctx.driver).contains(HOME_CLEAR);
        if clear || ctx.oracle.as_ref().is_some_and(Oracle::home_screen) {
            break;
        }
        if Instant::now() >= deadline {
            return Err(Fail::skip(format!(
                "no Home Screen 10 s after HOME: no clear in the driver log and no Home Screen \
                 on the second connection (media control flags {})",
                ctx.oracle
                    .as_ref()
                    .map_or_else(|| "none".to_owned(), flags_text)
            )));
        }
        ctx.client.listen_ms(200).await?;
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let left: Vec<String> = ["media_artist", "media_album"]
            .into_iter()
            .filter(|a| !cleared(ctx.client.attr(&mp, a)))
            .map(|a| format!("{a} {:?}", ctx.client.text(&mp, a)))
            .collect();
        if left.is_empty() {
            break;
        }
        ensure!(
            Instant::now() < deadline,
            "5 s after the Home Screen the driver shows {}",
            left.join(", ")
        );
        ctx.client.listen_ms(200).await?;
    }
    Ok(format!(
        "Home Screen: artist and album empty (before HOME {artist:?} / {album:?})"
    ))
}

/// Bundle id of the Music app.
const MUSIC: &str = "com.apple.TVMusic";

/// HOME while an app plays: the driver must show no source and the second connection, which
/// stays open, must not keep an app without a title. Then the Music app opens and plays through
/// the driver; if it does not play, that part is a skip in the note. At the end it pauses and
/// presses HOME.
pub async fn home_source(ctx: &mut Ctx) -> Check {
    need_content(ctx, Content::Playing, PlaybackSeen::Driver).await?;
    ensure_playing(ctx).await?;
    let mp = ctx.mp();
    let app = ctx.client.text(&mp, "source");
    if app.is_empty() {
        return Err(Fail::skip("the driver shows no app"));
    }
    let result = home_source_steps(ctx, &mp, &app).await;
    let end = async {
        if mp_state(ctx) == "PLAYING" {
            set_play_state(ctx, "PAUSED").await?;
        }
        press(ctx, "HOME").await
    }
    .await;
    match (result, end) {
        (Ok(note), Err(e)) => Err(Fail::new(format!("{note}, but at the end: {}", e.msg))),
        (result, _) => result,
    }
}

/// The part of [`home_source`] after the content check.
async fn home_source_steps(ctx: &mut Ctx, mp: &str, app: &str) -> Check {
    let start = Instant::now();
    press(ctx, "HOME").await?;
    let deadline = start + Duration::from_secs(10);
    loop {
        let source = ctx.client.text(mp, "source");
        let state = mp_state(ctx);
        let driver_clear = source.is_empty() && state != "PLAYING";
        let kept = no_title_app(ctx);
        if driver_clear && kept.is_none() {
            break;
        }
        if Instant::now() >= deadline {
            if compare_oracle(ctx)
                .is_some_and(|o| o.playback_state() == Some(PlaybackState::Playing))
            {
                return Err(Fail::skip(format!(
                    "{app} keeps playing on the Home Screen"
                )));
            }
            // Some apps pause on HOME and keep their item. The driver then shows it, as the
            // second connection does.
            if let Some(o) = compare_oracle(ctx)
                && o.now_playing()
                    .title
                    .as_deref()
                    .is_some_and(|t| !t.is_empty())
                && o.app_text().as_deref() == Some(source.as_str())
            {
                return Err(Fail::skip(format!(
                    "{app} keeps a paused item on the Home Screen, as on the second connection; \
                     use an app that stops on HOME"
                )));
            }
            ensure!(
                driver_clear,
                "10 s after HOME the driver shows source {source:?}, state {state} (before HOME \
                 {app}), Apple TV {}",
                oracle_now(ctx)
            );
            return Err(Fail::new(format!(
                "10 s after HOME the second connection keeps {} without a title and not \
                 playing ({}), expected no app",
                kept.unwrap_or_default(),
                oracle_now(ctx)
            )));
        }
        ctx.client.listen_ms(200).await?;
    }
    let home = format!(
        "no source {} ms after HOME (before {app}), Apple TV {}",
        start.elapsed().as_millis(),
        oracle_now(ctx)
    );
    Ok(match music_plays(ctx, mp).await? {
        Ok(note) => format!("{home}, {note}"),
        Err(why) => format!("{home}, Music SKIP: {why}"),
    })
}

/// The app of now playing on the second connection when it has no title and is not Playing or
/// Seeking. After HOME, ratv gives no app then. `None` also without MRP.
fn no_title_app(ctx: &Ctx) -> Option<String> {
    let o = compare_oracle(ctx)?;
    let np = o.now_playing();
    let title = np.title.as_deref().is_some_and(|t| !t.is_empty());
    let plays = matches!(
        np.state,
        Some(PlaybackState::Playing | PlaybackState::Seeking)
    );
    if title || plays { None } else { o.app_text() }
}

/// App and state of now playing on the second connection, for a result text.
fn oracle_now(ctx: &Ctx) -> String {
    compare_oracle(ctx).map_or_else(
        || NO_ORACLE_MRP.to_owned(),
        |o| format!("app {:?}, state {:?}", o.app_text(), o.playback_state()),
    )
}

/// Open Music and send PLAY through the driver. Waits up to 15 s until the driver shows Music
/// PLAYING. Returns a note, or in the inner `Err` the reason to skip, for example when Music has
/// nothing to play. A FAIL when the driver does not show Music, or does not show it playing
/// while the second connection does.
async fn music_plays(ctx: &mut Ctx, mp: &str) -> Result<Result<String, String>, Fail> {
    let music = ctx
        .oracle
        .as_ref()
        .and_then(|o| o.app_name(MUSIC))
        .unwrap_or("Music")
        .to_owned();
    if !has_value(ctx, mp, "source_list", &music) {
        return Ok(Err(format!("{music} is not in the source list")));
    }
    mp_command(ctx, "select_source", json!({ "source": music })).await?;
    ctx.client.wait_text(mp, "source", 10, &music).await?;
    let start = Instant::now();
    mp_command(ctx, "PLAY", json!({})).await?;
    let deadline = start + Duration::from_secs(15);
    loop {
        if ctx.client.text(mp, "source") == music && mp_state(ctx) == "PLAYING" {
            return Ok(Ok(format!(
                "{music} PLAYING {} ms after PLAY",
                start.elapsed().as_millis()
            )));
        }
        if Instant::now() >= deadline {
            let device_plays = compare_oracle(ctx).and_then(MrpView::active_app) == Some(&music);
            ensure!(
                !device_plays,
                "{music} plays on the Apple TV, the driver shows source {:?}, state {} 15 s \
                 after PLAY",
                ctx.client.text(mp, "source"),
                mp_state(ctx)
            );
            return Ok(Err(format!(
                "{music} does not play 15 s after PLAY (nothing queued?), Apple TV {}",
                oracle_now(ctx)
            )));
        }
        ctx.client.listen_ms(200).await?;
    }
}

/// Text that `say` speaks for the Siri checks.
const SIRI_TEXT: &str = "What time is it";
/// Time Siri can take to answer after the audio ends. The prompt in [`siri_answer`] says 20 s.
const SIRI_ANSWER_MS: u64 = 20_000;
/// Audio chunk size: 64 ms of 16 kHz mono 16 bit audio.
const VOICE_CHUNK: usize = 2048;
/// Bytes of 1 ms of 16 kHz mono 16 bit audio.
const BYTES_PER_MS: usize = 32;
/// Silence after the speech, so the end of the speech is not cut. Short, so the audio ends
/// before the Apple TV ends the recording: on tvOS 27.2.1, when the TV ends it first, the
/// dimmed Siri overlay stays on the TV and blocks navigation until Siri and then Back twice are
/// pressed.
const SILENCE_AFTER_MS: usize = 300;
/// Silence after the speech with `--siri-hold`, like a user who holds the button past the end
/// of listening.
const SILENCE_HOLD_MS: usize = 1500;
/// Samples with an absolute value below this are always quiet.
const QUIET_LEVEL: u16 = 500;
/// Block size to find the start and end of the speech: 20 ms.
const QUIET_BLOCK: usize = 320;
/// Loud blocks in a row that count as speech: 60 ms.
const SPEECH_BLOCKS: usize = 3;

/// Speech of `text` as 16 kHz mono signed 16 bit PCM, made with macOS `say`, without the quiet
/// start and end, with `after_ms` of silence after it, see [`padded`]. `None` without `say`.
async fn speech(
    dir: &std::path::Path,
    text: &str,
    after_ms: usize,
) -> Result<Option<Vec<u8>>, Fail> {
    let file = dir.join("siri.wav");
    let status = tokio::process::Command::new("say")
        .arg("-o")
        .arg(&file)
        .arg("--data-format=LEI16@16000")
        .arg(text)
        .status()
        .await;
    match status {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(Fail::new(format!("say: {e}"))),
        Ok(s) if !s.success() => return Err(Fail::new(format!("say: {s}"))),
        Ok(_) => {}
    }
    Ok(Some(padded(&tokio::fs::read(&file).await?, after_ms)?))
}

/// The samples of a WAV file without the quiet start and end, with `after_ms` of silence after
/// them.
fn padded(wav: &[u8], after_ms: usize) -> Result<Vec<u8>, Fail> {
    let speech = wav_pcm(wav)?;
    let speech = trim_quiet(&speech);
    ensure!(
        !speech.is_empty(),
        "no speech in the audio: silent or too quiet"
    );
    // Zero samples are silence.
    let mut pcm = Vec::with_capacity(speech.len() + after_ms * BYTES_PER_MS);
    pcm.extend_from_slice(speech);
    pcm.resize(pcm.len() + after_ms * BYTES_PER_MS, 0);
    Ok(pcm)
}

/// 16 bit little endian PCM without the quiet start and end. The PCM is read in blocks of
/// [`QUIET_BLOCK`] samples. A block is loud when its peak is at least [`QUIET_LEVEL`] and at
/// least 1/16 of the peak of all samples, so room noise is quiet. The speech starts with the
/// first and ends with the last run of [`SPEECH_BLOCKS`] or more loud blocks, so short clicks
/// are cut. Empty when there is no such run.
fn trim_quiet(pcm: &[u8]) -> &[u8] {
    let samples = pcm.as_chunks::<2>().0;
    let level = |b: &[u8; 2]| i16::from_le_bytes(*b).unsigned_abs();
    let peak = samples.iter().map(level).max().unwrap_or(0);
    let loud_level = QUIET_LEVEL.max(peak / 16);
    let (mut start, mut end) = (None, 0);
    let (mut run, mut run_start, mut pos) = (0, 0, 0);
    for block in samples.chunks(QUIET_BLOCK) {
        if block.iter().any(|b| level(b) >= loud_level) {
            if run == 0 {
                run_start = pos;
            }
            run += 1;
        } else {
            run = 0;
        }
        pos += block.len();
        if run >= SPEECH_BLOCKS {
            start.get_or_insert(run_start);
            end = pos;
        }
    }
    &pcm[start.unwrap_or(0) * 2..end * 2]
}

/// The samples of a WAV file. It must be 16 kHz mono signed 16 bit PCM.
fn wav_pcm(wav: &[u8]) -> Result<Vec<u8>, Fail> {
    ensure!(
        wav.len() >= 12 && &wav[..4] == b"RIFF" && &wav[8..12] == b"WAVE",
        "not a WAV file"
    );
    let mut rest = &wav[12..];
    let mut format_ok = false;
    while rest.len() >= 8 {
        let (id, len) = (
            &rest[..4],
            u32::from_le_bytes([rest[4], rest[5], rest[6], rest[7]]),
        );
        let len = len as usize;
        let body = &rest[8..];
        ensure!(body.len() >= len, "cut WAV chunk");
        let data = &body[..len];
        match id {
            b"fmt " => {
                ensure!(data.len() >= 16, "short WAV format");
                let u16_at = |i: usize| u16::from_le_bytes([data[i], data[i + 1]]);
                let rate = u32::from_le_bytes([data[4], data[5], data[6], data[7]]);
                // PCM, 1 channel, 16 kHz, 16 bit.
                format_ok = u16_at(0) == 1 && u16_at(2) == 1 && rate == 16_000 && u16_at(14) == 16;
            }
            b"data" => {
                ensure!(format_ok, "WAV is not 16 kHz mono 16 bit PCM");
                return Ok(data.to_vec());
            }
            _ => {}
        }
        // A chunk with an odd size has one pad byte.
        rest = &body[(len + (len & 1)).min(body.len())..];
    }
    Err(Fail::new("no audio data in the WAV file"))
}

/// A protobuf varint.
fn varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push((v as u8) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

/// A length-delimited protobuf field.
fn field_bytes(out: &mut Vec<u8>, field: u8, data: &[u8]) {
    out.push(field << 3 | 2);
    varint(out, data.len() as u64);
    out.extend_from_slice(data);
}

/// A varint protobuf field.
fn field_varint(out: &mut Vec<u8>, field: u8, v: u64) {
    out.push(field << 3);
    varint(out, v);
}

/// A voice message of the Remote.
enum Voice<'a> {
    Begin,
    Data(&'a [u8]),
    End,
}

/// Binary `IntegrationMessage` with a voice message of `session_id`.
fn voice_message(msg: &Voice<'_>, session_id: u32) -> Vec<u8> {
    let samples = match msg {
        Voice::Data(samples) => samples.len(),
        _ => 0,
    };
    let mut inner = Vec::with_capacity(samples + 16);
    field_varint(&mut inner, 1, u64::from(session_id));
    let field = match msg {
        Voice::Begin => {
            // AudioConfiguration: 1 channel, 16 kHz, I16 (2), PCM (1).
            let mut cfg = Vec::with_capacity(12);
            field_varint(&mut cfg, 1, 1);
            field_varint(&mut cfg, 2, 16_000);
            field_varint(&mut cfg, 3, 2);
            field_varint(&mut cfg, 4, 1);
            field_bytes(&mut inner, 2, &cfg);
            1
        }
        Voice::Data(samples) => {
            field_bytes(&mut inner, 2, samples);
            2
        }
        Voice::End => 3,
    };
    let mut out = Vec::with_capacity(inner.len() + 4);
    field_bytes(&mut out, field, &inner);
    out
}

/// The speech for the Siri checks, made once with `say`. The quiet start and end are cut, then
/// [`SILENCE_AFTER_MS`] of silence follows, or [`SILENCE_HOLD_MS`] with `--siri-hold`. Skips
/// without `say`.
async fn siri_speech(ctx: &mut Ctx) -> Result<Vec<u8>, Fail> {
    if let Some(pcm) = &ctx.siri_pcm {
        return Ok(pcm.clone());
    }
    let after_ms = if ctx.opt.siri_hold {
        SILENCE_HOLD_MS
    } else {
        SILENCE_AFTER_MS
    };
    let Some(pcm) = speech(&ctx.driver.dir, SIRI_TEXT, after_ms).await? else {
        return Err(Fail::skip("no `say` command to make the speech"));
    };
    ctx.siri_pcm = Some(pcm.clone());
    Ok(pcm)
}

/// Which audio the Siri checks send.
fn voice_note(ctx: &Ctx) -> String {
    let (after_ms, hold, flag) = if ctx.opt.siri_hold {
        (SILENCE_HOLD_MS, "held ", " (--siri-hold)")
    } else {
        (SILENCE_AFTER_MS, "", "")
    };
    // The speech is the audio without the added silence.
    let speech = ctx
        .siri_pcm
        .as_ref()
        .map_or(0, |pcm| (pcm.len() / BYTES_PER_MS).saturating_sub(after_ms));
    format!("`say` voice, {speech} ms of speech, {hold}{after_ms} ms after the speech{flag}")
}

/// The Siri question to the owner. PASS on yes, FAIL on no, else SKIP. `note` starts each
/// result. The driver and the second connection stay open until the answer, because Siri
/// answers some seconds after the audio and a closed connection loses the answer. Without a
/// terminal or input it waits until [`SIRI_ANSWER_MS`] after `audio_end` instead. Then it
/// closes the answer with [`close_siri`].
async fn siri_answer(ctx: &mut Ctx, note: &str, audio_end: Instant) -> Check {
    let question = format!("Did Siri answer '{SIRI_TEXT}' and show the time?");
    let hint = Some("Siri can take up to 20 s to answer.");
    let keys = Ask::Question {
        yes: "it answered",
        no: "nothing came after 20 s",
        skip: "skip this check without waiting for the answer",
    };
    let answer = ask_hint(ctx, keys, &question, hint).await?;
    // A WebSocket error in a wait is a FAIL, not hidden behind the SKIP.
    let lost = if matches!(answer, Answer::NoTerminal | Answer::NoInput) {
        siri_late_answer(ctx, audio_end).await.err()
    } else {
        None
    };
    let closed = close_siri(ctx).await;
    if let Some(e) = lost {
        return Err(Fail::new(format!(
            "{note}, while waiting for the Siri answer: {}{closed}",
            e.msg
        )));
    }
    match answer {
        Answer::No => Err(Fail::new(format!(
            "{note}, Siri did not answer as expected{closed}"
        ))),
        Answer::Yes => Ok(format!("{note}, Siri answered{closed}")),
        Answer::NoTerminal => Err(Fail::skip(format!(
            "{note}, the answer on the TV was not checked, {NO_TERMINAL}{closed}"
        ))),
        Answer::Skip | Answer::NoInput | Answer::Done => Err(Fail::skip(format!(
            "{note}, the answer on the TV was not checked{closed}"
        ))),
    }
}

/// Close the Siri answer with Back, like a user. The Siri Remote must not be used for this.
/// Uses the remote entity of the driver while the connections are open, then waits 1 s.
/// Returns an empty note, or a note when the send failed.
async fn close_siri(ctx: &mut Ctx) -> String {
    let note = match press(ctx, "BACK").await {
        Ok(()) => String::new(),
        Err(e) => format!(", Siri not closed with Back: {}", e.msg),
    };
    let _ = ctx.client.listen_ms(1000).await;
    note
}

/// Siri with the audio of `siri_wake` (speech and silence of [`siri_speech`]), sent over the
/// second connection with ratv, without the driver. It shows whether Siri works with ratv
/// directly, to compare with `siri_wake`.
pub async fn siri_direct(ctx: &mut Ctx) -> Check {
    oracle(ctx)?;
    if ctx.oracle.as_ref().and_then(Oracle::siri_enabled) == Some(false) {
        return Err(Fail::skip("Siri is off on the Apple TV"));
    }
    let pcm = siri_speech(ctx).await?;
    let samples: Vec<i16> = pcm
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| i16::from_le_bytes(*b))
        .collect();
    turn_on(ctx).await?;
    let sent = {
        let oracle = ctx
            .oracle
            .as_ref()
            .ok_or_else(|| Fail::skip("no second connection to compare with"))?;
        let send = oracle.ask_siri(&samples);
        tokio::pin!(send);
        // Read the WebSocket meanwhile, so a closed connection fails the check and the states stay
        // current.
        loop {
            tokio::select! {
                sent = &mut send => break sent,
                result = ctx.client.listen_ms(500) => result?,
            }
        }
    };
    let audio_end = Instant::now();
    // 16 samples are 1 ms.
    let total = samples.len() / 16;
    let voice = voice_note(ctx);
    let note = match sent {
        Ok((protocol, sent)) if sent < samples.len() => format!(
            "direct path without the driver, over {protocol}, {voice}, a Menu key press ended \
             Siri after {} ms of {total} ms of audio",
            sent / 16
        ),
        Ok((protocol, _)) => {
            format!("direct path without the driver, over {protocol}, {voice}, {total} ms of audio")
        }
        Err((e @ ratv::Error::SiriDisabled, _)) => {
            return Err(Fail::skip(format!("direct path without the driver: {e}")));
        }
        Err((e, started)) => {
            // No wait when no audio was sent.
            let closed = if started
                && !matches!(e, ratv::Error::SiriNoAudio | ratv::Error::SiriNotRecording)
            {
                // The check fails already.
                let _ = siri_late_answer(ctx, audio_end).await;
                close_siri(ctx).await
            } else {
                String::new()
            };
            return Err(Fail::new(format!(
                "direct path without the driver, ratv error: {e}{closed}"
            )));
        }
    };
    siri_answer(ctx, &note, audio_end).await
}

/// File of the driver with the log level that was chosen in the setup. There is no file while
/// the default level is chosen.
const LEVEL_FILE: &str = "log_level.json";

/// Siri right after `exit_standby`, with the speech and silence of [`siri_speech`].
pub async fn siri_wake(ctx: &mut Ctx) -> Check {
    if ctx.oracle.as_ref().and_then(Oracle::siri_enabled) == Some(false) {
        return Err(Fail::skip("Siri is off on the Apple TV"));
    }
    let pcm = siri_speech(ctx).await?;
    siri_session(ctx, &pcm).await
}

/// Driver log line when a Siri start finds the Apple TV asleep and the driver wakes it.
const SIRI_WAKING: &str = "Apple TV is asleep, waking it";

/// Driver log line when the Apple TV is awake after the wake of a Siri session.
const SIRI_AWAKE: &str = "Apple TV is awake after";

/// Longest wait in s for `ready` in [`siri_asleep`]. The driver sends it before it wakes the
/// Apple TV.
const ASLEEP_READY_SECS: u64 = 30;

/// Siri while the Apple TV sleeps. Sends `off` through the driver and waits
/// until the second connection shows the Apple TV asleep. Then it starts a voice session on the
/// same connection of the driver, with the speech and silence of [`siri_speech`]: the driver
/// must wake the Apple TV and log [`SIRI_WAKING`], and `ready` must come in
/// [`ASLEEP_READY_SECS`] and before the driver logs [`SIRI_AWAKE`], so the speech is sent while
/// the Apple TV wakes. Each action is written to stdout with its time. Skips with
/// `--no-power` and without the Companion connection of the second connection, which shows the
/// sleep.
pub async fn siri_asleep(ctx: &mut Ctx) -> Check {
    if ctx.opt.no_power {
        return Err(Fail::skip("--no-power"));
    }
    if ctx.oracle.as_ref().and_then(Oracle::siri_enabled) == Some(false) {
        return Err(Fail::skip("Siri is off on the Apple TV"));
    }
    if !oracle(ctx)?.has_companion() {
        return Err(Fail::skip(
            "the second connection has no Companion: the sleep of the Apple TV is not seen",
        ));
    }
    let pcm = siri_speech(ctx).await?;
    let begin = Instant::now();
    let log_step = |action: &str| {
        crate::out(format_args!(
            "  {} ms: {action}",
            begin.elapsed().as_millis()
        ));
    };
    // The driver must be connected and know the power state before the sleep.
    log_step("on is sent, if the Apple TV is off");
    turn_on(ctx).await?;
    log_step("off is sent");
    mp_command(ctx, "off", json!({})).await?;
    let mp = ctx.mp();
    ctx.client.wait_text(&mp, "state", 15, "OFF").await?;
    let asleep = wait_asleep(ctx).await?;
    let mark = ctx.driver.log_len();
    ctx.client.clear_events();
    log_step("the Apple TV is asleep, voice_start is sent");
    let start = Instant::now();
    let note = voice_session(ctx, &pcm, 4712, mark, start, Some(begin), None).await?;
    Ok(format!(
        "Apple TV said asleep {asleep} ms after off, {note}"
    ))
}

/// Time in ms from `voice_start` to the end message in the second try of [`siri_remote_wake`].
const RELEASE_MS: u64 = 1500;

/// Write `action` to stdout with the ms since `begin`.
fn step_line(begin: Instant, action: &str) {
    crate::out(format_args!(
        "  {} ms: {action}",
        begin.elapsed().as_millis()
    ));
}

/// Get the Apple TV asleep, then send the standby of the Remote and wait until the driver has
/// closed its connection to the Apple TV. After an error that follows `enter_standby`, the Remote
/// wakes again.
async fn sleep_in_standby(ctx: &mut Ctx, begin: Instant) -> Result<(), Fail> {
    step_line(begin, "on is sent, if the Apple TV is off");
    turn_on(ctx).await?;
    step_line(begin, "off is sent");
    mp_command(ctx, "off", json!({})).await?;
    let mp = ctx.mp();
    ctx.client.wait_text(&mp, "state", 15, "OFF").await?;
    wait_asleep(ctx).await?;
    let mark = ctx.driver.log_len();
    step_line(begin, "the Apple TV is asleep, enter_standby is sent");
    ctx.client.send_event("enter_standby").await?;
    let closed = async {
        wait_log(ctx, mark, LINK_DISCONNECT, 10).await?;
        // tvOS can ignore a wake this soon after a sleep, so the voice start that follows also
        // checks that the wake is sent again.
        ctx.client.listen(5).await
    }
    .await;
    if closed.is_err() {
        // Wake the Remote again, else the next checks run in standby. The first error counts.
        step_line(begin, "exit_standby is sent after an error");
        let _ = ctx.client.send_event("exit_standby").await;
    }
    closed
}

/// Siri like a voice button that wakes the Remote: the Apple TV sleeps, the Remote is in standby
/// and the driver has no connection to the Apple TV. Only with `--only siri_remote_wake`.
///
/// - Try 1: `exit_standby`, then `voice_start` at once. The driver must connect, wake the Apple TV
///   and log [`SIRI_WAKING`], send `ready` before it logs [`SIRI_AWAKE`], and Siri must take the
///   audio, as in [`siri_asleep`].
/// - Try 2: the same start, and the end message [`RELEASE_MS`] after `voice_start`, with no audio,
///   like a button that is let go during the wake. No pass rule: the result has whether the Apple
///   TV woke, the events and the driver lines of the session, and the answer of the owner whether
///   Siri is open.
pub async fn siri_remote_wake(ctx: &mut Ctx) -> Check {
    if ctx.opt.no_power {
        return Err(Fail::skip("--no-power"));
    }
    if ctx.oracle.as_ref().and_then(Oracle::siri_enabled) == Some(false) {
        return Err(Fail::skip("Siri is off on the Apple TV"));
    }
    if !oracle(ctx)?.has_companion() {
        return Err(Fail::skip(
            "the second connection has no Companion: the sleep of the Apple TV is not seen",
        ));
    }
    let pcm = siri_speech(ctx).await?;
    let begin = Instant::now();
    sleep_in_standby(ctx, begin).await?;
    let mark = ctx.driver.log_len();
    ctx.client.clear_events();
    step_line(begin, "exit_standby and voice_start are sent");
    ctx.client.send_event("exit_standby").await?;
    let start = Instant::now();
    let first = voice_session(ctx, &pcm, 4713, mark, start, Some(begin), None).await;
    let second = released_in_wake(ctx, begin).await;
    two_tries(first, second)
}

/// The result of the two tries of [`siri_remote_wake`], with the note or the error of each. It
/// is a SKIP only when no try failed.
fn two_tries(first: Check, second: Check) -> Check {
    let ok = first.is_ok() && second.is_ok();
    let skip = [&first, &second]
        .iter()
        .all(|r| r.as_ref().err().is_none_or(|e| e.skip));
    let text = |r: Check| r.unwrap_or_else(|e| e.msg);
    let msg = format!("try 1: {}; try 2: {}", text(first), text(second));
    if ok { Ok(msg) } else { Err(Fail { msg, skip }) }
}

/// The second try of [`siri_remote_wake`]. Returns a note.
async fn released_in_wake(ctx: &mut Ctx, begin: Instant) -> Result<String, Fail> {
    const SESSION: u32 = 4714;
    sleep_in_standby(ctx, begin).await?;
    let mark = ctx.driver.log_len();
    ctx.client.clear_events();
    step_line(begin, "exit_standby and voice_start are sent");
    ctx.client.send_event("exit_standby").await?;
    let voice = ctx.voice();
    ctx.voice_session = Some(SESSION);
    let started = ctx
        .client
        .command_ok(
            "voice_assistant",
            &voice,
            "voice_start",
            voice_start_params(SESSION),
        )
        .await;
    ctx.client.listen_ms(RELEASE_MS).await?;
    let ended = ctx
        .client
        .send_binary(voice_message(&Voice::End, SESSION))
        .await;
    ctx.voice_session = None;
    ended?;
    step_line(begin, "the end is sent, with no audio");
    let sent = Instant::now();
    let mut woke = None;
    while sent.elapsed() < Duration::from_secs(30) {
        if oracle(ctx)?.power().await? != AttentionState::Asleep {
            woke = Some(sent.elapsed().as_millis());
            break;
        }
        ctx.client.listen_ms(1000).await?;
    }
    ctx.client.listen(3).await?;
    let mut events = Vec::new();
    while let Some(event) = ctx.client.pop_assistant() {
        if let Some(found) = voice_event(&event, SESSION) {
            events.push(format!("{found:?}"));
        }
    }
    let log = driver_log(&ctx.driver, mark);
    let lines = log.lines_with(&["Siri", "asleep", "awake"]).join(" | ");
    let keys = Ask::Question {
        yes: "Siri is open",
        no: "Siri is not open",
        skip: "not looked",
    };
    let siri = match ask(
        ctx,
        keys,
        "The session ended during the wake. Is Siri open on the TV?",
    )
    .await?
    {
        Answer::Yes => format!("Siri is open{}", close_siri(ctx).await),
        Answer::No => "Siri is not open".to_owned(),
        _ => "Siri not looked at".to_owned(),
    };
    let woke = woke.map_or_else(
        || "the Apple TV did not wake in 30 s".to_owned(),
        |ms| format!("the Apple TV was awake {ms} ms after the end"),
    );
    let start = started.map_or_else(
        |e| format!("voice_start failed: {}", e.msg),
        |()| "voice_start OK".to_owned(),
    );
    Ok(format!(
        "{start}, end {RELEASE_MS} ms later, {woke}, events {events:?}, {siri}, driver lines: {lines}"
    ))
}

/// Wake with exit_standby and send the speech to Siri through the driver.
async fn siri_session(ctx: &mut Ctx, pcm: &[u8]) -> Check {
    turn_on(ctx).await?;
    remote_sleep(ctx).await?;
    let mark = ctx.driver.log_len();
    ctx.client.clear_events();
    ctx.client.send_event("exit_standby").await?;
    let start = Instant::now();
    // Like a Remote that wakes on the voice key: no wait for the connect.
    voice_session(ctx, pcm, 4711, mark, start, None, None).await
}

/// Siri on a voice press that wakes the Remote: the driver is stopped over the
/// standby and reads the standby, the wake and the `voice_start` at once (see [`suspended`]). The
/// session must go on to the end with the speech and silence of [`siri_speech`], and the driver
/// must release the connection and keep it (see [`after_suspended`]). Unix only.
pub async fn siri_suspended(ctx: &mut Ctx) -> Check {
    if !cfg!(unix) {
        return Err(Fail::skip("SIGSTOP needs unix"));
    }
    if ctx.oracle.as_ref().and_then(Oracle::siri_enabled) == Some(false) {
        return Err(Fail::skip("Siri is off on the Apple TV"));
    }
    let pcm = siri_speech(ctx).await?;
    turn_on(ctx).await?;
    let begin = Instant::now();
    ctx.client.listen(SETTLE_BEFORE_SUSPEND_SECS).await?;
    let voice = ctx.voice();
    let mark = ctx.driver.log_len();
    ctx.client.clear_events();
    let session = 4713;
    // The `voice_start` can reach the driver also after a stop of the checks: then
    // [`after_stop`] ends the session.
    ctx.voice_session = Some(session);
    step_line(begin, "the driver is stopped, enter_standby is sent");
    let id = suspended(ctx, async |ctx: &mut Ctx| {
        step_line(begin, "exit_standby is sent, voice_start is sent");
        ctx.client
            .send_command(
                "voice_assistant",
                &voice,
                "voice_start",
                voice_start_params(session),
            )
            .await
    })
    .await?;
    step_line(begin, "the driver runs again");
    let start = Instant::now();
    let note = voice_session(ctx, &pcm, session, mark, start, None, Some(id)).await?;
    let seen = after_suspended(&driver_log(&ctx.driver, mark))?;
    Ok(format!(
        "driver stopped {SUSPEND_SECS} s over the standby, {seen}, connection kept, {note}"
    ))
}

/// A voice session with the id `session` that sends `pcm` to Siri through the driver. `mark` is
/// the driver log before the session and `start` the time that `ready` is counted from. With
/// `asleep`, the Apple TV sleeps at the start: `ready` may take [`ASLEEP_READY_SECS`] and must
/// come before the driver logs [`SIRI_AWAKE`], the driver log must have [`SIRI_WAKING`], and each
/// action is written to stdout with its ms since `asleep`. `sent` is the request id of a
/// `voice_start` of [`voice_start_params`] that was sent before; without it the session sends
/// one.
async fn voice_session(
    ctx: &mut Ctx,
    pcm: &[u8],
    session: u32,
    mark: LogMark,
    start: Instant,
    asleep: Option<Instant>,
    sent: Option<u32>,
) -> Check {
    let voice = ctx.voice();
    let log_step = |action: &str| {
        if let Some(begin) = asleep {
            crate::out(format_args!(
                "  {} ms: {action}",
                begin.elapsed().as_millis()
            ));
        }
    };
    let ready_secs = if asleep.is_some() {
        ASLEEP_READY_SECS
    } else {
        15
    };
    // From here until the end message is sent, a stop of the checks must end the session, see
    // [`after_stop`]. After an error that returns before the end message, the id stays set.
    ctx.voice_session = Some(session);
    let started = match sent {
        Some(id) => voice_start_answer(ctx, id).await,
        None => {
            ctx.client
                .command_ok(
                    "voice_assistant",
                    &voice,
                    "voice_start",
                    voice_start_params(session),
                )
                .await
        }
    };
    if let Err(e) = started {
        // The driver can hold the session also after an error, for example when its answer came
        // late. The end message closes it; an error of this send is ignored.
        let _ = ctx
            .client
            .send_binary(voice_message(&Voice::End, session))
            .await;
        ctx.voice_session = None;
        return Err(e);
    }
    // Like the Remote: the audio starts after the ready event.
    // The driver waits for the connect (up to 10 s), then starts Siri.
    let ready = match next_voice_event(ctx, session, ready_secs).await? {
        Some(Ok(true)) => start.elapsed().as_millis(),
        found => {
            // End the session on the driver, so it does not wait for audio.
            ctx.client
                .send_binary(voice_message(&Voice::End, session))
                .await?;
            ctx.voice_session = None;
            return Err(Fail::new(match found {
                Some(Err(message)) => format!("assistant error before ready: {message}"),
                Some(Ok(_)) => "assistant_event finished before ready".to_owned(),
                None => format!("no assistant_event ready in {ready_secs} s"),
            }));
        }
    };
    // The driver must tell the Remote to record before the wake, not after it.
    if asleep.is_some() && driver_log(&ctx.driver, mark).contains(SIRI_AWAKE) {
        ctx.client
            .send_binary(voice_message(&Voice::End, session))
            .await?;
        ctx.voice_session = None;
        return Err(Fail::new(format!(
            "ready came {ready} ms after voice_start, after the driver line {SIRI_AWAKE:?}"
        )));
    }
    log_step("ready received, the audio begins");
    // At the speed of speech.
    ctx.client
        .send_binary(voice_message(&Voice::Begin, session))
        .await?;
    let ms = (VOICE_CHUNK / BYTES_PER_MS) as u64;
    let mut sent = 0;
    // The Apple TV can end Siri before all audio is sent: then stop, like the Remote.
    let mut early = None;
    for chunk in pcm.chunks(VOICE_CHUNK) {
        ctx.client
            .send_binary(voice_message(&Voice::Data(chunk), session))
            .await?;
        sent += chunk.len();
        ctx.client.listen_ms(ms).await?;
        while let Some(event) = ctx.client.pop_assistant() {
            if let Some(found) = voice_event(&event, session) {
                early = Some(found);
            }
        }
        if early.is_some() {
            break;
        }
    }
    // A lost WebSocket returns at once.
    ctx.client
        .send_binary(voice_message(&Voice::End, session))
        .await?;
    ctx.voice_session = None;
    log_step("the end of the audio is sent");
    let audio_end = Instant::now();
    let sent_note = sent_note(sent, pcm.len());
    let voice = voice_note(ctx);
    let mut checked = siri_result(ctx, session, mark, ready, sent, early).await;
    // Without the line, the run did not test the wake.
    if asleep.is_some() && !driver_log(&ctx.driver, mark).contains(SIRI_WAKING) {
        let note = checked.unwrap_or_else(|e| e.msg);
        checked = Err(Fail::new(format!(
            "no driver line {SIRI_WAKING:?}: the driver did not wake the Apple TV; {note}"
        )));
    }
    let result = match checked {
        Ok(note) => {
            let note = format!("{note}, the automatic checks passed");
            siri_answer(ctx, &note, audio_end).await
        }
        Err(mut e) => {
            if sent > 0 {
                // The check fails already.
                let _ = siri_late_answer(ctx, audio_end).await;
                e.msg.push_str(&close_siri(ctx).await);
            }
            Err(e)
        }
    };
    result
        .map(|note| format!("{note}, {sent_note}, {voice}"))
        .map_err(|e| Fail {
            msg: format!("{}; {sent_note}, {voice}", e.msg),
            skip: e.skip,
        })
}

/// The params of a `voice_start` of the session `session`.
fn voice_start_params(session: u32) -> Value {
    json!({
        "session_id": session,
        "audio_cfg": { "channels": 1, "sample_rate": 16000, "sample_format": "I16" },
    })
}

/// Wait for the answer to the `voice_start` with the request id `id`: it must be OK.
async fn voice_start_answer(ctx: &mut Ctx, id: u32) -> Result<(), Fail> {
    let response = ctx.client.response(id, "entity_command").await?;
    ensure!(
        response["code"] == 200,
        "voice_start: code {}, {}",
        response["code"],
        response["msg_data"]
    );
    Ok(())
}

/// How much of the `total` bytes of audio of a session were sent.
fn sent_note(sent: usize, total: usize) -> String {
    if sent < total {
        format!(
            "Siri ended the session after {} ms of {} ms of audio",
            sent / BYTES_PER_MS,
            total / BYTES_PER_MS
        )
    } else {
        format!("all {} ms of audio sent", total / BYTES_PER_MS)
    }
}

/// A longer question for [`siri_cases`].
const SIRI_LONG_TEXT: &str = "What will the weather be like in Stockholm tomorrow afternoon";

/// Siri sessions through the driver that end in unusual ways:
/// 1. a long phrase;
/// 2. the end message before the ready event;
/// 3. a second `voice_start` right after the audio of a session;
/// 4. `enter_standby` right after the audio of a session;
/// 5. the Remote connection closes right after the audio of a session.
///
/// The audio always ends right after the speech: Siri held past its end locks the TV on tvOS
/// 27. After the cases, the owner says once whether the TV is left in Siri.
pub async fn siri_cases(ctx: &mut Ctx) -> Check {
    if ctx.oracle.as_ref().and_then(Oracle::siri_enabled) == Some(false) {
        return Err(Fail::skip("Siri is off on the Apple TV"));
    }
    let dir = ctx.driver.dir.clone();
    let no_say = || Fail::skip("no `say` command to make the speech");
    let short = speech(&dir, SIRI_TEXT, SILENCE_AFTER_MS)
        .await?
        .ok_or_else(no_say)?;
    let long = speech(&dir, SIRI_LONG_TEXT, SILENCE_AFTER_MS)
        .await?
        .ok_or_else(no_say)?;
    siri_case_steps(ctx, &short, &long).await
}

/// The cases of [`siri_cases`]. After an error the next cases do not run, but the owner is
/// still asked.
async fn siri_case_steps(ctx: &mut Ctx, short: &[u8], long: &[u8]) -> Check {
    turn_on(ctx).await?;
    ctx.client.clear_events();
    let mut notes = Vec::new();
    let mut result = Ok(());
    for case in 1..=5 {
        let done = match case {
            1 => siri_long(ctx, long).await,
            2 => siri_end_before_ready(ctx).await,
            3 => siri_second_start(ctx, short).await,
            4 => siri_standby(ctx, short).await,
            _ => siri_dropped(ctx, short).await,
        };
        match done {
            Ok(note) => notes.push(format!("({case}) {note}")),
            Err(e) => {
                result = Err(Fail::new(format!("({case}) {}", e.msg)));
                // A case that failed can leave a session open: Siri then stays open on the
                // Apple TV.
                if let Some(session) = ctx.voice_session.take() {
                    let _ = ctx
                        .client
                        .send_binary(voice_message(&Voice::End, session))
                        .await;
                }
                break;
            }
        }
    }
    if result.is_ok() {
        let voice = ctx.voice();
        ctx.client.refresh_states().await?;
        if ctx.client.was_unavailable(&voice) || ctx.client.text(&voice, "state") == "UNAVAILABLE" {
            result = Err(Fail::new("the voice entity was UNAVAILABLE"));
        }
    }
    let keys = Ask::Question {
        yes: "the TV shows no Siri",
        no: "Siri or a dimmed overlay still shows",
        skip: SKIP_CHECK,
    };
    let tv = match ask(ctx, keys, "Is the TV free of Siri?").await? {
        Answer::No => {
            let left = "the TV is left in Siri: press Siri on a remote, then Back twice";
            result = result.and(Err(Fail::new(left)));
            left
        }
        Answer::Yes => "the TV is not left in Siri",
        _ => "the TV was not checked",
    };
    let notes = notes.join("; ");
    match result {
        Ok(()) => Ok(format!("{notes}; {tv}")),
        Err(e) => Err(Fail::new(format!("{}; {notes}; {tv}", e.msg))),
    }
}

/// Send `voice_start` for `session`. On an error, send the end message.
async fn voice_start(ctx: &mut Ctx, session: u32) -> Result<(), Fail> {
    let voice = ctx.voice();
    // A stop of the checks ends this session, see [`after_stop`].
    ctx.voice_session = Some(session);
    let started = ctx
        .client
        .command_ok(
            "voice_assistant",
            &voice,
            "voice_start",
            json!({
                "session_id": session,
                "audio_cfg": { "channels": 1, "sample_rate": 16000, "sample_format": "I16" },
            }),
        )
        .await;
    if started.is_err() {
        let _ = voice_end(ctx, session).await;
    }
    started
}

/// Send the end message of `session`.
async fn voice_end(ctx: &mut Ctx, session: u32) -> Result<(), Fail> {
    ctx.client
        .send_binary(voice_message(&Voice::End, session))
        .await?;
    if ctx.voice_session == Some(session) {
        ctx.voice_session = None;
    }
    Ok(())
}

/// [`voice_start`] and the wait of up to 15 s for the ready event. Returns the ms until ready.
async fn voice_ready(ctx: &mut Ctx, session: u32) -> Result<u128, Fail> {
    let start = Instant::now();
    voice_start(ctx, session).await?;
    match next_voice_event(ctx, session, 15).await? {
        Some(Ok(true)) => Ok(start.elapsed().as_millis()),
        found => {
            voice_end(ctx, session).await?;
            Err(Fail::new(format!(
                "session {session}: {} before ready",
                event_text(found.as_ref())
            )))
        }
    }
}

/// The begin message and the audio of `session` at the speed of speech, without the end message.
/// Stops when an end event of the session comes. Returns the bytes sent and that event.
async fn voice_audio(
    ctx: &mut Ctx,
    session: u32,
    pcm: &[u8],
) -> Result<(usize, Option<Result<bool, String>>), Fail> {
    ctx.client
        .send_binary(voice_message(&Voice::Begin, session))
        .await?;
    let ms = (VOICE_CHUNK / BYTES_PER_MS) as u64;
    let mut sent = 0;
    let mut early = None;
    for chunk in pcm.chunks(VOICE_CHUNK) {
        ctx.client
            .send_binary(voice_message(&Voice::Data(chunk), session))
            .await?;
        sent += chunk.len();
        ctx.client.listen_ms(ms).await?;
        while let Some(event) = ctx.client.pop_assistant() {
            if let Some(found) = voice_event(&event, session) {
                early = Some(found);
            }
        }
        if early.is_some() {
            break;
        }
    }
    Ok((sent, early))
}

/// Text of an assistant event of [`voice_event`].
fn event_text(event: Option<&Result<bool, String>>) -> String {
    match event {
        Some(Ok(true)) => "ready".to_owned(),
        Some(Ok(false)) => "finished".to_owned(),
        Some(Err(message)) => format!("error {message:?}"),
        None => "no event".to_owned(),
    }
}

/// Wait up to `secs` for the finished or error event of `session`. Returns its text.
async fn voice_end_event(ctx: &mut Ctx, session: u32, secs: u64) -> Result<String, Fail> {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        let left = deadline.saturating_duration_since(Instant::now()).as_secs();
        match next_voice_event(ctx, session, left.max(1)).await? {
            Some(Ok(true)) if Instant::now() < deadline => {}
            Some(end @ (Ok(false) | Err(_))) => return Ok(event_text(Some(&end))),
            _ => {
                return Err(Fail::new(format!(
                    "session {session}: no finished or error event in {secs} s"
                )));
            }
        }
    }
}

/// Wait until Siri can have answered, then close the answer with Back. Returns the note of
/// [`close_siri`].
async fn siri_close_after(ctx: &mut Ctx, audio_end: Instant) -> Result<String, Fail> {
    siri_late_answer(ctx, audio_end).await?;
    Ok(close_siri(ctx).await)
}

/// Case 1 of [`siri_cases`]: a long phrase gets the same automatic checks as `siri_wake`.
async fn siri_long(ctx: &mut Ctx, pcm: &[u8]) -> Result<String, Fail> {
    let session = 4721;
    let mark = ctx.driver.log_len();
    let ready = voice_ready(ctx, session).await?;
    let (sent, early) = voice_audio(ctx, session, pcm).await?;
    voice_end(ctx, session).await?;
    let audio_end = Instant::now();
    let result = siri_result(ctx, session, mark, ready, sent, early).await;
    let closed = siri_close_after(ctx, audio_end).await?;
    Ok(format!(
        "long phrase, {} ms of audio: {}{closed}",
        pcm.len() / BYTES_PER_MS,
        result?
    ))
}

/// Case 2 of [`siri_cases`]: the end message right after `voice_start`, before the ready event.
/// The session must end with finished or error.
async fn siri_end_before_ready(ctx: &mut Ctx) -> Result<String, Fail> {
    let session = 4722;
    voice_start(ctx, session).await?;
    voice_end(ctx, session).await?;
    let end = voice_end_event(ctx, session, 30).await?;
    let closed = siri_close_after(ctx, Instant::now()).await?;
    Ok(format!("end before ready: {end}{closed}"))
}

/// Case 3 of [`siri_cases`]: right after the audio of a session, a second `voice_start` comes,
/// then the end message of the first session. The first session must end. If the driver takes
/// the second session, it gets the audio and must end too.
async fn siri_second_start(ctx: &mut Ctx, pcm: &[u8]) -> Result<String, Fail> {
    let (first, second) = (4723, 4724);
    voice_ready(ctx, first).await?;
    let (_, early) = voice_audio(ctx, first, pcm).await?;
    let voice = ctx.voice();
    ctx.voice_session = Some(second);
    let mark = ctx.driver.log_len();
    let code = command_code(
        ctx,
        "voice_assistant",
        &voice,
        "voice_start",
        json!({
            "session_id": second,
            "audio_cfg": { "channels": 1, "sample_rate": 16000, "sample_format": "I16" },
        }),
    )
    .await;
    // The end of the first session is sent also when the command failed, so that Siri does not
    // stay open on the Apple TV.
    ctx.client
        .send_binary(voice_message(&Voice::End, first))
        .await?;
    let code = code?;
    if code != 200 {
        let first_end = match early {
            Some(end) => event_text(Some(&end)),
            None => voice_end_event(ctx, first, 30).await?,
        };
        voice_end(ctx, second).await?;
        let closed = siri_close_after(ctx, Instant::now()).await?;
        return Ok(format!(
            "second voice_start refused with code {code}, first session: {first_end}{closed}"
        ));
    }
    // The library ends a replaced session without events, as with a disconnect. The driver
    // ends Siri of that session.
    let first_end = match early {
        Some(end) => event_text(Some(&end)),
        None => {
            let aborted = format!("Siri session {first} aborted");
            if let Err(e) = wait_log(ctx, mark, &aborted, 5).await {
                voice_end(ctx, second).await?;
                return Err(Fail::new(format!("first session: {}", e.msg)));
            }
            "aborted without events".to_owned()
        }
    };
    let ready = next_voice_event(ctx, second, 15).await?;
    if ready != Some(Ok(true)) {
        voice_end(ctx, second).await?;
        return Err(Fail::new(format!(
            "second session: {} before ready, first session: {first_end}",
            event_text(ready.as_ref())
        )));
    }
    let (sent, early) = voice_audio(ctx, second, pcm).await?;
    voice_end(ctx, second).await?;
    let audio_end = Instant::now();
    let second_end = match early {
        Some(end) => event_text(Some(&end)),
        None => voice_end_event(ctx, second, 30).await?,
    };
    let closed = siri_close_after(ctx, audio_end).await?;
    Ok(format!(
        "second voice_start taken, first session: {first_end}, second session: {second_end}, \
         {}{closed}",
        sent_note(sent, pcm.len())
    ))
}

/// Case 4 of [`siri_cases`]: `enter_standby` right after the audio, then the end message. The
/// session must end. The Remote wakes again at the end.
async fn siri_standby(ctx: &mut Ctx, pcm: &[u8]) -> Result<String, Fail> {
    let session = 4725;
    voice_ready(ctx, session).await?;
    let (_, early) = voice_audio(ctx, session, pcm).await?;
    ctx.client.send_event("enter_standby").await?;
    voice_end(ctx, session).await?;
    let end = match early {
        Some(end) => Ok(event_text(Some(&end))),
        None => voice_end_event(ctx, session, 30).await,
    };
    // Wake the Remote also after an error, else the next steps run in standby.
    ctx.client.listen(3).await?;
    ctx.client.send_event("exit_standby").await?;
    ctx.client.refresh_states().await?;
    wait_available(ctx, 15).await?;
    ctx.client.listen(2).await?;
    let closed = close_siri(ctx).await;
    Ok(format!(
        "enter_standby during the session: {}{closed}",
        end?
    ))
}

/// Case 5 of [`siri_cases`]: the Remote connection closes right after the audio, without the end
/// message. A new Remote connects. The driver must log the end of the session.
async fn siri_dropped(ctx: &mut Ctx, pcm: &[u8]) -> Result<String, Fail> {
    let session = 4726;
    voice_ready(ctx, session).await?;
    voice_audio(ctx, session, pcm).await?;
    let audio_end = Instant::now();
    let mark = ctx.driver.log_len();
    // The old client is dropped: its connection closes.
    ctx.reconnect().await?;
    ctx.voice_session = None;
    subscribe_all(ctx).await?;
    wait_available(ctx, 15).await?;
    let line = format!("{SIRI_SESSION}{session}");
    let found = wait_log(ctx, mark, &line, 10).await;
    let lines = driver_log(&ctx.driver, mark)
        .lines_with(&[line.as_str()])
        .join(" | ");
    let closed = siri_close_after(ctx, audio_end).await?;
    found.map_err(|e| Fail::new(format!("connection closed during the session: {}", e.msg)))?;
    Ok(format!(
        "connection closed during the session, driver: {lines}{closed}"
    ))
}

/// Text before the session id in the driver log lines of a Siri session. The line with the
/// audio count comes after the end of the audio.
const SIRI_SESSION: &str = "Siri session ";

/// Text after the number of chunks in the audio count line.
const VOICE_CHUNKS: &str = " chunks, ";

/// Text after the number of bytes in the audio count line.
const VOICE_BYTES: &str = " bytes, ";

/// The number of audio bytes in the audio count line of the Siri session `session`, if `log` has
/// that line.
fn voice_bytes(log: &DriverLog, session: u32) -> Option<u64> {
    let start = format!("{SIRI_SESSION}{session}: ");
    log.entries().find_map(|l| {
        let rest = l.message.split_once(&start)?.1;
        let (_, rest) = rest.split_once(VOICE_CHUNKS)?;
        rest.split_once(VOICE_BYTES)?.0.parse::<u64>().ok()
    })
}

/// Driver log line when Siri fails.
const SIRI_FAILED: &str = "Siri failed";

/// The automatic checks of [`siri_session`] after the audio: the end event and the log. `sent`
/// is the number of audio bytes sent. `early` is an end event that came while the audio was
/// sent.
async fn siri_result(
    ctx: &mut Ctx,
    session: u32,
    mark: LogMark,
    ready: u128,
    sent: usize,
    early: Option<Result<bool, String>>,
) -> Check {
    let voice = ctx.voice();
    // The driver logs the audio count after the end of the audio. When Siri ends the session
    // before that, the driver does not count the audio and logs no count.
    let counted = early.is_none();
    // Siri answers after the audio. The driver sends finished or error at the end.
    let event = match early {
        Some(event) => Some(event),
        None => next_voice_event(ctx, session, 30).await?,
    };
    let end = match event {
        Some(Ok(false)) => Ok(()),
        Some(Err(message)) => Err(message),
        Some(Ok(true)) => Err("a second ready event".to_owned()),
        None => return Err(Fail::new("no assistant_event finished or error in 30 s")),
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut tail = LogTail::new(mark);
    while counted
        && voice_bytes(tail.read(&ctx.driver), session).is_none()
        && Instant::now() < deadline
    {
        ctx.client.listen_ms(100).await?;
    }
    let log = tail.read(&ctx.driver);
    let failed = log.lines_with(&[SIRI_FAILED]);
    ensure!(failed.is_empty(), "{}", failed.join(" | "));
    if let Err(message) = end {
        return Err(Fail::new(format!("assistant error: {message}")));
    }
    let bytes = if counted {
        let bytes = voice_bytes(log, session).ok_or_else(|| {
            Fail::new("no audio count line in the log 2 s after the end of the audio")
        })?;
        // Fewer bytes means a lost chunk.
        ensure!(
            bytes == sent as u64,
            "audio count line with {bytes} bytes, {sent} sent"
        );
        format!("{bytes} bytes received by the driver")
    } else {
        "audio count not checked: Siri ended the session before the end of the audio".to_owned()
    };
    ctx.client.refresh_states().await?;
    let state = ctx.client.text(&voice, "state");
    ensure!(
        !ctx.client.was_unavailable(&voice) && state != "UNAVAILABLE",
        "the voice entity was UNAVAILABLE"
    );
    Ok(format!("ready after {ready} ms, {bytes}"))
}

/// Wait until [`SIRI_ANSWER_MS`] after `audio_end`, when the owner cannot answer or a check
/// failed after the audio, so the next step does not close a connection before Siri answers.
/// The WebSocket is read meanwhile.
/// On a WebSocket error it still waits, then returns the error.
async fn siri_late_answer(ctx: &mut Ctx, audio_end: Instant) -> Result<(), Fail> {
    let end = audio_end + Duration::from_millis(SIRI_ANSWER_MS);
    let ms = end.saturating_duration_since(Instant::now()).as_millis() as u64;
    let result = ctx.client.listen_ms(ms).await;
    if result.is_err() {
        tokio::time::sleep_until(end.into()).await;
    }
    result
}

/// The next assistant event of `session` within `secs`: `Ok(true)` for ready, `Ok(false)` for
/// finished, `Err` with the message for error. Other events are skipped.
async fn next_voice_event(
    ctx: &mut Ctx,
    session: u32,
    secs: u64,
) -> Result<Option<Result<bool, String>>, Fail> {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(None);
        }
        let Some(event) = ctx.client.next_assistant(left.as_secs().max(1)).await? else {
            return Ok(None);
        };
        if let Some(found) = voice_event(&event, session) {
            return Ok(Some(found));
        }
    }
}

/// An assistant event of `session`: `Ok(true)` for ready, `Ok(false)` for finished, `Err` with
/// the message for error. `None` for other events.
fn voice_event(event: &Value, session: u32) -> Option<Result<bool, String>> {
    if event["session_id"] != session {
        return None;
    }
    match event["type"].as_str()? {
        "ready" => Some(Ok(true)),
        "finished" => Some(Ok(false)),
        "error" => {
            let message = event["data"]["message"].as_str().unwrap_or_default();
            Some(Err(message.to_owned()))
        }
        _ => None,
    }
}

// ---------------------------------------------------------------- reconfiguration

pub async fn abort_setup(ctx: &mut Ctx) -> Check {
    start_setup(ctx, true).await?;
    // The configured devices keep working during a setup flow.
    press(ctx, "HOME").await?;
    abort_open_setup(ctx).await?;
    let state = wait_available(ctx, 10).await?;
    press(ctx, "HOME").await?;
    Ok(format!(
        "state {state}, commands work during the setup and after the abort"
    ))
}

/// Longest time for a browse answer.
const BROWSE_LIMIT: Duration = Duration::from_secs(10);

/// A `browse_media` request of the media player for `media_id`, with `(page, limit)` if given.
/// Returns `msg_data`. Fails after [`BROWSE_LIMIT`].
async fn browse_media(
    ctx: &mut Ctx,
    media_id: &str,
    paging: Option<(u32, u32)>,
) -> Result<Value, Fail> {
    let mut data = json!({ "entity_id": ctx.mp(), "media_id": media_id });
    if let Some((page, limit)) = paging {
        data["paging"] = json!({ "page": page, "limit": limit });
    }
    let start = Instant::now();
    let answer = ctx.client.request_ok("browse_media", data).await?;
    let took = start.elapsed();
    ensure!(
        took < BROWSE_LIMIT,
        "browse {media_id}: answer after {} ms",
        took.as_millis()
    );
    Ok(answer)
}

/// The ids of the items in a browse answer.
fn media_ids(answer: &Value) -> Vec<String> {
    answer["media"]["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| i["media_id"].as_str().map(str::to_owned))
        .collect()
}

/// Browse the top level, the apps with a second page, and Up Next. Each answer comes within 10 s
/// and has the items and the `pagination` count of its level. With `apple_music.json` in the
/// config folder of the driver, the top level also has `Apple Music` (`am:`).
pub async fn browse(ctx: &mut Ctx) -> Check {
    let apple_music = ctx.driver.dir.join("apple_music.json").exists();
    let expected: &[&str] = if apple_music {
        &["apps", "up_next", "am:"]
    } else {
        &["apps", "up_next"]
    };
    let root = browse_media(ctx, "root", None).await?;
    ensure!(
        media_ids(&root) == expected,
        "root items: {}",
        root["media"]
    );
    ensure!(
        root["pagination"]["count"] == expected.len(),
        "root pagination: {}",
        root["pagination"]
    );
    let all = browse_media(ctx, "apps", Some((1, 100))).await?;
    let apps = media_ids(&all);
    ensure!(
        !apps.is_empty() && all["pagination"]["count"] == apps.len(),
        "apps: {} items, pagination {}",
        apps.len(),
        all["pagination"]
    );
    ensure!(
        apps.iter().all(|id| id.starts_with("app:")),
        "app ids: {apps:?}"
    );
    let page = browse_media(ctx, "apps", Some((2, 3))).await?;
    let want: Vec<String> = apps.iter().skip(3).take(3).cloned().collect();
    ensure!(
        media_ids(&page) == want,
        "apps page 2 of 3: {:?}, expected {want:?}",
        media_ids(&page)
    );
    let paging = &page["pagination"];
    ensure!(
        paging["page"] == 2 && paging["limit"] == want.len() && paging["count"] == apps.len(),
        "apps page 2 of 3: pagination {paging}"
    );
    let up_next = browse_media(ctx, "up_next", None).await?;
    let queue = media_ids(&up_next);
    ensure!(
        queue.iter().all(|id| id.starts_with("queue:")),
        "Up Next ids: {queue:?}"
    );
    let count = up_next["pagination"]["count"].as_u64();
    ensure!(
        count.is_some_and(|c| c >= queue.len() as u64),
        "Up Next: {} items, pagination {}",
        queue.len(),
        up_next["pagination"]
    );
    Ok(format!(
        "root with {} items, {} apps, page 2 of 3 apps right, {} Up Next items",
        expected.len(),
        apps.len(),
        count.unwrap_or_default()
    ))
}

fn read_config(ctx: &Ctx) -> Result<Value, Fail> {
    let text = std::fs::read_to_string(ctx.driver.config_file())?;
    serde_json::from_str(&text).map_err(|e| Fail::new(format!("config.json: {e}")))
}

fn device_config(ctx: &Ctx) -> Result<Value, Fail> {
    read_config(ctx)?
        .as_array()
        .and_then(|a| a.iter().find(|d| d["key"] == ctx.key.as_str()).cloned())
        .ok_or_else(|| Fail::new("the device is not in config.json"))
}

/// The address that the user entered for the device, as the configure page shows it. Empty
/// without one: sending a found address would make it an entered address.
fn manual_address(ctx: &Ctx) -> Result<String, Fail> {
    let device = device_config(ctx)?;
    if device["manual_address"] != true {
        return Ok(String::new());
    }
    Ok(device["address"].as_str().unwrap_or_default().to_owned())
}

/// Change the options of the device in the setup.
async fn set_options(ctx: &mut Ctx, global_volume: bool) -> Result<(), Fail> {
    let address = manual_address(ctx)?;
    // The page comes after a scan.
    let page = menu_action(ctx, "configure_device", 15).await?;
    ensure!(
        field_ids(&page).contains(&"global_volume".to_owned()),
        "configure page: {page}"
    );
    ctx.client
        .answer(json!({
            "address": address,
            "global_volume": global_volume.to_string(),
            "device": "",
        }))
        .await?;
    ctx.client.setup_done(10).await
}

pub async fn configure(ctx: &mut Ctx) -> Check {
    set_options(ctx, false).await?;
    let off = device_config(ctx)?["global_volume"] == false;
    set_options(ctx, true).await?;
    let on = device_config(ctx)?["global_volume"] == true;
    ensure!(off && on, "global_volume not saved: off {off}, on {on}");
    wait_available(ctx, 20).await?;
    Ok("global_volume saved".into())
}

/// Back up, then restore the backup.
pub async fn backup_restore(ctx: &mut Ctx) -> Check {
    let key = ctx.key.clone();
    let ids = entity_ids(ctx).await?;
    let page = menu_action(ctx, "backup", 10).await?;
    let backup = field_value(&page, "uc.config")
        .filter(|b| !b.is_empty())
        .ok_or_else(|| Fail::new("no backup text"))?;
    let parsed: Value =
        serde_json::from_str(&backup).map_err(|e| Fail::new(format!("backup text: {e}")))?;
    ensure!(
        parsed[0]["key"] == key.as_str(),
        "backup has another device"
    );
    // The backup page changes nothing.
    ctx.client.answer(json!({ "uc.config": backup })).await?;
    ctx.client.setup_done(10).await?;
    let page = menu_action(ctx, "restore", 10).await?;
    ensure!(
        field_ids(&page).contains(&"uc.config".to_owned()),
        "restore page: {page}"
    );
    ctx.client.answer(json!({ "uc.config": backup })).await?;
    ctx.client.setup_done(20).await?;
    let after = entity_ids(ctx).await?;
    ensure!(after == ids, "entities differ after the restore");
    subscribe_all(ctx).await?;
    wait_available(ctx, 30).await?;
    Ok(format!("backup of {} characters restored", backup.len()))
}

/// The device key and the configuration file of the driver after the base steps, for
/// [`after_stop`].
pub struct Good {
    key: String,
    config: String,
}

impl Good {
    /// Read the state after the base steps. `None` if the configuration file cannot be read.
    pub async fn read(ctx: &Ctx) -> Option<Self> {
        let config = tokio::fs::read_to_string(ctx.driver.config_file())
            .await
            .ok()?;
        Some(Self {
            key: ctx.key.clone(),
            config,
        })
    }
}

/// Time in ms that the driver gets to end Siri after the end message of [`after_stop`].
const SIRI_RELEASE_MS: u64 = 1000;

/// The error of `first`, of `second`, or both joined with "; ".
fn join_errors(first: Result<(), Fail>, second: Result<(), Fail>) -> Result<(), Fail> {
    match (first, second) {
        (Ok(()), second) => second,
        (first, Ok(())) => first,
        (Err(a), Err(b)) => Err(Fail::new(format!("{}; {}", a.msg, b.msg))),
    }
}

/// Get the driver ready for the end steps after a signal stopped the checks. The stopped
/// check can leave the driver stopped, started without `RUST_LOG`, in a setup flow, in standby,
/// in a voice session or with a changed configuration file. So an open voice session gets its
/// end message, which makes the driver release Siri, the driver is stopped, the device key and
/// the configuration file of [`Ctx::good`] are set back (they are left as they are after a stop
/// in the base steps), and the driver is started with a new Remote connection. Then it waits
/// until the media player is available. Apart from the end of Siri, nothing is sent to the Apple
/// TV here.
pub async fn after_stop(ctx: &mut Ctx) -> Result<(), Fail> {
    if let Some(session) = ctx.voice_session.take() {
        // A stopped check can leave the driver stopped: then the message cannot be sent.
        let sent = ctx
            .client
            .send_binary(voice_message(&Voice::End, session))
            .await;
        if sent.is_ok() {
            let _ = ctx.client.listen_ms(SIRI_RELEASE_MS).await;
        }
    }
    ctx.driver.stop().await;
    let file = match &ctx.good {
        Some(good) => {
            ctx.key.clone_from(&good.key);
            let path = ctx.driver.config_file();
            // The file has the credentials: `write_private` sets mode 600.
            crate::oracle::write_private(&path, &good.config)
                .map_err(|e| Fail::new(format!("{} not set back: {}", path.display(), e.msg)))
        }
        None => Ok(()),
    };
    let started = async {
        restart(ctx).await?;
        // Without a key, the stop came before the `entities` step.
        if ctx.key.is_empty() {
            return Ok(());
        }
        subscribe_all(ctx).await?;
        wait_available(ctx, 30).await.map(drop)
    }
    .await;
    join_errors(file, started)
}

/// Start the driver again and connect a new Remote. It does not start the driver after a line
/// of an AirPlay password that the Apple TV did not accept, see [`no_refused_password`].
async fn restart(ctx: &mut Ctx) -> Result<(), Fail> {
    no_refused_password(ctx)?;
    ctx.driver.start().await?;
    ctx.reconnect().await
}

/// Number of apps in the media player source list.
fn app_count(ctx: &Ctx) -> usize {
    ctx.client
        .attr(&ctx.mp(), "source_list")
        .and_then(Value::as_array)
        .map_or(0, Vec::len)
}

/// Number of apps in the cache file of the driver for this device. `None` if the file is
/// missing or not valid.
fn cached_apps(ctx: &Ctx) -> Option<usize> {
    let file = ctx.driver.dir.join(format!("cache_{}.json", ctx.key));
    let text = std::fs::read_to_string(file).ok()?;
    let cache: Value = serde_json::from_str(&text).ok()?;
    cache.get("apps")?.as_array().map(Vec::len)
}

/// Driver log line at the end of a stop by SIGTERM.
const DRIVER_STOPPED: &str = "Stopped";

/// `unsubscribe_events` with no entity ids ends all subscriptions: no awake Remote uses the
/// device, so the driver disconnects. A new subscription connects it again.
pub async fn unsubscribe_all(ctx: &mut Ctx) -> Check {
    let mark = ctx.driver.log_len();
    ctx.client
        .request_ok("unsubscribe_events", json!({ "entity_ids": [] }))
        .await?;
    let disconnected = wait_log(ctx, mark, LINK_DISCONNECT, 5).await;
    // Time for the close.
    ctx.client.listen(1).await?;
    // Subscribe again also after a failure, so the next steps get the events.
    let mark = ctx.driver.log_len();
    let start = Instant::now();
    subscribe_all(ctx).await?;
    let joined = wait_joined(ctx, mark, start, 15).await;
    disconnected?;
    let took = joined?;
    let state = wait_available(ctx, 10).await?;
    Ok(format!(
        "the driver disconnected after the unsubscribe, full connect {took} ms after the new \
         subscription, state {state}"
    ))
}

/// The driver stops by itself after SIGTERM, with the [`DRIVER_STOPPED`] line and exit code 0.
/// After the start it has the same entities and the apps of the cache file.
pub async fn driver_restart(ctx: &mut Ctx) -> Check {
    let ids = entity_ids(ctx).await?;
    // Wait for the app list, then for the driver to save it to the cache file before the stop.
    // The list can be empty after a restore.
    let deadline = Instant::now() + Duration::from_secs(10);
    while app_count(ctx) == 0 && Instant::now() < deadline {
        ctx.client.listen_ms(200).await?;
    }
    let mut before = app_count(ctx);
    if before > 0 {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut cached = cached_apps(ctx);
        while cached != Some(before) {
            ensure!(
                Instant::now() < deadline,
                "the driver did not save the cache: cache_{}.json after 10 s: {}, {before} apps \
                 expected",
                ctx.key,
                cached.map_or_else(
                    || "missing or not valid".to_owned(),
                    |n| format!("{n} apps")
                )
            );
            ctx.client.listen_ms(200).await?;
            // The list can still change while the driver saves it.
            before = app_count(ctx);
            cached = cached_apps(ctx);
        }
    }
    let mp = ctx.mp();
    let mark = ctx.driver.log_len();
    let exit = ctx.driver.stop().await;
    // Read before the restart: the new driver writes to the same log.
    let stopped_line = driver_log(&ctx.driver, mark)
        .entries()
        .any(|l| l.message == DRIVER_STOPPED);
    let start = Instant::now();
    restart(ctx).await?;
    let after = entity_ids(ctx).await?;
    ensure!(after == ids, "entities differ after the restart");
    subscribe_all(ctx).await?;
    ensure!(
        exit.is_some_and(|e| e.success()),
        "the driver did not end by itself with exit code 0 after SIGTERM: {exit:?}"
    );
    ensure!(
        stopped_line,
        "no {DRIVER_STOPPED:?} line in the driver log after SIGTERM"
    );
    // The first states come from the cache, before the Apple TV answers.
    if ctx.client.attr(&mp, "state").is_none() {
        ctx.client.wait_attr(&mp, "state", 10, |_| true).await?;
    }
    let cached = app_count(ctx);
    let state = wait_available(ctx, 30).await?;
    let took = start.elapsed().as_millis();
    let apps = if before == 0 {
        "apps not tested: the driver showed no apps before the restart".to_owned()
    } else {
        let after = cached;
        ensure!(
            after == before,
            "{after} apps from the cache, {before} before the restart"
        );
        format!("{after} apps from the cache")
    };
    let mut fresh = "";
    if ctx.oracle.is_some()
        && let Err(e) = verify(ctx, 10).await
    {
        // The second connection can keep an old paused item that a new connection does not
        // get. Compare once more with a new second connection.
        let old_item = mismatches(ctx).await.is_ok_and(|(diff, _)| {
            !diff.is_empty()
                && diff
                    .iter()
                    .all(|d| d.starts_with("source ") || d.starts_with("media_title "))
        }) && compare_oracle(ctx)
            .is_some_and(|o| o.playback_state() != Some(PlaybackState::Playing));
        if !old_item {
            return Err(e);
        }
        reconnect_oracle(ctx).await.map_err(|r| {
            if r.skip {
                Fail::new(format!("{}; second connection not open again: {r}", e.msg))
            } else {
                Fail::new(format!("{}; {r}", e.msg))
            }
        })?;
        verify(ctx, 10)
            .await
            .map_err(|e| Fail::new(format!("{} (with a new second connection)", e.msg)))?
            .note_only();
        fresh = ", second connection opened again: it had an old item";
    }
    Ok(format!("state {state} after {took} ms, {apps}{fresh}"))
}

/// Start the driver again, with or without `RUST_LOG`, and connect a new Remote. Waits until the
/// media player is available. It does not start the driver after a line of an AirPlay password
/// that the Apple TV did not accept, see [`no_refused_password`].
async fn restart_ready(ctx: &mut Ctx, rust_log: RustLog) -> Result<(), Fail> {
    no_refused_password(ctx)?;
    ctx.driver.launch(rust_log).await?;
    ctx.reconnect().await?;
    subscribe_all(ctx).await?;
    wait_available(ctx, 30).await.map(|_| ())
}

/// Value of the log level page: debug for the driver, ratv and `ucr-integration`.
const DRIVER_DEBUG: &str = "driver:debug";

/// The Remote goes to standby and wakes, so the driver and ratv connect again and log.
async fn wake_again(ctx: &mut Ctx) -> Result<(), Fail> {
    remote_sleep(ctx).await?;
    let mark = ctx.driver.log_len();
    ctx.client.send_event("exit_standby").await?;
    wait_joined(ctx, mark, Instant::now(), 15).await?;
    // Time for the lines after the connect.
    ctx.client.listen(2).await
}

/// Choose `level` on the log level page of the configuration mode.
async fn save_log_level(ctx: &mut Ctx, level: &str) -> Result<(), Fail> {
    let page = menu_action(ctx, "log_level", 10).await?;
    ensure!(
        field_ids(&page).iter().any(|f| f == "uc.log_level"),
        "log level page without uc.log_level: {page}"
    );
    ctx.client.answer(json!({ "uc.log_level": level })).await?;
    ctx.client.setup_done(20).await
}

/// Write `before` back to the file at `path`. `None` removes the file, because there was none
/// before.
async fn restore_file(path: &std::path::Path, before: Option<&[u8]>) -> Result<(), Fail> {
    match before {
        Some(bytes) => tokio::fs::write(path, bytes).await,
        None => match tokio::fs::remove_file(path).await {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        },
    }
    .map_err(|e| Fail::new(format!("{} not set back: {e}", path.display())))
}

/// Start the driver with no chosen log level and choose debug for the driver in the setup: the
/// driver and ratv must write debug lines. The driver starts without `RUST_LOG`, so only the
/// chosen level gives debug lines.
async fn debug_log_checks(ctx: &mut Ctx) -> Check {
    ctx.driver.stop().await;
    let path = ctx.driver.dir.join(LEVEL_FILE);
    restore_file(&path, None).await?;
    restart_ready(ctx, RustLog::Unset).await?;

    save_log_level(ctx, DRIVER_DEBUG).await?;
    let mark = ctx.driver.log_len();
    wake_again(ctx).await?;
    let (driver, ratv) = RawLog::since(&ctx.driver, mark).debug_lines();
    ensure!(
        driver > 0 && ratv > 0,
        "{driver} driver and {ratv} ratv debug lines after debug was chosen"
    );
    Ok(format!("debug: {driver} driver, {ratv} ratv debug lines"))
}

/// The log level page of the setup. At the end, on all paths, the level file is set back and
/// the driver is started again with `RUST_LOG`.
pub async fn debug_log(ctx: &mut Ctx) -> Check {
    let level_file = ctx.driver.dir.join(LEVEL_FILE);
    let before = match tokio::fs::read(&level_file).await {
        Ok(bytes) => Some(bytes),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(Fail::new(format!("{}: {e}", level_file.display()))),
    };
    let result = debug_log_checks(ctx).await;
    ctx.driver.stop().await;
    let file = restore_file(&level_file, before.as_deref()).await;
    // Start the driver also when the check fails, so the next steps have a driver.
    let started = restart_ready(ctx, RustLog::Set).await;
    // The check error comes first, then the errors from setting things back.
    let after: Vec<String> = [file.err(), started.err()]
        .into_iter()
        .flatten()
        .map(|e| e.msg)
        .collect();
    match result {
        Ok(note) if after.is_empty() => Ok(note),
        Ok(_) => Err(Fail::new(after.join("; "))),
        Err(mut e) => {
            for msg in after {
                e.msg.push_str("; ");
                e.msg.push_str(&msg);
            }
            Err(e)
        }
    }
}

pub async fn config_file(ctx: &mut Ctx) -> Check {
    let device = device_config(ctx)?;
    for field in [
        "id",
        "key",
        "name",
        "known_ids",
        "credentials",
        "global_volume",
    ] {
        ensure!(device.get(field).is_some(), "config.json has no {field}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = tokio::fs::metadata(ctx.driver.config_file())
            .await?
            .permissions()
            .mode()
            & 0o777;
        ensure!(mode == 0o600, "config.json mode {mode:o}");
    }
    let cache = ctx.driver.dir.join(format!("cache_{}.json", ctx.key));
    ensure!(cache.exists(), "no cache file");
    Ok(format!(
        "address {}, mode 600, cache file",
        device["address"]
    ))
}

pub async fn broken_config(ctx: &mut Ctx) -> Check {
    let good = tokio::fs::read_to_string(ctx.driver.config_file()).await?;
    ctx.driver.stop().await;
    tokio::fs::write(ctx.driver.config_file(), "[{\"broken\": ").await?;
    let result = async {
        restart(ctx).await?;
        ctx.client
            .request_ok("get_driver_version", Value::Null)
            .await?;
        ensure!(ctx.driver.alive(), "the driver ended");
        let moved = bad_files(ctx).len();
        ensure!(moved == 1, "{moved} moved files");
        Ok("the driver runs, the file was moved".to_owned())
    }
    .await;
    ctx.driver.stop().await;
    for file in bad_files(ctx) {
        let _ = tokio::fs::remove_file(file).await;
    }
    // The file has the credentials: `write_private` sets mode 600.
    crate::oracle::write_private(&ctx.driver.config_file(), &good)?;
    restart(ctx).await?;
    subscribe_all(ctx).await?;
    // The check error is reported before an error of this wait.
    let ready = wait_available(ctx, 30).await;
    let note = result?;
    ready?;
    Ok(note)
}

fn bad_files(ctx: &Ctx) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(&ctx.driver.dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with(BAD_CONFIG))
        .map(|e| e.path())
        .collect()
}

/// Open a new second connection, then close the old one and use the new one. Waits 3 s for the
/// state of the new connection. A connect failure is a skip with the connect error, and the old
/// connection stays.
async fn reconnect_oracle(ctx: &mut Ctx) -> Result<(), Fail> {
    let address = ctx.opt.address.ok_or_else(|| Fail::new("no address"))?;
    let new = Oracle::connect(address, &ctx.opt.credentials)
        .await
        .map_err(|e| Fail::skip(e.msg))?;
    if let Some(old) = ctx.oracle.replace(new) {
        old.close().await;
    }
    // Time for the new connection to get the state of the Apple TV, like in `states`.
    ctx.client.listen(3).await
}

/// FAIL if a driver connection to the Apple TV closed after `mark`, when the second connection
/// started.
fn driver_kept(ctx: &Ctx, mark: LogMark) -> Result<(), Fail> {
    let closed = closed_lines(&ctx.driver, mark);
    ensure!(
        closed.is_empty(),
        "a driver connection closed when the second connection started: {closed}"
    );
    Ok(())
}

/// Driver log lines when the connection to the Apple TV closes.
/// The `]` before "connection closed" leaves out "Home Screen clear ended: connection closed".
const CLOSED: [&str; 3] = ["] connection closed", "Companion closed", "Mrp closed"];

/// The owner restarts the Apple TV. The driver must connect again. Only with `--only`.
pub async fn atv_restart(ctx: &mut Ctx) -> Check {
    turn_on(ctx).await?;
    let mark = ctx.driver.log_len();
    let text = "Restart the Apple TV: Settings > System > Restart.";
    let keys = Ask::Action {
        done: "the restart started",
        skip: SKIP_CHECK,
    };
    match ask(ctx, keys, text).await? {
        Answer::Done => {}
        Answer::NoTerminal => return Err(Fail::skip(NO_TERMINAL)),
        Answer::NoInput => return Err(Fail::skip("no restart (no input)")),
        Answer::Skip | Answer::Yes | Answer::No => return Err(Fail::skip("no restart")),
    }
    let start = Instant::now();
    let deadline = start + Duration::from_secs(300);
    let mut tail = LogTail::new(mark);
    while !tail.read(&ctx.driver).has_any(&CLOSED) {
        ensure!(Instant::now() < deadline, "no closed line in 300 s");
        ctx.client.listen_ms(200).await?;
    }
    let closed_ms = start.elapsed().as_millis();
    // A command while the connection is down is answered OK. The driver logs why it did
    // nothing, or that it connects for the command.
    let down = ctx.driver.log_len();
    let remote = ctx.remote();
    let code = command_code(
        ctx,
        "remote",
        &remote,
        "send_cmd",
        json!({ "command": "HOME" }),
    )
    .await?;
    ensure!(code == 200, "HOME after the close: code {code}");
    wait_log_any(ctx, down, &[NOT_CONNECTED, CONNECT_FOR_COMMAND], 3)
        .await
        .map_err(|e| Fail::new(format!("HOME after the close: {}", e.msg)))?;
    let mut full = FullConnect::default();
    let joined_ms = loop {
        // Only a connect after the closed line counts.
        let log = tail.read(&ctx.driver);
        let joined = log
            .first_with(&CLOSED)
            .is_some_and(|at| joined(&log.lines_from(at)));
        if let Some(ms) = full.confirmed(joined, start) {
            break ms;
        }
        ensure!(
            full.waits() || Instant::now() < deadline,
            "closed after {closed_ms} ms, no full connect in 300 s"
        );
        ctx.client.listen_ms(200).await?;
    };
    ctx.client.refresh_states().await?;
    let left = deadline.saturating_duration_since(Instant::now()).as_secs();
    let state = wait_available(ctx, left.max(10)).await?;
    let available = start.elapsed().as_millis();
    // The second connection closed with the restart.
    let oracle = match reconnect_oracle(ctx).await {
        Ok(()) => String::new(),
        Err(e) if e.skip => format!(", second connection not open again: {e}"),
        Err(e) => {
            return Err(Fail::new(format!(
                "closed after {closed_ms} ms, connected after {joined_ms} ms, {state} after \
                 {available} ms, second connection open again, then: {e}"
            )));
        }
    };
    Ok(format!(
        "closed after {closed_ms} ms, HOME after the close answered 200 and logged not \
         connected, connected after {joined_ms} ms, {state} after {available} ms{oracle}"
    ))
}

/// Time the driver connection stays up before the cut in [`conn_lost`], so that its loss is the
/// loss of a stable connection: `RetryPolicy::stable_after` of `ucr-integration` (30 s), with a
/// margin.
const STABLE_WAIT: Duration = Duration::from_secs(32);

/// Driver log line when a stable connection was lost and the driver connects again at once.
const STABLE_RECONNECT: &str = "connection was stable, reconnecting at once";

/// Driver log lines when a connect failed. In [`conn_lost`], the entities may be unavailable
/// only after one of them.
const CONNECT_FAILED: [&str; 3] = [
    "] connect failed: ",
    "] not found on the network",
    "] network not ready",
];

/// Longest wait in [`conn_lost`] for a closed line after the cut starts. The TCP keepalive of
/// ratv finds a dead connection in about 25 s.
const CLOSE_WAIT: Duration = Duration::from_secs(90);

/// Longest wait in [`conn_lost`] for a failed connect after the closed line, while the network
/// is still cut.
const FAIL_WAIT: Duration = Duration::from_secs(30);

/// Longest wait in [`conn_lost`] for a full connect after the network is back.
const REJOIN_WAIT: Duration = Duration::from_secs(120);

/// The first entity of `ids` seen `UNAVAILABLE`, and whether `log` had a failed connect at that
/// time. Keeps the first one in `seen`.
fn note_unavailable(
    ctx: &Ctx,
    ids: &BTreeSet<String>,
    log: &DriverLog,
    seen: &mut Option<(String, bool)>,
) {
    if seen.is_none()
        && let Some(id) = ids.iter().find(|id| ctx.client.was_unavailable(id))
    {
        *seen = Some((id.clone(), log.has_any(&CONNECT_FAILED)));
    }
}

/// The owner cuts the network of the Apple TV while the driver connection is stable, and keeps
/// it cut until the sim asks to connect it again. After the closed line the entities keep their
/// state while the driver connects again at once: they may be unavailable only after that
/// connect failed. When the network is back, the driver must connect again. Only with
/// `--only conn_lost`.
pub async fn conn_lost(ctx: &mut Ctx) -> Check {
    if !terminal() {
        return Err(Fail::skip(NO_TERMINAL));
    }
    turn_on(ctx).await?;
    let ids = entity_ids(ctx).await?;
    // The driver connection must be up, with both protocols.
    {
        let log = driver_log(&ctx.driver, ctx.driver.log_start());
        let up = log
            .last_with(&[CONNECTED])
            .is_some_and(|at| !log.lines_from(at).has_any(&CLOSED));
        ensure!(
            up && joined(&log),
            "the driver is not connected with both protocols"
        );
    }
    let mark = ctx.driver.log_len();
    crate::out(format_args!(
        "\n  The sim waits {} s, so that the driver connection is stable.",
        STABLE_WAIT.as_secs()
    ));
    let stable_at = Instant::now() + STABLE_WAIT;
    let mut tail = LogTail::new(mark);
    while Instant::now() < stable_at {
        ctx.client.listen_ms(500).await?;
        let closed = tail.read(&ctx.driver).lines_with(&CLOSED).join(" | ");
        ensure!(closed.is_empty(), "closed before the cut: {closed}");
    }
    ctx.client.clear_events();
    let text = "After Enter, cut the network of the Apple TV (turn off its Wi-Fi or unplug its \
                network cable) and keep it cut until the sim asks you to connect it again. That \
                can take up to 2 minutes. Keep this computer on the network.";
    let keys = Ask::Action {
        done: "start the cut",
        skip: SKIP_CHECK,
    };
    match ask(ctx, keys, text).await? {
        Answer::Done => {}
        Answer::NoTerminal => return Err(Fail::skip(NO_TERMINAL)),
        Answer::NoInput => return Err(Fail::skip("no cut (no input)")),
        Answer::Skip | Answer::Yes | Answer::No => return Err(Fail::skip("no cut")),
    }
    let cut = Instant::now();
    crate::out(format_args!(
        "  The sim waits up to {} s for the driver to see the closed connection.",
        CLOSE_WAIT.as_secs()
    ));
    let close_by = cut + CLOSE_WAIT;
    // Whether a connect had failed when an entity was first seen UNAVAILABLE.
    let mut unavailable: Option<(String, bool)> = None;
    let closed_at = loop {
        let log = tail.read(&ctx.driver);
        if let Some(at) = log.first_with(&CLOSED) {
            break at;
        }
        ensure!(
            !ids.iter().any(|id| ctx.client.was_unavailable(id)),
            "an entity was UNAVAILABLE before the closed line"
        );
        ensure!(
            Instant::now() < close_by,
            "no closed line {} s after the cut started",
            CLOSE_WAIT.as_secs()
        );
        ctx.client.listen_ms(200).await?;
    };
    let closed_ms = cut.elapsed().as_millis();
    crate::out(format_args!(
        "  The driver saw the closed connection after {} s. The sim waits up to {} s for its \
         connect to fail while the network is cut.",
        closed_ms / 1000,
        FAIL_WAIT.as_secs()
    ));
    let fail_by = Instant::now() + FAIL_WAIT;
    while Instant::now() < fail_by {
        let log = tail.read(&ctx.driver).lines_from(closed_at);
        note_unavailable(ctx, &ids, &log, &mut unavailable);
        if log.has_any(&CONNECT_FAILED) && unavailable.is_some() {
            break;
        }
        ctx.client.listen_ms(200).await?;
    }
    let text = "Connect the network of the Apple TV again.";
    let keys = Ask::Action {
        done: "the network of the Apple TV is back",
        skip: SKIP_CHECK,
    };
    match ask(ctx, keys, text).await? {
        Answer::Done => {}
        Answer::NoTerminal => return Err(Fail::skip(NO_TERMINAL)),
        Answer::NoInput => return Err(Fail::skip("network not back (no input)")),
        Answer::Skip | Answer::Yes | Answer::No => return Err(Fail::skip("network not back")),
    }
    let back = Instant::now();
    let rejoin_by = back + REJOIN_WAIT;
    let mut full = FullConnect::default();
    let joined_ms = loop {
        let log = tail.read(&ctx.driver).lines_from(closed_at);
        ensure!(
            !log.contains(PAIRING_INVALID),
            "the pairing failed after the cut: {}",
            log.lines_with(&[PAIRING_INVALID]).join(" | ")
        );
        note_unavailable(ctx, &ids, &log, &mut unavailable);
        if let Some(ms) = full.confirmed(joined(&log), back) {
            break ms;
        }
        ensure!(
            full.waits() || Instant::now() < rejoin_by,
            "no full connect {} s after the network came back",
            REJOIN_WAIT.as_secs()
        );
        ctx.client.listen_ms(200).await?;
    };
    let log = driver_log(&ctx.driver, mark).lines_from(closed_at);
    let lines = log.lines_with(&CLOSED).join(" | ");
    let all_closed = log.contains("] connection closed");
    ensure!(
        !all_closed || log.contains(STABLE_RECONNECT),
        "the loss was not handled as the loss of a stable connection: no {STABLE_RECONNECT:?} \
         line. Closed: {lines}"
    );
    let failed = log.lines_with(&CONNECT_FAILED).join(" | ");
    let kept = match unavailable {
        None => "the entities kept their state".to_owned(),
        Some((id, true)) => format!("{id} UNAVAILABLE after a failed connect: {failed}"),
        Some((id, false)) => {
            return Err(Fail::new(format!(
                "{id} UNAVAILABLE before a connect failed. Closed: {lines}"
            )));
        }
    };
    ctx.client.refresh_states().await?;
    let state = wait_available(ctx, 10).await?;
    let how = if all_closed {
        "connection closed"
    } else {
        "one protocol closed"
    };
    // The second connection closed with the cut.
    let oracle = match reconnect_oracle(ctx).await {
        Ok(()) => String::new(),
        Err(e) => format!(", second connection not open again: {e}"),
    };
    Ok(format!(
        "{how} {closed_ms} ms after the cut started ({lines}), {kept}, full connect {joined_ms} \
         ms after the network came back, {state} now{oracle}"
    ))
}

/// Text of a command error while the pairing is not valid.
const PAIRING_ERROR: &str = "Pairing is not valid, pair the Apple TV again";

/// How long the driver must stay without a new connect after the rejected pairing.
const NO_RETRY_WAIT: Duration = Duration::from_secs(20);

/// The credentials with another secret key: each hex digit of the key part is changed. `None`
/// if the text has no key part.
fn wrong_credentials(credentials: &str) -> Option<String> {
    let mut parts: Vec<&str> = credentials.split(':').collect();
    let key = parts.get(1).filter(|k| !k.is_empty())?;
    let changed: String = key
        .chars()
        .map(|c| {
            c.to_digit(16)
                .and_then(|d| char::from_digit(d ^ 1, 16))
                .unwrap_or(c)
        })
        .collect();
    parts[1] = &changed;
    Some(parts.join(":"))
}

/// The driver starts with a wrong secret key in its copy of `config.json`. The Apple TV must
/// reject it: the driver logs [`PAIRING_INVALID`] once, tries no new connect, answers a command
/// with code 503, `DEVICE_UNAUTHORIZED` and [`PAIRING_ERROR`], and the remove page marks the
/// device. Then the owner pairs the device again through _Pair a device again_ with the PIN on
/// the Apple TV, and the device must connect with the same entities. When the driver shows the
/// password page in place of the PIN page, the answer is the password of [`PASSWORD_VAR`], see
/// [`send_password`]. After a failure, the config file from before is set back. Only with
/// `--only wrong_creds`.
pub async fn wrong_creds(ctx: &mut Ctx) -> Check {
    if !terminal() {
        return Err(Fail::skip(NO_TERMINAL));
    }
    let path = ctx.driver.config_file();
    let good = tokio::fs::read_to_string(&path).await?;
    let result = wrong_creds_run(ctx, &good).await;
    if result.is_err() {
        ctx.driver.stop().await;
        crate::oracle::write_private(&path, &good)
            .map_err(|e| Fail::new(format!("{} not set back: {}", path.display(), e.msg)))?;
        restart(ctx).await?;
        subscribe_all(ctx).await?;
        wait_available(ctx, 30).await?;
    }
    result
}

async fn wrong_creds_run(ctx: &mut Ctx, good: &str) -> Check {
    let ids = entity_ids(ctx).await?;
    let device = device_config(ctx)?;
    let name = device["name"].as_str().unwrap_or_default().to_owned();
    let wrong = device["credentials"]
        .as_str()
        .and_then(wrong_credentials)
        .ok_or_else(|| Fail::new("no credentials with a key part in config.json"))?;
    let mut config: Value =
        serde_json::from_str(good).map_err(|e| Fail::new(format!("config.json: {e}")))?;
    let entry = config
        .as_array_mut()
        .and_then(|a| a.iter_mut().find(|d| d["key"] == ctx.key.as_str()))
        .ok_or_else(|| Fail::new("the device is not in config.json"))?;
    entry["credentials"] = Value::String(wrong.clone());
    ctx.driver.stop().await;
    let text = serde_json::to_string_pretty(&config).map_err(|e| Fail::new(e.to_string()))?;
    crate::oracle::write_private(&ctx.driver.config_file(), &text)?;
    let mark = ctx.driver.log_len();
    restart(ctx).await?;
    subscribe_all(ctx).await?;
    wait_log(ctx, mark, PAIRING_INVALID, 30)
        .await
        .map_err(|e| {
            let failed = driver_log(&ctx.driver, mark)
                .lines_with(&["connect failed"])
                .join(" | ");
            Fail::new(format!("{}. Connect errors: {failed}", e.msg))
        })?;
    let rejected = Instant::now();
    // A command must not start a connect.
    let remote = ctx.remote();
    let (response, _) = ctx
        .client
        .command("remote", &remote, "send_cmd", json!({ "command": "MENU" }))
        .await?;
    let code = response["code"].as_u64().unwrap_or_default();
    let error = response["msg_data"].to_string();
    ensure!(
        code == 503
            && response["msg_data"]["code"] == "DEVICE_UNAUTHORIZED"
            && error.contains(PAIRING_ERROR),
        "command while the pairing is not valid: code {code}, {error}"
    );
    while rejected.elapsed() < NO_RETRY_WAIT {
        ctx.client.listen_ms(500).await?;
    }
    let log = driver_log(&ctx.driver, mark);
    let tries = log.lines_with(&[PAIRING_INVALID]).len();
    ensure!(
        tries == 1 && !log.has_any(&[CONNECTED]),
        "{tries} rejected connects in {} s, connected: {}",
        NO_RETRY_WAIT.as_secs(),
        log.has_any(&[CONNECTED])
    );
    let state = mp_state(ctx);
    // The remove page lists the configured devices with the mark.
    let menu = start_advanced_setup(ctx, true).await?;
    ensure!(
        field_ids(&menu).contains(&"uc.action".to_owned()),
        "configuration mode page: {menu}"
    );
    ctx.client.answer(json!({ "uc.action": "remove" })).await?;
    let page = ctx.client.next_page(10).await?;
    let mark_text = format!("! {name} ({}): Pair again", ctx.key);
    let marked = page.to_string().contains(&mark_text);
    abort_open_setup(ctx).await?;
    ensure!(marked, "no \"{mark_text}\" on the remove page: {page}");
    // Pair again.
    let page = menu_action(ctx, "pair", 30).await?;
    if has_password_field(&page) {
        // The Apple TV announces `Require Password`: it shows no PIN.
        let next = send_password(ctx, Instant::now()).await?;
        ensure!(next.is_none(), "page after the password: {next:?}");
    } else {
        ensure!(
            field_ids(&page).contains(&"pin".to_owned()),
            "PIN page: {page}"
        );
        crate::out("Type the PIN shown on the Apple TV and press Enter:");
        let pin = read_pin(ctx).await?;
        ctx.client.answer(json!({ "pin": pin })).await?;
        ctx.client.setup_done(30).await?;
    }
    let after = entity_ids(ctx).await?;
    ensure!(after == ids, "entities differ after pairing again");
    let credentials = device_config(ctx)?["credentials"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    ensure!(
        !credentials.is_empty() && credentials != wrong,
        "config.json has no new credentials"
    );
    subscribe_all(ctx).await?;
    let now = wait_available(ctx, 30).await?;
    Ok(format!(
        "rejected once, no new connect in {} s, command 503, state {state}, remove page marks \
         the device; paired again, same {} entities, {now} now",
        NO_RETRY_WAIT.as_secs(),
        ids.len()
    ))
}

// ---------------------------------------------------------------- AirPlay password

/// Start text of the `airplay_password` step with `--wrong-password`.
const WRONG_PASSWORD_START: &str = "--wrong-password: after the step with the right password \
    passed, the driver starts with a wrong AirPlay password. It sends 1 wrong password to the \
    Apple TV, or 2 when one connect sends it twice. The Apple TV locks its password check after \
    7 wrong passwords.";

/// `good`, the text of a `config.json` of the driver, with the AirPlay password of the device of
/// this run set to `password`, or without one.
fn config_with_password(ctx: &Ctx, good: &str, password: Option<&str>) -> Result<String, Fail> {
    let mut config: Value =
        serde_json::from_str(good).map_err(|e| Fail::new(format!("config.json: {e}")))?;
    let device = config
        .as_array_mut()
        .and_then(|a| a.iter_mut().find(|d| d["key"] == ctx.key.as_str()))
        .and_then(Value::as_object_mut)
        .ok_or_else(|| Fail::new("the device is not in config.json"))?;
    match password {
        Some(password) => {
            device.insert(
                PASSWORD_FIELD.to_owned(),
                Value::String(password.to_owned()),
            );
        }
        None => {
            device.remove(PASSWORD_FIELD);
        }
    }
    serde_json::to_string_pretty(&config).map_err(|e| Fail::new(e.to_string()))
}

/// Stop the driver, write `text` as its `config.json`, start it and subscribe like a Remote, so
/// the driver connects. `what` names the file for the log of the tool, without the password.
/// Returns the log mark of the start.
async fn start_with_config(
    ctx: &mut Ctx,
    text: &str,
    begin: Instant,
    what: &str,
) -> Result<LogMark, Fail> {
    ctx.driver.stop().await;
    // The file has the credentials: `write_private` sets mode 600.
    crate::oracle::write_private(&ctx.driver.config_file(), text)?;
    let mark = ctx.driver.log_len();
    step_line(begin, &format!("the driver starts with {what}"));
    restart(ctx).await?;
    subscribe_all(ctx).await?;
    Ok(mark)
}

/// Set the `config.json` of the driver back to `good`, start the driver and wait until the
/// media player is available. For the end of a check that changed the file. The file is set
/// back also when the driver is not started, see [`restart`].
async fn config_back(ctx: &mut Ctx, good: &str) -> Result<(), Fail> {
    ctx.driver.stop().await;
    let path = ctx.driver.config_file();
    crate::oracle::write_private(&path, good)
        .map_err(|e| Fail::new(format!("{} not set back: {}", path.display(), e.msg)))?;
    restart(ctx).await?;
    subscribe_all(ctx).await?;
    wait_available(ctx, 30).await.map(drop)
}

/// The result of a check, with the error of the work after it. The check error comes first.
fn with_cleanup(result: Check, after: Result<(), Fail>) -> Check {
    match (result, after) {
        (result, Ok(())) => result,
        (Ok(_), Err(after)) => Err(after),
        (Err(mut e), Err(after)) => {
            e.msg.push_str("; ");
            e.msg.push_str(&after.msg);
            Err(e)
        }
    }
}

/// Check that the driver lines of `log` have one password error, of the case `case`
/// ([`PASSWORD_NEEDED`] or [`PASSWORD_NOT_ACCEPTED`]), with the levels of the driver: outside
/// the MRP join one line at WARN; in the join the WARN line of the failed join, then one line at
/// INFO. Returns which of the two it was.
fn one_password_error(log: &DriverLog, case: &str) -> Result<&'static str, Fail> {
    let lines: Vec<_> = log.matches(&PASSWORD_LINES).collect();
    let [line] = lines.as_slice() else {
        let lines: Vec<&str> = lines.iter().map(|l| l.line).collect();
        return Err(Fail::new(format!(
            "{} password lines, not one: {}",
            lines.len(),
            lines.join(" | ")
        )));
    };
    ensure!(
        line.message.contains(case),
        "the password line is not '{case}': {}",
        line.line
    );
    if line.message.contains(MRP_NOT_CONNECTED) {
        ensure!(line.level == "WARN", "not at WARN: {}", line.line);
        return Ok("one warning, outside the MRP join");
    }
    ensure!(line.level == "INFO", "not at INFO: {}", line.line);
    let joins: Vec<_> = log.matches(&[MRP_JOIN_FAILED]).collect();
    ensure!(
        joins.len() == 1 && joins[0].level == "WARN",
        "{} lines of a failed MRP join, not one at WARN",
        joins.len()
    );
    Ok("the warning of the failed MRP join and one info line")
}

/// True if the remove page of the setup marks the device with [`PASSWORD_MARK`]. The setup is
/// aborted after the page. With one configured device, only the remove page has the device list.
async fn password_marked(ctx: &mut Ctx) -> Result<bool, Fail> {
    let device = device_config(ctx)?;
    let name = device["name"].as_str().unwrap_or_default();
    let menu = start_advanced_setup(ctx, true).await?;
    ensure!(
        field_ids(&menu).contains(&"uc.action".to_owned()),
        "configuration mode page: {menu}"
    );
    ctx.client.answer(json!({ "uc.action": "remove" })).await?;
    let page = ctx.client.next_page(10).await?;
    abort_open_setup(ctx).await?;
    let mark_text = format!("! {name} ({}): {PASSWORD_MARK}", ctx.key);
    Ok(page.to_string().contains(&mark_text))
}

/// A Remote asks for the device: the tool sends the standby and the wake of the Remote. The
/// driver disconnects, then connects again. Returns the log mark of the wake.
async fn remote_asks(ctx: &mut Ctx, begin: Instant) -> Result<LogMark, Fail> {
    step_line(begin, "enter_standby is sent");
    remote_sleep(ctx).await?;
    let mark = ctx.driver.log_len();
    ctx.client.clear_events();
    step_line(begin, "exit_standby is sent");
    ctx.client.send_event("exit_standby").await?;
    Ok(mark)
}

/// Wait up to 30 s for a password line of the driver after `mark`, then 5 s more for lines that
/// follow. Returns the driver lines after `mark`.
async fn wait_password_line(ctx: &mut Ctx, mark: LogMark) -> Result<DriverLog, Fail> {
    wait_log_any(ctx, mark, &PASSWORD_LINES, 30)
        .await
        .map_err(|e| {
            Fail::new(format!(
                "{}. Is Require Password on in the AirPlay settings of the Apple TV?",
                e.msg
            ))
        })?;
    ctx.client.listen(5).await?;
    Ok(driver_log(&ctx.driver, mark))
}

/// The driver stays connected after a password error: the media player is not `UNAVAILABLE`,
/// was not since the last [`Client::clear_events`], and `log` shows no full connect.
fn connected_without_mrp(ctx: &Ctx, log: &DriverLog) -> Result<String, Fail> {
    let state = mp_state(ctx);
    ensure!(
        state != "UNAVAILABLE",
        "the media player is UNAVAILABLE after the password error"
    );
    not_unavailable(ctx, "the password error")?;
    ensure!(
        !joined(log),
        "the driver log shows a full connect after the password error"
    );
    Ok(state)
}

/// The driver connects MRP with the AirPlay password of [`PASSWORD_VAR`] in its copy of
/// `config.json`. Only with `--wrong-password`, and only after that step passed, the driver
/// then starts with a wrong password, see [`wrong_password_steps`]. At the end, also after a
/// failure, the file is set back. It makes no pairing. Only with `--only airplay_password`.
pub async fn airplay_password(ctx: &mut Ctx) -> Check {
    let Some(password) = crate::oracle::airplay_password() else {
        return Err(Fail::skip(format!(
            "{PASSWORD_VAR} is not set: set it to the AirPlay password of the Apple TV"
        )));
    };
    let password = password.expose_secret();
    if ctx.opt.wrong_password {
        crate::out(WRONG_PASSWORD_START);
    }
    let begin = Instant::now();
    let good = tokio::fs::read_to_string(ctx.driver.config_file()).await?;
    let mut result = right_password_step(ctx, &good, password, begin).await;
    if ctx.opt.wrong_password
        && let Ok(right) = &result
    {
        let wrong = wrong_password_steps(ctx, &good, &wrong_password(password), begin).await;
        // The lines of the wrong password are expected: they do not stop the run, and the
        // driver starts again with the file from before.
        ctx.wrong_lines = driver_log(&ctx.driver, LogMark::START).count(&REFUSED_LINES);
        result = wrong.map(|wrong| format!("{right}; {wrong}"));
    }
    let back = config_back(ctx, &good).await;
    with_cleanup(result, back)
}

/// The driver starts with `password`, the password of [`PASSWORD_VAR`], in its copy of
/// `config.json`: MRP must connect, and the driver must log no password line.
async fn right_password_step(ctx: &mut Ctx, good: &str, password: &str, begin: Instant) -> Check {
    let text = config_with_password(ctx, good, Some(password))?;
    let what = format!("the password of {PASSWORD_VAR} in its config.json");
    let mark = start_with_config(ctx, &text, begin, &what).await?;
    let connected = wait_joined(ctx, mark, Instant::now(), 30).await;
    let lines = driver_log(&ctx.driver, mark)
        .lines_with(&PASSWORD_LINES)
        .join(" | ");
    ensure!(
        lines.is_empty(),
        "the driver has a password line with the password of {PASSWORD_VAR}: {lines}"
    );
    let ms = connected.map_err(|e| Fail::new(format!("after the driver start: {}", e.msg)))?;
    step_line(begin, "the driver log shows Companion and MRP connected");
    Ok(format!(
        "MRP connects with the password of {PASSWORD_VAR}, {ms} ms after the driver start"
    ))
}

/// The driver starts with the wrong password `wrong` in its copy of `config.json`. It must log
/// one password error with the text of a password that is not accepted, stay connected without
/// MRP, and the remove page must mark the device. Then the tool sends a standby and a wake of
/// the Remote: the driver must connect without MRP and log no new password line. The driver
/// sends 1 wrong password, or 2 when one connect sends it twice.
async fn wrong_password_steps(ctx: &mut Ctx, good: &str, wrong: &str, begin: Instant) -> Check {
    let text = config_with_password(ctx, good, Some(wrong))?;
    let mark = start_with_config(ctx, &text, begin, "a wrong password in its config.json").await?;
    wait_available(ctx, 30).await?;
    ctx.client.clear_events();
    let log = wait_password_line(ctx, mark).await?;
    step_line(begin, "the driver logged the password error");
    let lines = one_password_error(&log, PASSWORD_NOT_ACCEPTED)?;
    let state = connected_without_mrp(ctx, &log)?;
    ensure!(
        password_marked(ctx).await?,
        "the remove page does not mark the device with \"{PASSWORD_MARK}\""
    );
    step_line(begin, "the remove page marks the device");
    let mark = remote_asks(ctx, begin).await?;
    wait_log(ctx, mark, CONNECTED, 20).await?;
    ctx.client.listen(5).await?;
    let log = driver_log(&ctx.driver, mark);
    let new = log
        .lines_with(&[
            PASSWORD_NEEDED,
            PASSWORD_NOT_ACCEPTED,
            PASSWORD_LOCKED,
            MRP_JOIN_FAILED,
        ])
        .join(" | ");
    ensure!(
        new.is_empty(),
        "a new password line after the standby and the wake: {new}"
    );
    ensure!(
        log.contains(PROTOCOL_MISSING) && !joined(&log),
        "no line of a connection without MRP after the wake"
    );
    not_unavailable(ctx, "the wake")?;
    ensure!(
        password_marked(ctx).await?,
        "the device is not marked anymore after the standby and the wake"
    );
    step_line(begin, "connected without MRP, no new password line");
    Ok(format!(
        "a wrong password: {lines}, state {state}, the remove page marks the device; after a \
         standby and a wake: connected without MRP, no new password line, still marked"
    ))
}

/// Start text of the `airplay_password_setting` step.
const SETTING_START: &str = "airplay_password_setting: this check lets the driver connect \
    without an AirPlay password while the Apple TV requires one. These connects send no \
    password; it is not known if they count toward the lock of the password check of the Apple \
    TV. The check sends no wrong password when the Apple TV gets the password of \
    AIRPLAY_PASSWORD at each cue. The second connection uses Companion only from here on.";

/// Ask the person to change `Require Password` on the Apple TV, which no command can do, and
/// wait for the confirmation. The cue and the confirmation are logged with their times.
async fn setting_cue(ctx: &mut Ctx, begin: Instant, text: &str) -> Result<(), Fail> {
    step_line(begin, &format!("cue: {text}"));
    let keys = Ask::Action {
        done: "the setting is as the cue says",
        skip: SKIP_CHECK,
    };
    match ask(ctx, keys, text).await? {
        Answer::Done => {
            step_line(begin, "the person confirmed the cue");
            Ok(())
        }
        other => Err(Fail::skip(other.not_done("the input ended"))),
    }
}

/// What the driver log shows of its MRP connection in the 5 s after a change of the setting.
/// `mark` is the log mark before the cue.
async fn mrp_after_change(ctx: &mut Ctx, mark: LogMark) -> Result<String, Fail> {
    ctx.client.listen(5).await?;
    let closed = closed_lines(&ctx.driver, mark);
    Ok(if closed.is_empty() {
        "the open MRP connection stayed".to_owned()
    } else {
        format!("a connection closed ({closed})")
    })
}

/// A Remote asks for a device without a stored password while the Apple TV requires one: the
/// driver must log one line of a needed password, stay connected without MRP, and the remove
/// page must mark the device. Returns which lines the driver logged.
async fn marked_after_ask(ctx: &mut Ctx, begin: Instant) -> Result<&'static str, Fail> {
    let mark = remote_asks(ctx, begin).await?;
    let log = wait_password_line(ctx, mark).await?;
    let lines = one_password_error(&log, PASSWORD_NEEDED)?;
    connected_without_mrp(ctx, &log)?;
    ensure!(
        password_marked(ctx).await?,
        "the remove page does not mark the device with \"{PASSWORD_MARK}\""
    );
    step_line(
        begin,
        "the device is marked, the log has the line of a needed password, MRP is not open",
    );
    Ok(lines)
}

/// A Remote asks for the device, and MRP must connect: the driver log shows a full connect and
/// no password line, and the remove page does not mark the device. Returns the ms from the wake
/// to the full connect.
async fn open_after_ask(ctx: &mut Ctx, begin: Instant) -> Result<u128, Fail> {
    let mark = remote_asks(ctx, begin).await?;
    let ms = wait_joined(ctx, mark, Instant::now(), 30).await?;
    open_without_mark(ctx, mark).await?;
    step_line(begin, "MRP is open, the device is not marked");
    Ok(ms)
}

/// After a full connect: the driver log after `mark` has no password line, and the remove page
/// does not mark the device.
async fn open_without_mark(ctx: &mut Ctx, mark: LogMark) -> Result<(), Fail> {
    let lines = driver_log(&ctx.driver, mark)
        .lines_with(&PASSWORD_LINES)
        .join(" | ");
    ensure!(lines.is_empty(), "a password line: {lines}");
    ensure!(
        !password_marked(ctx).await?,
        "the remove page still marks the device with \"{PASSWORD_MARK}\" while MRP is open"
    );
    Ok(())
}

/// Store `password` with _Configure a device_, as a user does for a marked device. The page must
/// have the password field and [`PASSWORD_ASKED`]. MRP must connect at once, without a new
/// connect of the device, and the mark must end. Returns the ms from the answer to the full
/// connect.
async fn store_password(ctx: &mut Ctx, password: &str, begin: Instant) -> Result<u128, Fail> {
    let address = manual_address(ctx)?;
    let global_volume = device_config(ctx)?["global_volume"] == true;
    // The page comes after a scan.
    let page = menu_action(ctx, "configure_device", 15).await?;
    if !has_password_field(&page) || !page.to_string().contains(PASSWORD_ASKED) {
        abort(ctx).await?;
        return Err(Fail::new(format!(
            "configure page without the password field or \"{PASSWORD_ASKED}\": {page}"
        )));
    }
    let mark = ctx.driver.log_len();
    let start = Instant::now();
    step_line(
        begin,
        &format!("the password of {PASSWORD_VAR} is stored with Configure a device"),
    );
    ctx.client
        .answer(json!({
            "address": address,
            "global_volume": global_volume.to_string(),
            "device": "",
            PASSWORD_FIELD: password,
        }))
        .await?;
    ctx.client.setup_done(10).await?;
    let ms = wait_joined(ctx, mark, start, 30).await?;
    ensure!(
        device_config(ctx)?[PASSWORD_FIELD].is_string(),
        "config.json has no {PASSWORD_FIELD}"
    );
    open_without_mark(ctx, mark).await?;
    step_line(begin, "MRP is open, the device is not marked");
    Ok(ms)
}

/// What kinds of characters `password` has, for the report. The password itself is not shown.
fn password_kinds(password: &str) -> String {
    let yes = |found: bool| if found { "yes" } else { "no" };
    format!(
        "the password of {PASSWORD_VAR} has letters outside ASCII: {}, a space: {}, other \
         characters that are no letters or digits: {}",
        yes(!password.is_ascii()),
        yes(password.contains(' ')),
        yes(password
            .chars()
            .any(|c| c.is_ascii() && c != ' ' && !c.is_ascii_alphanumeric()))
    )
}

/// The driver follows the `Require Password` setting of the Apple TV. A person turns the
/// setting on and off on a cue, because no command can do it. The tool sends the standby and
/// the wake of the Remote and the setup steps itself, logs each action with its time, and
/// checks the mark, the log lines and MRP after each one.
///
/// The driver starts with a copy of `config.json` without an AirPlay password, and the file is
/// set back at the end, also after a failure. The second connection uses Companion only from
/// the start of this check, see [`turn_mrp_off`]. The check sends no wrong password when the
/// person sets the password of [`PASSWORD_VAR`] on the Apple TV. Only with
/// `--only airplay_password_setting`.
pub async fn airplay_password_setting(ctx: &mut Ctx) -> Check {
    if !terminal() {
        return Err(Fail::skip(NO_TERMINAL));
    }
    let Some(password) = crate::oracle::airplay_password() else {
        return Err(Fail::skip(format!(
            "{PASSWORD_VAR} is not set: set it to the AirPlay password that the Apple TV gets \
             in this check"
        )));
    };
    crate::out(SETTING_START);
    turn_mrp_off();
    if ctx.oracle.is_some() {
        reconnect_oracle(ctx).await?;
    }
    let good = tokio::fs::read_to_string(ctx.driver.config_file()).await?;
    let result = setting_steps(ctx, &good, password.expose_secret()).await;
    let back = config_back(ctx, &good).await;
    with_cleanup(result, back)
}

/// The steps of [`airplay_password_setting`], in the order of the device test. Each result goes
/// to the notes of the step.
async fn setting_steps(ctx: &mut Ctx, good: &str, password: &str) -> Check {
    let begin = Instant::now();
    let var = PASSWORD_VAR;
    ctx.notes.push(password_kinds(password));

    setting_cue(
        ctx,
        begin,
        "Make sure that Require Password is OFF in the AirPlay settings of the Apple TV.",
    )
    .await?;
    let text = config_with_password(ctx, good, None)?;
    let what = "no AirPlay password in its config.json";
    let mark = start_with_config(ctx, &text, begin, what).await?;
    let ms = wait_joined(ctx, mark, Instant::now(), 30).await?;
    open_without_mark(ctx, mark).await?;
    ctx.notes.push(format!(
        "1. setting off, no stored password: MRP open {ms} ms after the driver start, no mark"
    ));

    let on = format!(
        "Turn Require Password ON in the AirPlay settings of the Apple TV, and set its password \
         to the value of {var}."
    );
    let mark = ctx.driver.log_len();
    setting_cue(ctx, begin, &on).await?;
    let kept = mrp_after_change(ctx, mark).await?;
    ctx.notes.push(format!("2. setting turned on: {kept}"));

    let lines = marked_after_ask(ctx, begin).await?;
    ctx.notes.push(format!(
        "3. a Remote asks: {lines} of a needed password, connected without MRP, marked"
    ));

    setting_cue(ctx, begin, "Turn Require Password OFF on the Apple TV.").await?;
    let ms = open_after_ask(ctx, begin).await?;
    ctx.notes.push(format!(
        "4. setting off, a Remote asks: MRP open after {ms} ms, the mark ended"
    ));

    let on_again = format!(
        "Turn Require Password ON again on the Apple TV, and set its password to the value of \
         {var} again."
    );
    setting_cue(ctx, begin, &on_again).await?;
    let lines = marked_after_ask(ctx, begin).await?;
    ctx.notes.push(format!(
        "5. setting on again, a Remote asks: {lines} of a needed password, marked"
    ));

    let ms = store_password(ctx, password, begin).await?;
    ctx.notes.push(format!(
        "6. the password stored with Configure a device: MRP open after {ms} ms, the mark ended"
    ));

    let mark = ctx.driver.log_len();
    setting_cue(ctx, begin, "Turn Require Password OFF on the Apple TV.").await?;
    let kept = mrp_after_change(ctx, mark).await?;
    ctx.notes.push(format!("7. setting turned off: {kept}"));
    let ms = open_after_ask(ctx, begin).await?;
    ctx.notes.push(format!(
        "8. setting off, a Remote asks: MRP open after {ms} ms with the password stored"
    ));
    Ok("the driver follows the Require Password setting, see the notes".into())
}

/// Part of the driver log line of an MRP connect that the Apple TV refused because it allows
/// only people of its home.
const ACCESS_LINE: &str = "the Apple TV allows only people of its home";

/// Mark of a device whose Apple TV allows only people of its home, in the device list of the
/// setup.
const ACCESS_MARK: &str = "Change Allow Access on the Apple TV";

/// Part of the text of the configure page of a device with [`ACCESS_MARK`].
const ACCESS_NOTE: &str = "to get media info, volume and outputs";

/// Driver log line of a pairing that was not started for home-only access.
const PAIRING_NOT_STARTED: &str = "pairing not started: ";

/// Start text of the `home_only_access` step.
const ACCESS_START: &str = "home_only_access: a person changes Allow Access in the AirPlay \
    settings of the Apple TV on each cue. The check sends no PIN and no password, and makes no \
    new pairing. The second connection uses Companion only from here on.";

/// True if the remove page of the setup marks the device with [`ACCESS_MARK`]. The setup is
/// aborted after the page.
async fn access_marked(ctx: &mut Ctx) -> Result<bool, Fail> {
    let device = device_config(ctx)?;
    let name = device["name"].as_str().unwrap_or_default();
    let menu = start_advanced_setup(ctx, true).await?;
    ensure!(
        field_ids(&menu).contains(&"uc.action".to_owned()),
        "configuration mode page: {menu}"
    );
    ctx.client.answer(json!({ "uc.action": "remove" })).await?;
    let page = ctx.client.next_page(10).await?;
    abort_open_setup(ctx).await?;
    let mark_text = format!("! {name} ({}): {ACCESS_MARK}", ctx.key);
    Ok(page.to_string().contains(&mark_text))
}

/// A Remote asks for the device while the Apple TV allows only people of its home: the driver
/// must log one line of the refusal, stay connected without MRP, mark the device on the remove
/// page and show the text on the configure page. Returns which lines the driver logged.
async fn refused_after_ask(ctx: &mut Ctx, begin: Instant) -> Result<&'static str, Fail> {
    let mark = remote_asks(ctx, begin).await?;
    wait_log(ctx, mark, ACCESS_LINE, 30).await.map_err(|e| {
        Fail::new(format!(
            "{}. Is Allow Access set to Only People Sharing This Home?",
            e.msg
        ))
    })?;
    ctx.client.listen(5).await?;
    let log = driver_log(&ctx.driver, mark);
    let lines: Vec<_> = log.matches(&[ACCESS_LINE]).collect();
    let [line] = lines.as_slice() else {
        let lines: Vec<&str> = lines.iter().map(|l| l.line).collect();
        return Err(Fail::new(format!(
            "{} lines of the refusal, not one: {}",
            lines.len(),
            lines.join(" | ")
        )));
    };
    let which = if line.message.contains(MRP_NOT_CONNECTED) {
        ensure!(line.level == "WARN", "not at WARN: {}", line.line);
        "one warning, outside the MRP join"
    } else {
        ensure!(line.level == "INFO", "not at INFO: {}", line.line);
        let joins: Vec<_> = log.matches(&[MRP_JOIN_FAILED]).collect();
        ensure!(
            joins.len() == 1 && joins[0].level == "WARN",
            "{} lines of a failed MRP join, not one at WARN",
            joins.len()
        );
        "the warning of the failed MRP join and one info line"
    };
    connected_without_mrp(ctx, &log)?;
    ensure!(
        access_marked(ctx).await?,
        "the remove page does not mark the device with \"{ACCESS_MARK}\""
    );
    let page = menu_action(ctx, "configure_device", 15).await?;
    abort(ctx).await?;
    ensure!(
        page.to_string().contains(ACCESS_NOTE),
        "configure page without the text of the mark: {page}"
    );
    step_line(
        begin,
        "the device is marked, the configure page has the text, MRP is not open",
    );
    Ok(which)
}

/// A Remote asks for the device, and MRP must connect: the driver log shows a full connect and
/// no line of a refusal, and the remove page does not mark the device. Returns the ms from the
/// wake to the full connect.
async fn allowed_after_ask(ctx: &mut Ctx, begin: Instant) -> Result<u128, Fail> {
    let mark = remote_asks(ctx, begin).await?;
    let ms = wait_joined(ctx, mark, Instant::now(), 30).await?;
    let lines = driver_log(&ctx.driver, mark)
        .lines_with(&[ACCESS_LINE])
        .join(" | ");
    ensure!(lines.is_empty(), "a line of a refusal: {lines}");
    ensure!(
        !access_marked(ctx).await?,
        "the remove page still marks the device with \"{ACCESS_MARK}\" while MRP is open"
    );
    step_line(begin, "MRP is open, the device is not marked");
    Ok(ms)
}

/// _Pair a device again_ while the Apple TV announces home-only access: the setup must end with
/// an authorization error and without a PIN page or a password page, and the driver must log
/// that the pairing was not started.
async fn pair_again_not_started(ctx: &mut Ctx, begin: Instant) -> Result<(), Fail> {
    let mark = ctx.driver.log_len();
    let menu = start_advanced_setup(ctx, true).await?;
    ensure!(
        field_ids(&menu).contains(&"uc.action".to_owned()),
        "configuration mode page: {menu}"
    );
    step_line(begin, "Pair a device again is chosen");
    ctx.client.answer(json!({ "uc.action": "pair" })).await?;
    let stop = loop {
        let event = ctx.client.next_setup(30).await?;
        if let Some(input) = event["require_user_action"]["input"].as_object() {
            let page = Value::Object(input.clone());
            if field_ids(&page) == ["uc.device"] {
                let key = ctx.key.clone();
                ctx.client.answer(json!({ "uc.device": key })).await?;
                continue;
            }
            abort(ctx).await?;
            return Err(Fail::new(format!(
                "a page showed, so the pairing started: {page}"
            )));
        }
        if is_stop(&event) {
            break event;
        }
    };
    let text = stop.to_string();
    ensure!(
        stop["state"] != "OK" && text.contains("AUTHORIZATION_ERROR"),
        "the setup did not end with AUTHORIZATION_ERROR: {text}"
    );
    ensure!(
        driver_log(&ctx.driver, mark).contains(PAIRING_NOT_STARTED),
        "no driver log line with '{PAIRING_NOT_STARTED}'"
    );
    step_line(
        begin,
        "the setup ended with AUTHORIZATION_ERROR, no pairing",
    );
    Ok(())
}

/// The driver follows the `Allow Access` setting of the Apple TV. A person changes the setting
/// on a cue, because no command can do it. The tool sends the standby and the wake of the
/// Remote and the setup steps itself, logs each action with its time, and checks the mark, the
/// log lines and MRP after each one. The second connection uses Companion only from the start
/// of this check, see [`turn_mrp_off`]. It sends no PIN and no password, and makes no new
/// pairing. Only with `--only home_only_access`.
pub async fn home_only_access(ctx: &mut Ctx) -> Check {
    if !terminal() {
        return Err(Fail::skip(NO_TERMINAL));
    }
    crate::out(ACCESS_START);
    turn_mrp_off();
    if ctx.oracle.is_some() {
        reconnect_oracle(ctx).await?;
    }
    let begin = Instant::now();

    setting_cue(
        ctx,
        begin,
        "Make sure that Allow Access is Everyone in the AirPlay settings of the Apple TV.",
    )
    .await?;
    let ms = allowed_after_ask(ctx, begin).await?;
    ctx.notes.push(format!(
        "1. Everyone, a Remote asks: MRP open after {ms} ms, no mark"
    ));

    let mark = ctx.driver.log_len();
    setting_cue(
        ctx,
        begin,
        "Set Allow Access to Only People Sharing This Home on the Apple TV.",
    )
    .await?;
    let kept = mrp_after_change(ctx, mark).await?;
    ctx.notes.push(format!("2. home only set: {kept}"));

    let lines = refused_after_ask(ctx, begin).await?;
    ctx.notes.push(format!(
        "3. a Remote asks: {lines}, connected without MRP, marked, text on the configure page"
    ));

    let lines = refused_after_ask(ctx, begin).await?;
    ctx.notes
        .push(format!("4. a Remote asks again: {lines}, still marked"));

    pair_again_not_started(ctx, begin).await?;
    ctx.notes.push(
        "5. Pair a device again: ended with AUTHORIZATION_ERROR, no page, no pairing".to_owned(),
    );

    setting_cue(ctx, begin, "Set Allow Access to Everyone on the Apple TV.").await?;
    let ms = allowed_after_ask(ctx, begin).await?;
    ctx.notes.push(format!(
        "6. Everyone, a Remote asks: MRP open after {ms} ms, the mark ended"
    ));
    Ok("the driver follows the Allow Access setting, see the notes".into())
}

/// Bundle id of YouTube.
const YOUTUBE: &str = "com.google.ios.youtube";

/// Time from the start of `select_source` in which `source` must stay the opened app. It ends
/// before the driver's `LAUNCH_GRACE` (5 s): after that, a screen event clears the opened app on
/// purpose.
const LAUNCH_WINDOW_MS: u64 = 4500;

/// A video in a third-party app (YouTube) shows its app and title on the driver. The owner opens
/// the app, so the driver must get the app from the Apple TV, not from its own launch. Then, with
/// the video paused, `select_source` opens Settings and `source` must stay Settings for
/// [`LAUNCH_WINDOW_MS`]. Needs a person, so only with `--only third_party`.
pub async fn third_party(ctx: &mut Ctx) -> Check {
    if !terminal() {
        return Err(Fail::skip(NO_TERMINAL));
    }
    // Before `turn_on`: it reads Companion of the second connection, which can be closed.
    reopen_oracle(ctx).await?;
    turn_on(ctx).await?;
    let o = oracle_mrp(ctx)?;
    let youtube = o
        .oracle()
        .app_name(YOUTUBE)
        .map(str::to_owned)
        .ok_or_else(|| Fail::skip("YouTube is not installed"))?;
    let settings = o
        .oracle()
        .app_name(SETTINGS)
        .map(str::to_owned)
        .ok_or_else(|| Fail::new("no Settings app"))?;
    let mp = ctx.mp();
    ensure!(
        has_value(ctx, &mp, "source_list", &youtube),
        "{youtube} is not in the source list"
    );
    let text = format!(
        "On the Apple TV, open {youtube}, start a video and wait until the video plays, after \
         any ads."
    );
    let keys = Ask::Action {
        done: "it plays",
        skip: SKIP_CHECK,
    };
    match ask(ctx, keys, &text).await? {
        Answer::Done => {}
        Answer::NoTerminal => return Err(Fail::skip(NO_TERMINAL)),
        Answer::NoInput => return Err(Fail::skip("no video started (no input)")),
        Answer::Skip | Answer::Yes | Answer::No => return Err(Fail::skip("no video started")),
    }
    reopen_mrp(ctx).await;
    // The second connection first: without app and title there, the driver cannot show them.
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        // App and title of now playing come over MRP: without it the check skips.
        let o = oracle_mrp(ctx)?;
        if o.active_app() == Some(youtube.as_str()) && o.missing(Content::Playing).is_none() {
            break;
        }
        if Instant::now() >= deadline {
            let now = o.now_text().unwrap_or_else(|| "nothing".into());
            let app = o.app_text().unwrap_or_else(|| "none".into());
            return Err(Fail::new(format!(
                "the second connection shows {now} (app {app}) after 30 s, not a {youtube} item \
                 that plays and has a title"
            )));
        }
        ctx.client.listen_ms(500).await?;
    }
    ctx.client.wait_text(&mp, "state", 10, "PLAYING").await?;
    ctx.client.wait_text(&mp, "source", 10, &youtube).await?;
    let title = ctx
        .client
        .wait_attr(&mp, "media_title", 10, |v| {
            // The app name is the title without a media title.
            v.as_str().is_some_and(|t| !t.is_empty() && t != youtube)
        })
        .await?;
    let title = title.as_str().unwrap_or_default().to_owned();
    mp_command(ctx, "PAUSE", json!({})).await?;
    ctx.client.wait_text(&mp, "state", 5, "PAUSED").await?;
    wait_playback(ctx, PlaybackState::Paused).await?.note_only();
    // The paused item should stay in now playing. An MRP update must not replace the opened app.
    let opened = Instant::now();
    let end = opened + Duration::from_millis(LAUNCH_WINDOW_MS);
    mp_command(ctx, "select_source", json!({ "source": settings })).await?;
    let shown_by = opened + Duration::from_secs(10);
    while ctx.client.attr(&mp, "source").and_then(Value::as_str) != Some(settings.as_str()) {
        ensure!(
            Instant::now() < shown_by,
            "{settings} not shown in 10 s, source {:?}",
            ctx.client.text(&mp, "source")
        );
        ctx.client.listen_ms(100).await?;
    }
    let shown = opened.elapsed().as_millis();
    if Instant::now() >= end {
        return Err(Fail::skip(format!(
            "{settings} shown after {shown} ms, no time left to check the source"
        )));
    }
    while Instant::now() < end {
        ctx.client.listen_ms(200).await?;
        if ctx.client.attr(&mp, "source").and_then(Value::as_str) != Some(settings.as_str()) {
            let source = ctx.client.text(&mp, "source");
            let shows = match compare_oracle(ctx) {
                Some(o) => format!(
                    "the second connection shows {} (app {})",
                    o.now_text().unwrap_or_else(|| "nothing".into()),
                    o.app_text().unwrap_or_else(|| "none".into())
                ),
                None => format!("what the Apple TV plays is not known: {NO_ORACLE_MRP}"),
            };
            return Err(Fail::new(format!(
                "source changed from {settings} to {source:?} after {} ms with {youtube} \
                 paused, {shows}",
                opened.elapsed().as_millis()
            )));
        }
    }
    // Without the paused item, nothing from YouTube can update now playing in the window, so the
    // check proves less.
    let item = match oracle(ctx)?.mrp().map(MrpView::has_item) {
        Some(true) => "the paused item stayed".to_owned(),
        Some(false) => "the paused item is gone".to_owned(),
        None => format!("item unknown: {NO_ORACLE_MRP}"),
    };
    press(ctx, "HOME").await?;
    Ok(format!(
        "{youtube} shows {title:?} on the driver, {settings} shown after {shown} ms and stayed \
         until {LAUNCH_WINDOW_MS} ms, {item}"
    ))
}

// ---------------------------------------------------------------- end

pub async fn restore_power(ctx: &mut Ctx) -> Check {
    if ctx.was_on || mp_state(ctx) == "OFF" {
        return Ok(String::new());
    }
    mp_command(ctx, "off", json!({})).await?;
    ctx.client.wait_text(&ctx.mp(), "state", 15, "OFF").await?;
    Ok("off sent, the driver shows OFF again, like at the start".into())
}

/// Start of the name the driver gives a config file it cannot read.
const BAD_CONFIG: &str = "config.json.bad-";

/// Part of the driver line at ERROR when the driver moved a config file it cannot read to a
/// [`BAD_CONFIG`] file.
const MOVED_LINE: &str = "The file was moved to";

/// Characters of the secret key that the `log` step searches for. A part of the key is enough
/// to find it.
const SECRET_PART_LEN: usize = 24;

/// The first [`SECRET_PART_LEN`] characters of the secret key in credentials text
/// `ltpk:ltsk:accessory_id:client_id`. `None` if the key part is missing or shorter.
fn secret_part(credentials: &str) -> Option<&str> {
    credentials.split(':').nth(1)?.get(..SECRET_PART_LEN)
}

pub async fn log(ctx: &mut Ctx) -> Check {
    let text = RawLog::whole(&ctx.driver);
    // After a failed setup the driver may have no config, so also use the source file.
    let mut secrets = Vec::new();
    let mut passwords = Vec::new();
    for path in [ctx.driver.config_file(), ctx.opt.config.clone()] {
        let text = match tokio::fs::read_to_string(&path).await {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(Fail::new(format!("{}: {e}", path.display()))),
        };
        let config: Value = serde_json::from_str(&text)
            .map_err(|e| Fail::new(format!("{}: {e}", path.display())))?;
        secrets.extend(
            config
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|d| d["credentials"].as_str().and_then(secret_part))
                .map(str::to_owned),
        );
        passwords.extend(
            config
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|d| d[PASSWORD_FIELD].as_str())
                .map(str::to_owned),
        );
    }
    ensure!(
        !secrets.is_empty(),
        "no secret key to search for in the log"
    );
    ensure!(
        !secrets.iter().any(|s| text.contains_anywhere(s)),
        "the log contains the secret key of the credentials"
    );
    ensure!(
        !passwords.iter().any(|s| text.contains_anywhere(s)),
        "the log contains a stored AirPlay password"
    );
    // The broken file check causes one ERROR line.
    let errors: Vec<&str> = text
        .level_lines("ERROR")
        .filter(|l| !(l.is_driver() && l.message.contains(MOVED_LINE)))
        .map(|l| l.line)
        .collect();
    let warnings: Vec<&str> = text.level_lines("WARN").map(|l| l.line).collect();
    for line in errors.iter().chain(&warnings) {
        crate::out(format_args!("      {line}"));
    }
    if let Some(line) = text.panic_line() {
        return Err(Fail::new(format!(
            "the driver panicked: {line}; {} ERROR lines in the log",
            errors.len()
        )));
    }
    ensure!(errors.is_empty(), "{} ERROR lines in the log", errors.len());
    Ok(format!(
        "{} warnings, no errors, no credentials. Log: {}",
        warnings.len(),
        ctx.driver.log_display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::log::{code_part, test_line as line};

    fn log_of(raw: &str) -> DriverLog {
        DriverLog::from_raw(raw)
    }

    fn quick_wake_of(raw: &str) -> Result<(), String> {
        after_quick_wake(&log_of(raw))
    }

    fn joined_of(raw: &str) -> bool {
        joined(&log_of(raw))
    }

    fn clear_ended_of(raw: &str) -> bool {
        clear_ended(&log_of(raw))
    }

    #[test]
    fn clear_ended_uses_the_last_line() {
        let clear = line(HOME_CLEAR);
        let left = line(HOME_LEFT);
        let closed = line(HOME_CLOSED);
        assert!(!clear_ended_of(""));
        assert!(!clear_ended_of(&clear));
        assert!(clear_ended_of(&left));
        assert!(clear_ended_of(&closed));
        assert!(clear_ended_of(&format!("{clear}{left}")));
        assert!(!clear_ended_of(&format!("{left}{clear}")));
        assert!(clear_ended_of(&format!("{left}{clear}{closed}")));
        assert!(!clear_ended_of(&format!("{closed}{clear}")));
        assert!(!clear_ended_of(&format!("{clear}{closed}{clear}")));
        let wake = line(WAKE_CLEAR);
        assert!(!clear_ended_of(&wake));
        assert!(clear_ended_of(&format!("{wake}{left}")));
        assert!(!clear_ended_of(&format!("{left}{wake}")));
    }

    #[test]
    fn voice_messages() {
        let begin = [
            0x0a, 0x0d, 0x08, 0x07, 0x12, 0x09, 0x08, 0x01, 0x10, 0x80, 0x7d, 0x18, 0x02, 0x20,
            0x01,
        ];
        assert_eq!(begin.as_slice(), voice_message(&Voice::Begin, 7));
        assert_eq!(
            [0x12, 0x06, 0x08, 0x07, 0x12, 0x02, 0x01, 0x02].as_slice(),
            voice_message(&Voice::Data(&[1, 2]), 7)
        );
        assert_eq!(
            [0x1a, 0x02, 0x08, 0x07].as_slice(),
            voice_message(&Voice::End, 7)
        );
        // A session id of more than 7 bits needs two bytes.
        assert_eq!(
            [0x1a, 0x03, 0x08, 0xe7, 0x24].as_slice(),
            voice_message(&Voice::End, 4711)
        );
    }

    /// A WAV file with a `JUNK` chunk of odd size before `fmt `, like `say` writes one.
    fn wav(channels: u16, rate: u32, data: &[u8]) -> Vec<u8> {
        let mut w = b"RIFF\0\0\0\0WAVE".to_vec();
        w.extend_from_slice(b"JUNK\x03\0\0\0abc\0");
        w.extend_from_slice(b"fmt \x10\0\0\0");
        w.extend_from_slice(&1_u16.to_le_bytes());
        w.extend_from_slice(&channels.to_le_bytes());
        w.extend_from_slice(&rate.to_le_bytes());
        w.extend_from_slice(&(rate * 2).to_le_bytes());
        w.extend_from_slice(&2_u16.to_le_bytes());
        w.extend_from_slice(&16_u16.to_le_bytes());
        w.extend_from_slice(b"data");
        w.extend_from_slice(&u32::try_from(data.len()).unwrap().to_le_bytes());
        w.extend_from_slice(data);
        w
    }

    #[test]
    fn quiet_trimmed() {
        let pcm = |s: &[i16]| s.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>();
        let block = |v: i16| vec![v; QUIET_BLOCK];
        let blocks = |v: i16, n: usize| vec![v; n * QUIET_BLOCK];
        // Room noise up to 450, below 1/16 of the peak: quiet.
        let mut samples = [blocks(300, 5), block(-450)].concat();
        let lead = samples.len();
        // Speech of 4 loud blocks, one with quiet samples inside.
        samples.extend([block(9000), block(-3000), block(10), block(i16::MIN)].concat());
        samples[lead + 2 * QUIET_BLOCK] = 5000;
        let speech_end = samples.len();
        // A quiet tail, a click over a block border, then quiet again.
        samples.extend(blocks(-400, 50));
        let click = samples.len() - QUIET_BLOCK / 2;
        samples.extend(blocks(0, 3));
        samples[click..click + QUIET_BLOCK].fill(20_000);
        let audio = pcm(&samples);
        assert_eq!(trim_quiet(&audio), &audio[lead * 2..speech_end * 2]);
        // 2 loud blocks are not speech.
        assert!(trim_quiet(&pcm(&blocks(3000, 2))).is_empty());
        assert!(trim_quiet(&pcm(&[1, -2, 499])).is_empty());
        assert!(trim_quiet(&[]).is_empty());
    }

    #[test]
    fn wav_samples() {
        assert_eq!(
            Ok(vec![1, 2, 3, 4]),
            wav_pcm(&wav(1, 16_000, &[1, 2, 3, 4])).map_err(|e| e.msg)
        );
        assert!(wav_pcm(&wav(2, 16_000, &[1, 2])).is_err(), "stereo");
        assert!(wav_pcm(&wav(1, 44_100, &[1, 2])).is_err(), "other rate");
        assert!(wav_pcm(b"RIFF").is_err(), "short");
        let mut cut = wav(1, 16_000, &[1, 2, 3, 4]);
        cut.truncate(cut.len() - 1);
        assert!(wav_pcm(&cut).is_err(), "cut data");
        // `wav` has a 12-byte JUNK chunk, so the format tag is at 32.
        let mut float = wav(1, 16_000, &[1, 2]);
        float[32..34].copy_from_slice(&3_u16.to_le_bytes());
        assert!(wav_pcm(&float).is_err(), "not PCM");
    }

    #[test]
    fn wait_error_skips_only_a_timeout() {
        let text = |msg: &str| format!("ignored: {msg}");
        let timeout = WaitError::Timeout(Fail::new("no rate")).skip_timeout(text);
        assert!(timeout.skip);
        assert_eq!("ignored: no rate", timeout.msg);
        let closed = WaitError::Other(Fail::new("connection closed")).skip_timeout(text);
        assert!(!closed.skip, "a closed connection is a FAIL");
        assert_eq!("connection closed", closed.msg);
        // A skip from a helper inside the wait stays a skip.
        let skip = WaitError::Other(Fail::skip("no MRP")).skip_timeout(text);
        assert!(skip.skip);
        assert_eq!("no MRP", skip.msg);
    }

    #[test]
    fn wait_error_from_fail_is_other() {
        // `?` on a read error inside a wait must not give a timeout.
        let e = WaitError::from(Fail::new("connection closed"));
        assert!(matches!(e, WaitError::Other(_)));
    }

    #[test]
    fn wait_error_as_fail_keeps_text_and_skip() {
        let both = || {
            [
                WaitError::Timeout(Fail::new("a")),
                WaitError::Other(Fail::new("a")),
            ]
        };
        for e in both() {
            let fail = e.fail();
            assert!(!fail.skip);
            assert_eq!("a", fail.msg);
        }
        for e in both() {
            let fail = e.prefixed("at 1x");
            assert!(!fail.skip);
            assert_eq!("at 1x: a", fail.msg);
        }
        assert!(WaitError::Other(Fail::skip("a")).fail().skip);
        assert!(WaitError::Other(Fail::skip("a")).prefixed("at 1x").skip);
    }

    #[test]
    fn errors_are_joined() {
        let err = |msg: &str| Err(Fail::new(msg));
        let msg = |r: Result<(), Fail>| r.map_err(|e| e.msg);
        assert_eq!(Ok(()), msg(join_errors(Ok(()), Ok(()))));
        assert_eq!(Err("a".to_owned()), msg(join_errors(err("a"), Ok(()))));
        assert_eq!(Err("b".to_owned()), msg(join_errors(Ok(()), err("b"))));
        assert_eq!(Err("a; b".to_owned()), msg(join_errors(err("a"), err("b"))));
    }

    #[test]
    fn a_full_connect_counts_at_the_second_read() {
        let start = Instant::now();
        let mut full = FullConnect::default();
        assert_eq!(None, full.confirmed(false, start));
        assert!(!full.waits());
        assert_eq!(None, full.confirmed(true, start), "first read");
        assert!(full.waits());
        let first = full.seen.expect("time of the first read");
        assert_eq!(Some(first), full.confirmed(true, start), "second read");
        // A read between them that shows a protocol as not connected starts again.
        let mut full = FullConnect::default();
        assert_eq!(None, full.confirmed(true, start));
        assert_eq!(None, full.confirmed(false, start));
        assert!(!full.waits());
        assert_eq!(None, full.confirmed(true, start));
        assert!(full.confirmed(true, start).is_some());
    }

    #[test]
    fn shown_has_three_states() {
        assert_eq!(Shown::NotKnown, Shown::of(None));
        assert_eq!(Shown::There, Shown::of(Some(None)));
        assert_eq!(
            Shown::Missing("no title".to_owned()),
            Shown::of(Some(Some("no title".to_owned())))
        );
    }

    #[test]
    fn seen_and() {
        assert_eq!(Seen::Yes, Seen::Yes.and(Seen::Yes));
        assert_eq!(Seen::NotCompared, Seen::Yes.and(Seen::NotCompared));
        assert_eq!(Seen::NotCompared, Seen::NotCompared.and(Seen::Yes));
        Seen::Yes.note_only();
    }

    #[test]
    fn on_states() {
        for on in ["ON", "PLAYING", "PAUSED", "STANDBY", "BUFFERING"] {
            assert!(is_on_state(&json!(on)), "{on}");
        }
        for not_on in ["OFF", "UNAVAILABLE", "UNKNOWN"] {
            assert!(!is_on_state(&json!(not_on)), "{not_on}");
        }
        assert!(!is_on_state(&Value::Null), "no state");
        assert!(!is_on_state(&json!(1)), "not a text");
    }

    #[test]
    fn a_partial_connect_is_not_a_full_connect() {
        let new = line("[ATV] connected in 80 ms (known)");
        let missing = "t  WARN uc_intg_appletv::device::actor: [ATV] not connected: now playing\n";
        assert!(joined_of(&new));
        assert!(!joined_of(&format!("{new}{missing}")), "one protocol");
        let first = line("[ATV] Companion connected in 30 ms (known), MRP next");
        let mrp = line("[ATV] MRP connected in 60 ms");
        assert!(!joined_of(&first));
        assert!(joined_of(&format!("{first}{mrp}")));
        assert!(
            !joined_of(&format!("{first}{}", line("[ATV] MRP did not connect: x"))),
            "the MRP join failed"
        );
        assert!(
            !joined_of(&format!("{mrp}{missing}")),
            "MRP added, Companion still closed"
        );
        assert!(
            joined_of(&format!(
                "{new}{missing}{}",
                line("[ATV] Companion connected in 40 ms")
            )),
            "the missing protocol is added"
        );
        assert!(
            !joined_of(&format!("{new}{first}")),
            "a new connect after a full connect"
        );
        assert!(
            joined_of(&format!("{new}t  WARN ratv: [ATV] not connected: x\n")),
            "a ratv line does not count"
        );
        // The driver logs the password error of a new connect before its connect line.
        let refused = line("[ATV] MRP not connected, AirPlay password not accepted: x. y. z");
        assert!(
            !joined_of(&format!("{refused}{new}")),
            "a connect with a password error"
        );
        assert!(
            joined_of(&format!("{refused}{new}{mrp}")),
            "MRP added after a password error"
        );
        assert!(
            joined_of(&format!(
                "{refused}{}{new}",
                line("[ATV] connect failed: x")
            )),
            "a new connect after a failed connect with a password error"
        );
        assert!(
            joined_of(&format!("{refused}{}{new}", line(CLOSED[0]))),
            "a new connect after a closed connection"
        );
    }

    fn warn_line(message: &str) -> String {
        format!("t  WARN uc_intg_appletv::device::actor: {message}\n")
    }

    #[test]
    fn one_password_error_checks_the_count_the_case_and_the_levels() {
        let check = |raw: &str, case| one_password_error(&log_of(raw), case).map_err(|e| e.msg);
        let join = warn_line("[ATV] MRP did not connect: x. y");
        let needed = "[ATV] AirPlay password needed. Set it in the setup. No more tries until a \
                      Remote asks for the device";
        let joined_form = format!("{join}{}", line(needed));
        assert_eq!(
            Ok("the warning of the failed MRP join and one info line"),
            check(&joined_form, PASSWORD_NEEDED)
        );
        let alone = "[ATV] MRP not connected, AirPlay password not accepted: x. y. Enter it \
                     again in the setup. No more tries until then";
        assert_eq!(
            Ok("one warning, outside the MRP join"),
            check(&warn_line(alone), PASSWORD_NOT_ACCEPTED)
        );
        assert!(check("", PASSWORD_NEEDED).is_err(), "no line");
        assert!(
            check(&joined_form, PASSWORD_NOT_ACCEPTED).is_err(),
            "another case"
        );
        assert!(
            check(&format!("{joined_form}{joined_form}"), PASSWORD_NEEDED).is_err(),
            "two errors"
        );
        assert!(
            check(&line(needed), PASSWORD_NEEDED).is_err(),
            "no warning of the failed join"
        );
        assert!(
            check(&format!("{join}{}", warn_line(needed)), PASSWORD_NEEDED).is_err(),
            "the info line at WARN"
        );
        assert!(
            check(&line(alone), PASSWORD_NOT_ACCEPTED).is_err(),
            "the warning at INFO"
        );
        let locked = "[ATV] the Apple TV locked the AirPlay password check after wrong \
                      passwords. Enter the password again in the setup later. No more tries \
                      until then";
        assert!(
            check(&format!("{join}{}", line(locked)), PASSWORD_NOT_ACCEPTED).is_err(),
            "a locked check"
        );
    }

    #[test]
    fn the_refused_lines_are_lines_of_a_sent_password() {
        let has = |message: &str| log_of(&line(message)).has_any(&REFUSED_LINES);
        assert!(has("[ATV] AirPlay password not accepted. Enter it again"));
        assert!(has(
            "[ATV] MRP not connected, the Apple TV locked the AirPlay password check after x"
        ));
        assert!(has("wrong AirPlay password 1 of 3, pairing again: x"));
        // This connect sent no password.
        assert!(!has("[ATV] AirPlay password needed. Set it in the setup"));
        assert!(!has("[ATV] MRP did not connect: x"));
    }

    #[test]
    fn the_password_kinds_do_not_show_the_password() {
        let text = password_kinds("Blåbär & grädde 100%");
        assert!(!text.contains("Blåbär"), "{text}");
        assert!(
            text.ends_with(
                "letters outside ASCII: yes, a space: yes, other characters that are no letters \
                 or digits: yes"
            ),
            "{text}"
        );
        assert!(password_kinds("abc123").ends_with(
            "letters outside ASCII: no, a space: no, other characters that are no letters \
                 or digits: no"
        ));
    }

    #[test]
    fn with_cleanup_keeps_the_check_error_first() {
        let text = |check: Check| check.map_err(|e| e.msg);
        assert_eq!(
            Ok("a".to_owned()),
            text(with_cleanup(Ok("a".into()), Ok(())))
        );
        assert_eq!(
            Err("after".to_owned()),
            text(with_cleanup(Ok("a".into()), Err(Fail::new("after"))))
        );
        assert_eq!(
            Err("check; after".to_owned()),
            text(with_cleanup(
                Err(Fail::new("check")),
                Err(Fail::new("after"))
            ))
        );
        let skipped = with_cleanup(Err(Fail::skip("skip")), Ok(()));
        assert!(skipped.is_err_and(|e| e.skip));
    }

    /// The texts that name the environment variable have the name of [`PASSWORD_VAR`].
    #[test]
    fn the_start_texts_name_the_variable_and_the_lock() {
        assert!(SETTING_START.contains(PASSWORD_VAR));
        assert!(WRONG_PASSWORD_START.contains("locks its password check after 7"));
        assert!(WRONG_PASSWORD_START.contains("1 wrong password"));
        assert!(WRONG_PASSWORD_START.contains("or 2 when"));
    }

    #[test]
    fn full_connect_lines() {
        assert!(joined_of(
            "t  INFO uc_intg_appletv::device::actor: [ATV] connected in 812 ms"
        ));
        assert!(joined_of(
            "t  INFO uc_intg_appletv: [ATV] MRP connected in 1200 ms"
        ));
        assert!(!joined_of(
            "t  INFO uc_intg_appletv: [ATV] Companion connected in 300 ms (mDNS), MRP next"
        ));
        assert!(
            !joined_of("t DEBUG ratv: [ATV] connected in 80 ms"),
            "ratv line"
        );
        assert!(
            !joined_of("INFO x] [ATV] connected in 812 ms"),
            "no line start"
        );
        let both = "t  INFO uc_intg_appletv: [ATV] Companion and MRP connected in 50 ms";
        assert!(joined_of(both), "MRP after Companion in one line");
        assert_eq!(0, log_of(both).count(&CONNECT_LINES));
    }

    #[test]
    fn quick_gaps_cover_the_connect() {
        let awake =
            |range: std::ops::Range<u64>| QUICK_GAPS_MS.iter().any(|g| range.contains(&g.0));
        assert!(awake(0..30), "a standby before Companion is open");
        assert!(
            awake(30..100),
            "a standby while Companion opens or MRP joins"
        );
        assert!(awake(300..1000), "a standby after the full connect");
        assert!(
            QUICK_GAPS_MS.iter().any(|&(a, s)| a >= 100 && s == 0),
            "a wake while the old connection closes"
        );
    }

    #[test]
    fn after_suspended_needs_the_release_and_the_kept_connection() {
        let release = line(&format!("[ATV] {LINK_DISCONNECT}"));
        let ended = line(&format!("[ATV] {LINK_STANDBY_ENDED}"));
        let kept = line(&format!("[ATV] {CONNECT_KEPT}"));
        let err = |raw: &str| after_suspended(&log_of(raw)).map_err(|e| e.msg);
        assert_eq!(
            Ok("standby read before the wake"),
            err(&format!("{release}{kept}"))
        );
        assert_eq!(
            Ok("standby found with its end"),
            err(&format!("{ended}{kept}"))
        );
        let read_runs = line(&format!("[ATV] {CONNECT_KEPT_READ_RUNS}"));
        assert_eq!(
            Ok("standby found with its end"),
            err(&format!("{ended}{read_runs}")),
            "a read of the state runs"
        );
        assert!(err(&kept).is_err_and(|e| e.contains("disconnecting")));
        assert!(err(&ended).is_err_and(|e| e.contains("reading the state")));
        assert!(err(&release).is_err_and(|e| e.contains("reading the state")));
        for bad in [
            "[ATV] connection closed",
            "[ATV] connected in 80 ms (known)",
        ] {
            let raw = format!("{release}{kept}{}", line(bad));
            assert!(
                err(&raw).is_err_and(|e| e.starts_with("the connection did not stay")),
                "{bad}"
            );
        }
        let warned = line("[ATV] send_cmd failed: timeout").replace(" INFO ", " WARN ");
        assert!(
            err(&format!("{release}{kept}{warned}"))
                .is_err_and(|e| e.starts_with("driver lines at WARN or ERROR"))
        );
    }

    #[test]
    fn after_quick_wake_needs_one_connect() {
        let full = line("[ATV] connected in 80 ms (known)");
        let full = full.as_str();
        assert_eq!(Ok(()), quick_wake_of(full));
        let joined = format!(
            "{}{}",
            line("[ATV] Companion connected in 30 ms (known), MRP next"),
            line("[ATV] MRP connected in 60 ms")
        );
        let joined = joined.as_str();
        assert_eq!(Ok(()), quick_wake_of(joined), "Companion, then MRP");
        let added = line("[ATV] Companion connected in 40 ms");
        assert_eq!(0, log_of(&added).count(&CONNECT_LINES), "added later");
        let mrp_first = format!("{}{added}", line("[ATV] connected in 50 ms (known)"));
        assert_eq!(
            Ok(()),
            quick_wake_of(&mrp_first),
            "Companion added after MRP"
        );
        assert_eq!(
            1,
            log_of(&format!("{joined}{added}")).count(&CONNECT_LINES),
            "Companion first"
        );
        assert_eq!(
            Err("0 connects after the last exit_standby, expected 1: ".to_owned()),
            quick_wake_of("")
        );
        let two = format!("{joined}{full}");
        assert_eq!(
            Err(format!(
                "2 connects after the last exit_standby, expected 1: {} | {}",
                line("[ATV] Companion connected in 30 ms (known), MRP next").trim_end(),
                full.trim_end()
            )),
            quick_wake_of(&two)
        );
        let warn = |message: &str| line(message).replacen(" INFO", " WARN", 1);
        let other = format!(
            "{full}t DEBUG ratv::apple_tv: connection failed protocol=mrp\n\
             t DEBUG ratv::mrp: connection closed\n\
             t  WARN ratv::mrp: connection failed\n\
             t ERROR ratv::apple_tv: broken\n{}",
            line("[ATV] not found on the network")
        );
        assert_eq!(
            Ok(()),
            quick_wake_of(&other),
            "ratv lines and driver INFO lines do not count"
        );
        for bad in [
            warn("[ATV] MRP did not connect: timeout. No Siri"),
            warn("[ATV] connect failed: timeout"),
            warn("[ATV] not connected: Mrp. No Siri"),
            line("[ATV] broken").replacen(" INFO", "ERROR", 1),
            line("[ATV] connection closed"),
            line("[ATV] Companion closed. No apps"),
        ] {
            let log = format!("{full}{bad}");
            assert_eq!(Err(bad.trim_end().to_owned()), quick_wake_of(&log), "{bad}");
        }
        // A WARN line about a closed connection is shown once.
        let both = warn("[ATV] connection closed: reset");
        assert_eq!(
            Err(both.trim_end().to_owned()),
            quick_wake_of(&format!("{full}{both}"))
        );
    }

    /// A new empty folder in the temp folder for one test.
    fn test_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("remote-sim-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("test folder");
        dir
    }

    #[tokio::test]
    async fn the_level_file_is_set_back() {
        let dir = test_dir("level-file");
        let path = dir.join(LEVEL_FILE);
        std::fs::write(&path, r#""debug""#).expect("write");
        let before = br#""driver:debug""#;
        assert!(restore_file(&path, Some(before)).await.is_ok());
        assert_eq!(before.as_slice(), std::fs::read(&path).expect("read"));
        assert!(restore_file(&path, None).await.is_ok());
        assert!(!path.exists(), "a file that did not exist is removed");
        assert!(restore_file(&path, None).await.is_ok(), "no file");
        // A folder at the path cannot be written or removed as a file.
        std::fs::create_dir(&path).expect("folder");
        for before in [Some(before.as_slice()), None] {
            let error = restore_file(&path, before).await.expect_err("folder");
            assert!(error.msg.contains("not set back"), "{}", error.msg);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn closed_lines_count_after_the_mark() {
        let dir = test_dir("closed");
        let driver = Driver::new(std::path::Path::new("none"), &dir, 0);
        let start = LogMark::at(0);
        assert!(closed_lines(&driver, start).is_empty(), "no log");
        let first = line("[A] connection closed");
        driver.append_test_log(&first);
        let mark = driver.log_len();
        assert_eq!(first.trim_end(), closed_lines(&driver, start));
        assert!(closed_lines(&driver, mark).is_empty(), "an earlier line");
        let mut log = String::new();
        for message in [
            "[A] connected in 20 ms",
            "[A] connection closed: reset",
            "[A] Companion closed. x",
            "[A] Mrp closed: y. z",
        ] {
            log.push_str(&line(message));
        }
        log.push_str("t DEBUG ratv::mrp: connection closed\n");
        // A driver line about the Home Screen, not about the connection.
        log.push_str(&line(HOME_CLOSED).replacen(" INFO", "DEBUG", 1));
        driver.append_test_log(&log);
        let after = [
            line("[A] connection closed: reset"),
            line("[A] Companion closed. x"),
            line("[A] Mrp closed: y. z"),
        ]
        .map(|l| l.trim_end().to_owned())
        .join(" | ");
        assert_eq!(after, closed_lines(&driver, mark));
        assert_eq!(
            format!("{} | {after}", first.trim_end()),
            closed_lines(&driver, start)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prompt_keys_and_answers() {
        let action = Ask::Action {
            done: "done",
            skip: SKIP_CHECK,
        };
        let question = Ask::Question {
            yes: "yes",
            no: "no",
            skip: "do not wait",
        };
        assert_eq!(
            "Enter = done, s + Enter = skip this check",
            keys_text(action)
        );
        assert_eq!(
            "y + Enter = yes, n + Enter = no, s + Enter = do not wait",
            keys_text(question)
        );
        assert_eq!(Some(Answer::Done), parse_answer(action, ""));
        assert_eq!(Some(Answer::Skip), parse_answer(action, " S "));
        assert_eq!(None, parse_answer(action, "y"));
        assert_eq!(Some(Answer::Yes), parse_answer(question, "Y"));
        assert_eq!(Some(Answer::No), parse_answer(question, "n"));
        assert_eq!(Some(Answer::Skip), parse_answer(question, "s"));
        assert_eq!(None, parse_answer(question, ""));
    }

    #[test]
    fn unlisted_modes() {
        use ratv::mrp::Command;
        let list = |commands: &'static [Command]| move |c| ratv::mrp::listed(commands, c);
        assert_eq!(None, unlisted_names(list(&[])), "no command list");
        assert_eq!(
            Some(vec!["shuffle", "repeat"]),
            unlisted_names(list(&[Command::Play]))
        );
        let only_repeat = list(&[Command::ChangeRepeatMode]);
        assert_eq!(Some(vec!["shuffle"]), unlisted_names(only_repeat));
        let both = list(&[Command::ChangeShuffleMode, Command::ChangeRepeatMode]);
        assert_eq!(Some(Vec::new()), unlisted_names(both));
    }

    #[test]
    fn expected_features_follow_the_values() {
        let both = Some(VolumeCapabilities::ABSOLUTE | VolumeCapabilities::MUTE);
        let s = Some(true);
        let n = None;
        assert_eq!([n, n, n, n, n, n, n], expected_features(n, both, n, n));
        let f = Some(false);
        assert_eq!([f, f, f, f, f, s, f], expected_features(f, both, s, f));
        assert_eq!([s, s, s, s, s, n, n], expected_features(s, both, n, n));
        // HDMI-CEC: the keys, no slider and no mute.
        let cec = Some(VolumeCapabilities::RELATIVE);
        assert_eq!([f, s, s, f, f, n, n], expected_features(s, cec, n, n));
        // Capabilities not known: only the keys are known.
        assert_eq!([n, s, s, n, n, n, n], expected_features(s, None, n, n));
    }

    #[test]
    fn feature_mismatches_skip_unknown_values() {
        let listed: Vec<String> = ["volume_up_down", "mute_toggle", "shuffle", "play_pause"]
            .map(str::to_owned)
            .into();
        let s = Some(true);
        let f = Some(false);
        let (wrong, unknown) = feature_mismatches(&[f, s, s, f, f, s, f], &listed);
        assert!(wrong.is_empty(), "{wrong:?}");
        assert!(unknown.is_empty());
        let (wrong, unknown) = feature_mismatches(&[s, s, s, None, None, f, None], &listed);
        assert_eq!(vec!["volume missing", "shuffle listed"], wrong);
        assert_eq!(vec!["mute", "unmute", "repeat"], unknown);
        assert_eq!(
            vec!["volume_up_down", "mute_toggle", "shuffle"],
            followed(&listed)
        );
    }

    #[test]
    fn mode_params_change_and_restore() {
        use ratv::mrp::{RepeatMode, ShuffleMode};
        assert_eq!(
            (json!({ "shuffle": true }), json!({ "shuffle": false })),
            mode_params("shuffle", (None, None))
        );
        assert_eq!(
            (json!({ "shuffle": false }), json!({ "shuffle": true })),
            mode_params("shuffle", (Some(ShuffleMode::Albums), None))
        );
        assert_eq!(
            (json!({ "repeat": "ALL" }), json!({ "repeat": "OFF" })),
            mode_params("repeat", (None, Some(RepeatMode::Off)))
        );
        assert_eq!(
            (json!({ "repeat": "OFF" }), json!({ "repeat": "ONE" })),
            mode_params("repeat", (None, Some(RepeatMode::One)))
        );
    }

    #[test]
    fn accepted_needs_code_and_time() {
        let fast = Duration::from_millis(20);
        let ok = json!({ "code": 200, "msg_data": {} });
        assert_eq!(
            20,
            accepted("shuffle", &ok, fast).map_err(|e| e.msg).unwrap()
        );
        assert!(accepted("shuffle", &ok, REFUSE_LIMIT).is_err(), "slow");
        let refused = json!({ "code": 501, "msg_data": { "code": "NOT_IMPLEMENTED" } });
        assert!(accepted("shuffle", &refused, fast).is_err());
    }

    #[test]
    fn rate_change_rule() {
        assert!(!rate_changed(None, None));
        assert!(!rate_changed(Some(1.0), Some(1.005)));
        assert!(rate_changed(Some(1.0), Some(1.5)));
        assert!(rate_changed(Some(0.0), Some(1.0)));
        assert!(!rate_changed(None, Some(0.0)), "reported late");
        assert!(!rate_changed(Some(1.0), None));
    }

    #[test]
    fn unknown_mode_is_off() {
        use ratv::mrp::{RepeatMode, ShuffleMode};
        assert!(same_modes((None, None), (None, None)));
        assert!(same_modes(
            (None, None),
            (Some(ShuffleMode::Off), Some(RepeatMode::Off))
        ));
        assert!(!same_modes((None, None), (Some(ShuffleMode::Songs), None)));
        assert!(!same_modes((None, Some(RepeatMode::All)), (None, None)));
        assert!(!same_modes(
            (Some(ShuffleMode::Songs), None),
            (Some(ShuffleMode::Albums), None)
        ));
    }

    /// The [`CLOSED`] protocol names are the `Debug` output of `ratv::Protocol`. The driver and
    /// remote-sim use the same ratv rev, so the names here are the names in the driver log.
    #[test]
    fn closed_protocol_names_are_the_ratv_debug_names() {
        use ratv::Protocol;
        let [_, companion, mrp] = CLOSED;
        for (closed, protocol) in [(companion, Protocol::Companion), (mrp, Protocol::Mrp)] {
            assert_eq!(
                Some(format!("{protocol:?}").as_str()),
                closed.strip_suffix(" closed"),
                "{closed:?}"
            );
        }
    }

    /// The driver and remote-sim use the same ratv rev, so the ratv texts that the checks read
    /// are the texts in the driver log.
    #[test]
    fn driver_and_sim_use_the_same_ratv_rev() {
        // Only the rev must match: the sim can use other ratv features.
        let ratv_rev = |cargo: &'static str| {
            let line = cargo.lines().find(|l| l.starts_with("ratv = "))?;
            let rest = &line[line.find("rev = \"")? + "rev = \"".len()..];
            Some(&rest[..rest.find('"')?])
        };
        let driver = ratv_rev(include_str!("../../../Cargo.toml"));
        let sim = ratv_rev(include_str!("../Cargo.toml"));
        assert!(driver.is_some(), "no ratv rev in the driver Cargo.toml");
        assert!(sim.is_some(), "no ratv rev in the remote-sim Cargo.toml");
        assert_eq!(
            driver, sim,
            "the driver and remote-sim use different ratv revs"
        );
    }

    #[test]
    fn wrong_credentials_change_only_the_key() {
        let credentials = format!("{}:{}:6163:6364", "a".repeat(64), "0f".repeat(32));
        let wrong = wrong_credentials(&credentials).unwrap();
        assert_eq!(
            format!("{}:{}:6163:6364", "a".repeat(64), "1e".repeat(32)),
            wrong
        );
        assert_eq!(None, wrong_credentials(&"a".repeat(64)), "no key part");
        assert_eq!(None, wrong_credentials("a::c:d"), "empty key");
    }

    #[test]
    fn secret_part_is_the_start_of_the_secret_key() {
        let ltsk = "b".repeat(64);
        let credentials = format!("{}:{ltsk}:6163:6364", "a".repeat(64));
        assert_eq!(Some(&ltsk[..SECRET_PART_LEN]), secret_part(&credentials));
        assert_eq!(None, secret_part(&"a".repeat(64)), "no key part");
        assert_eq!(None, secret_part("a:bbbb:c:d"), "short key");
        assert_eq!(None, secret_part(""));
    }

    /// Each text that the checks look for in driver lines is in a code line of the driver source.
    /// Each text is written as it is in the source, with its format placeholders.
    #[test]
    fn driver_texts_are_in_the_driver_source() {
        let actor_src = [
            include_str!("../../../src/device/actor/mod.rs"),
            include_str!("../../../src/device/actor/artwork.rs"),
            include_str!("../../../src/device/actor/connect.rs"),
            include_str!("../../../src/device/actor/holds.rs"),
            include_str!("../../../src/device/actor/playing.rs"),
            include_str!("../../../src/device/actor/run.rs"),
            include_str!("../../../src/device/actor/siri.rs"),
        ]
        .map(code_part)
        .join("\n");
        let actor = ("src/device/actor/", actor_src.as_str());
        let config_store = (
            "src/config_store.rs",
            include_str!("../../../src/config_store.rs"),
        );
        let handlers = (
            "src/driver/handlers.rs",
            include_str!("../../../src/driver/handlers.rs"),
        );
        let voice = (
            "src/driver/voice.rs",
            include_str!("../../../src/driver/voice.rs"),
        );
        let (kept_why, kept_line) = CONNECT_KEPT.split_once(": ").expect("why: line");
        let link = (
            "src/driver/link.rs",
            include_str!("../../../src/driver/link.rs"),
        );
        let main = ("src/main.rs", include_str!("../../../src/main.rs"));
        let setup = (
            "src/setup/mod.rs",
            include_str!("../../../src/setup/mod.rs"),
        );
        let pages = (
            "src/setup/pages.rs",
            include_str!("../../../src/setup/pages.rs"),
        );
        let secret_name = PAIRING_WRONG_PASSWORD.strip_prefix("wrong ").unwrap();
        // The command ids come from the Remote.
        let send_cmd = |t: &str| t.replacen("send_cmd", "{name}", 1);
        let select = |t: &str| t.replacen("select_option", "{name}", 1);
        let play_pause = |t: &str| t.replacen("play_pause", "{}", 1);
        let config_file = BAD_CONFIG.strip_suffix(".bad-").unwrap();
        let (woke, read_again) = WOKE_READ_AGAIN.split_once(": ").unwrap();
        let screen = SCREEN_READ.strip_suffix(read_again).unwrap();
        let screen = screen.strip_suffix(": ").unwrap();
        let (not_done, not_connected) = NOT_CONNECTED.split_once(": ").unwrap();
        let app_lacks = APP_LACKS.split_once(": ").unwrap();
        let mut texts = vec![
            ("PAIRING_INVALID", format!("] {PAIRING_INVALID}, "), actor),
            ("PAIRING_ERROR", format!("\"{PAIRING_ERROR}\""), actor),
            ("NO_PLAYER_CHECK", format!("] {NO_PLAYER_CHECK}, "), actor),
            ("HOME_CLEAR", format!("] {HOME_CLEAR} ("), actor),
            ("WAKE_CLEAR", format!("] {WAKE_CLEAR} ("), actor),
            (
                "SIRI_WAKING",
                format!("{{session_id}}: {SIRI_WAKING}\""),
                actor,
            ),
            (
                "SIRI_AWAKE",
                format!("{{session_id}}: {SIRI_AWAKE} {{}} ms"),
                actor,
            ),
            (
                "WOKE_READ_AGAIN",
                format!("refresh(ctx, \"{woke}\")"),
                actor,
            ),
            (
                "WOKE_READ_AGAIN",
                format!("] {{why}}: {read_again}\""),
                actor,
            ),
            ("SCREEN_READ", format!("refresh(ctx, \"{screen}\")"), actor),
            ("HOME_LEFT", format!("] {HOME_LEFT}\""), actor),
            ("HOME_CLOSED", format!("] {HOME_CLOSED}\""), actor),
            (
                "CONNECTED_IN",
                format!("\"[{{}}{CONNECTED_IN}{{ms}} ms"),
                actor,
            ),
            ("MRP_NEXT", format!("{MRP_NEXT}\""), actor),
            (
                "CONNECTED",
                format!("\"[{{}}]{CONNECTED}{{ms}} ms ({{via}})\""),
                actor,
            ),
            (
                "CONNECTED",
                format!("] Companion{CONNECTED}{{ms}} ms ({{via}}){MRP_NEXT}\""),
                actor,
            ),
            (
                "CONNECTED",
                format!("] {{added}}{CONNECTED}{{ms}} ms\""),
                actor,
            ),
            (
                "PROTOCOL_MISSING",
                format!("\"[{{}}{PROTOCOL_MISSING}{{}}\","),
                actor,
            ),
            (
                "DID_NOT_CONNECT",
                format!("{DID_NOT_CONNECT}: {{e}}"),
                actor,
            ),
            ("SEND_STOPPED", "] {name} {reason}\"".to_owned(), actor),
            (
                "SEND_STOPPED",
                format!(
                    "Self::Stopped => \"{}",
                    send_cmd(SEND_STOPPED).trim_start_matches("{name} ")
                ),
                actor,
            ),
            (
                "SELECT_REFUSED",
                format!("] {}: {{e}}", select(SELECT_REFUSED)),
                actor,
            ),
            ("PLAY_PAUSE_SENT", play_pause(PLAY_PAUSE_SENT), actor),
            (
                "SENT_AGAIN",
                format!("] {}\"", play_pause(SENT_AGAIN)),
                actor,
            ),
            (
                "PLAY_PAUSE_NOT_SENT",
                format!("] {} {{reason}}", play_pause(PLAY_PAUSE_NOT_SENT)),
                actor,
            ),
            (
                "PLAY_PAUSE_FAILED",
                format!("] {}", play_pause(PLAY_PAUSE_FAILED)),
                actor,
            ),
            (
                "PLAY_PAUSE_FAILED_ERROR",
                format!("] {} {{e}}", play_pause(PLAY_PAUSE_FAILED_ERROR)),
                actor,
            ),
            (
                "FEATURES_LINE",
                format!("\"[{{}}{FEATURES_LINE}volume slider"),
                actor,
            ),
            (
                "NOT_CONNECTED",
                format!("{{entity_id}} {not_done}: {{e}}\""),
                handlers,
            ),
            (
                "NOT_CONNECTED",
                format!("#[error(\"{not_connected}\")]"),
                ("src/errors.rs", include_str!("../../../src/errors.rs")),
            ),
            ("ARTWORK_FAILED", format!("] {ARTWORK_FAILED}: "), actor),
            (
                "ARTWORK_NO_PLAYER",
                format!("] {ARTWORK_NO_PLAYER}\""),
                actor,
            ),
            (
                "ARTWORK_AT_MRP",
                format!("{{id:?}} {ARTWORK_AT_MRP}\""),
                actor,
            ),
            ("SCREEN_CHANGED", format!("] {SCREEN_CHANGED}, "), actor),
            ("SIRI_FAILED", format!("] {SIRI_FAILED}: "), actor),
            (
                "VOICE_CHUNKS",
                format!(
                    "] {SIRI_SESSION}{{session_id}}: {{chunks}}{VOICE_CHUNKS}{{bytes}}{VOICE_BYTES}"
                ),
                voice,
            ),
            (
                "DRIVER_STOPPED",
                format!("info!(\"{DRIVER_STOPPED}\");"),
                main,
            ),
            ("CLOSED", format!("\"[{{}}{}\"", CLOSED[0]), actor),
            ("ITEM_LINE", format!("{ITEM_LINE}{{:?}} / "), actor),
            // The values come from the `Debug` output of `None`.
            (
                "ITEM_CLEARED",
                ITEM_CLEARED[0].replace("None", "{:?}"),
                actor,
            ),
            (
                "ITEM_CLEARED",
                ITEM_CLEARED[1].replace("None", "{:?}"),
                actor,
            ),
            (
                "BAD_CONFIG",
                format!("CONFIG_FILE: &str = \"{config_file}\";"),
                config_store,
            ),
            ("BAD_CONFIG", "{CONFIG_FILE}.bad-".to_owned(), config_store),
            ("LINK_DISCONNECT", format!("] {LINK_DISCONNECT}\""), link),
            (
                "LINK_STANDBY_ENDED",
                format!("] {LINK_STANDBY_ENDED}\""),
                link,
            ),
            (
                "CONNECT_KEPT",
                format!("self.refresh(ctx, \"{}\")", kept_why),
                actor,
            ),
            ("CONNECT_KEPT", format!("{{why}}: {kept_line}\""), actor),
            (
                "CONNECT_KEPT_READ_RUNS",
                format!(
                    "{{why}}: {}\"",
                    CONNECT_KEPT_READ_RUNS.split_once(": ").unwrap().1
                ),
                actor,
            ),
            ("NOT_SENT", format!("] {{}}{NOT_SENT}{{"), actor),
            (
                "APP_LACKS",
                format!("#[error(\"{}: {{}}\"", app_lacks.0),
                ("src/errors.rs", include_str!("../../../src/errors.rs")),
            ),
            (
                "APP_LACKS",
                format!("\"{}{{}}\",", app_lacks.1),
                ("src/errors.rs", include_str!("../../../src/errors.rs")),
            ),
            (
                "NETWORK_SCAN",
                format!("{{ip}}, {NETWORK_SCAN}\""),
                (
                    "src/device/discovery.rs",
                    include_str!("../../../src/device/discovery.rs"),
                ),
            ),
            (
                "APP_ICON_SHOWN",
                format!("] {APP_ICON_SHOWN}: {{app}}\""),
                actor,
            ),
            (
                "ITEM_IMAGE_SHOWN",
                format!("] {}{{image:?}}\"", ITEM_IMAGE_SHOWN[0]),
                actor,
            ),
            (
                "ITEM_IMAGE_SHOWN",
                format!("] {}{{url}}\"", ITEM_IMAGE_SHOWN[1]),
                actor,
            ),
            // The command id comes from the Remote.
            (
                "MUTE_PLANNED",
                format!(
                    "{}{{calls:?}}\"",
                    MUTE_PLANNED.replacen("mute_toggle", "{}", 1)
                ),
                actor,
            ),
            (
                "MUTE_WAITED",
                format!("\"{MUTE_WAITED}{{}} ms for the volume capabilities"),
                (
                    "src/device/commands.rs",
                    include_str!("../../../src/device/commands.rs"),
                ),
            ),
            (
                "RUN_FAILED",
                format!("] {{name}}{}{{e}}\"", RUN_FAILED[0]),
                actor,
            ),
            (
                "RUN_FAILED",
                format!("] {{name}}{}{{e}}\"", RUN_FAILED[1]),
                actor,
            ),
            (
                "CONNECT_FOR_COMMAND",
                format!("] {CONNECT_FOR_COMMAND}\""),
                actor,
            ),
            ("STABLE_RECONNECT", format!("] {STABLE_RECONNECT}\""), actor),
            (
                "END_FAST_FORWARD",
                format!("f.write_str(\"{END_FAST_FORWARD}\")"),
                actor,
            ),
            (
                "MOVED_LINE",
                format!("error!(\"{{msg}}. {MOVED_LINE} {{}}\", bad.display())"),
                config_store,
            ),
            (
                "PASSWORD_FIELD",
                format!("pub const PASSWORD: &str = \"{PASSWORD_FIELD}\";"),
                pages,
            ),
            ("PASSWORD_ASKED", format!("\"{PASSWORD_ASKED}\";"), pages),
            (
                "WRONG_PASSWORD_TEXT",
                format!("\"{WRONG_PASSWORD_TEXT}\";"),
                setup,
            ),
            (
                "PASSWORD_MARK",
                format!("const PASSWORD_NEEDED: &str = \"{PASSWORD_MARK}\";"),
                setup,
            ),
            (
                "ACCESS_LINE",
                format!("] {ACCESS_LINE}. {{ADVICE}}\")"),
                actor,
            ),
            (
                "ACCESS_MARK",
                format!("const CHANGE_ACCESS: &str = \"{ACCESS_MARK}\";"),
                setup,
            ),
            ("ACCESS_NOTE", format!("{ACCESS_NOTE}.\";"), pages),
            (
                "PAIRING_NOT_STARTED",
                format!("\"{PAIRING_NOT_STARTED}{{}} allows only people of its home\","),
                setup,
            ),
            ("PASSWORD_NEEDED", format!("\"{PASSWORD_NEEDED}\","), actor),
            (
                "PASSWORD_NOT_ACCEPTED",
                format!("\"{PASSWORD_NOT_ACCEPTED}\","),
                actor,
            ),
            (
                "PASSWORD_LOCKED",
                format!("\"{PASSWORD_LOCKED} after wrong passwords\","),
                actor,
            ),
            (
                "MRP_NOT_CONNECTED",
                format!("\"[{{name}}{MRP_NOT_CONNECTED}{{case}}: {{e}}. {{}}. {{advice}}\","),
                actor,
            ),
            (
                "MRP_JOIN_FAILED",
                format!("\"[{{}}{MRP_JOIN_FAILED}{{e}}. {{}}\","),
                actor,
            ),
            // The name of the secret in the line comes from `Secret::name`, and the checks
            // look for `1 of 3`.
            (
                "PAIRING_WRONG_PASSWORD",
                "\"wrong {} {wrong} of {MAX_WRONG_PINS}, pairing again: {e}\",".to_owned(),
                setup,
            ),
            (
                "PAIRING_WRONG_PASSWORD",
                format!("Self::Password => \"{secret_name}\","),
                setup,
            ),
            (
                "PAIRING_WRONG_PASSWORD",
                "const MAX_WRONG_PINS: usize = 3;".to_owned(),
                setup,
            ),
        ];
        texts.extend(
            CONNECT_FAILED
                .iter()
                .map(|t| ("CONNECT_FAILED", (*t).to_owned(), actor)),
        );
        // The protocol names come from the `Debug` output of `ratv::Protocol`.
        texts.extend(CLOSED[1..].iter().map(|t| {
            let (_, closed) = t.split_once(' ').unwrap();
            ("CLOSED", format!("] {{protocol:?}} {closed}"), actor)
        }));
        for (name, text, (file, src)) in texts {
            let found = code_part(src)
                .lines()
                .any(|l| !l.trim_start().starts_with("//") && l.contains(&text));
            assert!(found, "{name}: {text:?} is not in a code line of {file}");
        }
    }
}
