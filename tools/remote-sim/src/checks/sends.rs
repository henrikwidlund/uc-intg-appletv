// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! The number of media player position sends: at the driver start and while nothing changes,
//! with the media player playing and paused.

use super::{FullConnect, joined, mp_state, set_play_state, stable_playback};
use crate::driver::log::LogTail;
use crate::ws::PositionSend;
use crate::{Check, Ctx, Fail};
use std::fmt::Write as _;
use std::time::{Duration, Instant};

/// Longest wait in s for the full connect of the driver start.
const JOIN_SECS: u64 = 30;

/// Seconds that the check listens after the end of the driver start, and after a play state
/// change, before it counts.
const SETTLE_SECS: u64 = 3;

/// Most position sends from the driver start until [`SETTLE_SECS`] after its end.
const START_LIMIT: usize = 3;

/// Most sends with nothing new (see [`nothing_new`]) in the start window.
const START_SAME_LIMIT: usize = 1;

/// Seconds of a window in which nothing changes.
const QUIET_SECS: u64 = 10;

/// Most position sends in [`QUIET_SECS`] while the media player does not play.
const IDLE_LIMIT: usize = 1;

/// Most position sends in [`QUIET_SECS`] while the media player plays.
const PLAYING_LIMIT: usize = 2;

/// Position sends of the media player:
/// - start: from the driver start until [`SETTLE_SECS`] after the full connect;
/// - then [`QUIET_SECS`] with no action in the state that the media player has;
/// - if it is `PLAYING` or `PAUSED`: PAUSE or PLAY, [`SETTLE_SECS`], then [`QUIET_SECS`] with no
///   action in the other state. At the end the state is set back.
///
/// Runs right after `states`.
pub async fn position_sends(ctx: &mut Ctx) -> Check {
    let mp = ctx.mp();
    let mut parts = Vec::with_capacity(3);
    let joined_note = wait_start_end(ctx).await?;
    ctx.client.listen(SETTLE_SECS).await?;
    let start_end = Instant::now();
    parts.push((
        "start",
        sends_in(ctx, &mp, None, START_LIMIT, START_SAME_LIMIT),
    ));

    let state = mp_state(ctx);
    ctx.client.listen(QUIET_SECS).await?;
    parts.push((
        quiet_name(&state),
        sends_in(ctx, &mp, Some(start_end), limit_of(&state), 0),
    ));

    let (other, part) = match state.as_str() {
        "PLAYING" | "PAUSED" => other_state(ctx, &mp, &state).await?,
        _ => (
            "playing",
            Err(Fail::skip(format!("nothing plays: state {state}"))),
        ),
    };
    parts.push((other, part));
    combine(&parts, joined_note)
}

/// Wait for the full connect of the driver start in the driver log. Returns a note if it did
/// not show in [`JOIN_SECS`]: the check then goes on.
async fn wait_start_end(ctx: &mut Ctx) -> Result<Option<String>, Fail> {
    let deadline = Instant::now() + Duration::from_secs(JOIN_SECS);
    let mut tail = LogTail::new(ctx.driver.log_start());
    let mut full = FullConnect::default();
    let start = Instant::now();
    loop {
        if full
            .confirmed(joined(tail.read(&ctx.driver)), start)
            .is_some()
        {
            return Ok(None);
        }
        if !full.waits() && Instant::now() >= deadline {
            return Ok(Some(format!(
                "no full connect in the driver log after {JOIN_SECS} s"
            )));
        }
        ctx.client.listen_ms(100).await?;
    }
}

/// Set the other play state, count the sends in [`QUIET_SECS`] after [`SETTLE_SECS`], and set
/// `state` back. Returns the name of the part and its result. Fails if the state cannot be set
/// back.
async fn other_state(ctx: &mut Ctx, mp: &str, state: &str) -> Result<(&'static str, Check), Fail> {
    let other = if state == "PLAYING" {
        "PAUSED"
    } else {
        "PLAYING"
    };
    let name = quiet_name(other);
    // Driver and Apple TV must agree before the command.
    let shown = match stable_playback(ctx).await {
        Ok(shown) => shown,
        Err(e) if e.skip => return Ok((name, Err(e))),
        Err(e) => return Err(e),
    };
    if shown != state {
        return Ok((
            name,
            Err(Fail::skip(format!("the state changed to {shown}"))),
        ));
    }
    set_play_state(ctx, other).await?;
    ctx.client.listen(SETTLE_SECS).await?;
    let from = Instant::now();
    ctx.client.listen(QUIET_SECS).await?;
    let result = sends_in(ctx, mp, Some(from), limit_of(other), 0);
    set_play_state(ctx, state)
        .await
        .map_err(|e| Fail::new(format!("set back to {state}: {}", e.msg)))?;
    Ok((name, result))
}

/// Name of the quiet part for a media player state.
fn quiet_name(state: &str) -> &'static str {
    if state == "PLAYING" {
        "playing"
    } else {
        "paused or idle"
    }
}

/// Send limit of a quiet window for a media player state.
fn limit_of(state: &str) -> usize {
    if state == "PLAYING" {
        PLAYING_LIMIT
    } else {
        IDLE_LIMIT
    }
}

/// One text for all parts. Fails if a part failed; a skipped part is named in the text.
fn combine(parts: &[(&str, Check)], note: Option<String>) -> Check {
    let mut text = String::new();
    let mut failed = false;
    for (name, result) in parts {
        if !text.is_empty() {
            text.push_str("; ");
        }
        let _ = match result {
            Ok(t) => write!(text, "{name}: {t}"),
            Err(e) if e.skip => write!(text, "{name}: SKIP {}", e.msg),
            Err(e) => {
                failed = true;
                write!(text, "{name}: FAIL {}", e.msg)
            }
        };
    }
    if let Some(note) = note {
        let _ = write!(text, "; {note}");
    }
    if failed {
        Err(Fail::new(text))
    } else {
        Ok(text)
    }
}

/// [`check_sends`] for the sends of the media player `mp` from `from` (all sends if `None`)
/// until now.
fn sends_in(ctx: &Ctx, mp: &str, from: Option<Instant>, limit: usize, same_limit: usize) -> Check {
    let all: Vec<&PositionSend> = ctx.client.position_sends(mp).collect();
    let split = from.map_or(0, |from| all.partition_point(|s| s.at < from));
    let origin = from.or_else(|| all.first().map(|s| s.at));
    check_sends(
        all[..split].last().copied(),
        &all[split..],
        origin,
        limit,
        same_limit,
    )
}

/// Fails if `sends` has more than `limit` sends, or more than `same_limit` sends with nothing new
/// against the send before it (`last` for the first one). The text lists each send with its time
/// after `origin`.
fn check_sends(
    last: Option<&PositionSend>,
    sends: &[&PositionSend],
    origin: Option<Instant>,
    limit: usize,
    same_limit: usize,
) -> Check {
    let mut same = 0;
    let mut list = String::new();
    let mut before = last;
    for send in sends {
        let old = before.is_some_and(|b| nothing_new(b, send));
        same += usize::from(old);
        if !list.is_empty() {
            list.push_str(", ");
        }
        let after = origin.map_or(0.0, |o| send.at.saturating_duration_since(o).as_secs_f64());
        let number = |n: Option<f64>| n.map_or("none".to_owned(), |n| n.to_string());
        let _ = write!(
            list,
            "+{after:.1} s: {} s at {} {} length {}{}",
            number(send.position),
            send.updated_at.get(11..23).unwrap_or(&send.updated_at),
            send.state,
            number(send.duration),
            if old { " (nothing new)" } else { "" }
        );
        before = Some(send);
    }
    let text = format!(
        "{} position sends (limit {limit}), {same} with nothing new (limit {same_limit}): [{list}]",
        sends.len()
    );
    if sends.len() > limit || same > same_limit {
        Err(Fail::new(text))
    } else {
        Ok(text)
    }
}

/// Largest difference of two starts (time minus position) in microseconds that counts as the
/// same start. The driver uses 1 ms on its exact times. The sent times are cut to milliseconds:
/// a start within 1 ms stays within 1 ms, but a start that moved by less than 2 ms can look the
/// same.
const SAME_START_MICROS: i64 = 1000;

/// True if `new` shows the Remote nothing new after `last`, by the rule of the driver:
/// - the same time and position;
/// - or the same state and length, and:
///   - while `PLAYING` with a length above 0: the same start (time minus position);
///   - else: the same position, or while `PLAYING` the same start.
fn nothing_new(last: &PositionSend, new: &PositionSend) -> bool {
    let (Some(p0), Some(p1)) = (last.position, new.position) else {
        return false;
    };
    if !new.updated_at.is_empty() && new.updated_at == last.updated_at && p0 == p1 {
        return true;
    }
    if last.state != new.state || last.duration != new.duration {
        return false;
    }
    let same_start = || match (time_of(&last.updated_at), time_of(&new.updated_at)) {
        (Some(t0), Some(t1)) => {
            // Positions are whole seconds.
            #[expect(clippy::cast_possible_truncation, reason = "whole seconds")]
            let moved = ((p1 - p0) * 1_000_000.0) as i64;
            (t1 - t0 - moved).abs() <= SAME_START_MICROS
        }
        _ => false,
    };
    let playing = new.state == "PLAYING";
    if playing && new.duration.is_some_and(|d| d > 0.0) {
        same_start()
    } else {
        p0 == p1 || (playing && same_start())
    }
}

/// Microseconds since 1970 of a time like `2026-12-11T10:00:01.123Z` (or with an offset such as
/// `+00:00`).
pub(super) fn time_of(text: &str) -> Option<i64> {
    let b = text.as_bytes();
    let num = |from: usize, to: usize| -> Option<i64> { text.get(from..to)?.parse().ok() };
    if b.get(4) != Some(&b'-') || b.get(10) != Some(&b'T') {
        return None;
    }
    let (year, month, day) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let secs = num(11, 13)? * 3600 + num(14, 16)? * 60 + num(17, 19)?;
    let mut at = 19;
    let mut micros = 0;
    if b.get(at) == Some(&b'.') {
        at += 1;
        let digits = b[at..].iter().take_while(|c| c.is_ascii_digit()).count();
        let used = digits.min(6);
        micros = num(at, at + used)? * 10_i64.pow(6 - u32::try_from(used).ok()?);
        at += digits;
    }
    let offset = match b.get(at)? {
        b'Z' => 0,
        sign @ (b'+' | b'-') => {
            let minutes = num(at + 1, at + 3)? * 60 + num(at + 4, at + 6)?;
            if *sign == b'+' { minutes } else { -minutes }
        }
        _ => return None,
    };
    let days = days_from_civil(year, month, day);
    Some((days * 86_400 + secs - offset * 60) * 1_000_000 + micros)
}

/// Days since 1970-01-01 of a date in the Gregorian calendar.
const fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    fn send(position: f64, time: &str, state: &str, duration: Option<f64>) -> PositionSend {
        PositionSend {
            entity: "mp".to_owned(),
            at: Instant::now(),
            position: Some(position),
            updated_at: format!("2026-12-11T10:00:{time}Z"),
            state: state.to_owned(),
            duration,
        }
    }

    #[test]
    fn time_of_reads_the_driver_format() {
        assert_eq!(Some(0), time_of("1970-01-01T00:00:00.000Z"));
        assert_eq!(Some(0), time_of("1970-01-01T00:00:00Z"));
        assert_eq!(
            Some(1_796_983_201_123_000),
            time_of("2026-12-11T10:00:01.123Z")
        );
        assert_eq!(
            time_of("2026-12-11T10:00:01.5Z"),
            time_of("2026-12-11T11:00:01.500000+01:00")
        );
        assert_eq!(None, time_of(""));
        assert_eq!(None, time_of("2026-12-11 10:00:01Z"));
    }

    #[test]
    fn nothing_new_follows_the_driver_rule() {
        let len = Some(200.0);
        // Counting: the same start is nothing new, also with a time that differs by 1 ms.
        assert!(nothing_new(
            &send(10.0, "00.000", "PLAYING", len),
            &send(11.0, "01.001", "PLAYING", len)
        ));
        assert!(!nothing_new(
            &send(10.0, "00.000", "PLAYING", len),
            &send(11.0, "01.002", "PLAYING", len)
        ));
        // Counting: the same position with a new time is new.
        assert!(!nothing_new(
            &send(10.0, "00.000", "PLAYING", len),
            &send(10.0, "05.000", "PLAYING", len)
        ));
        // A new state or length is new.
        assert!(!nothing_new(
            &send(10.0, "00.000", "PLAYING", len),
            &send(10.0, "00.500", "PAUSED", len)
        ));
        assert!(!nothing_new(
            &send(10.0, "00.000", "PLAYING", len),
            &send(11.0, "01.000", "PLAYING", Some(201.0))
        ));
        // The same pair is nothing new, also with a new state.
        assert!(nothing_new(
            &send(10.0, "00.000", "PLAYING", len),
            &send(10.0, "00.000", "PAUSED", len)
        ));
        // Not counting: a new time with the same position is nothing new.
        assert!(nothing_new(
            &send(30.0, "00.000", "PAUSED", len),
            &send(30.0, "05.000", "PAUSED", len)
        ));
        assert!(!nothing_new(
            &send(30.0, "00.000", "PAUSED", len),
            &send(33.0, "05.000", "PAUSED", len)
        ));
        // Playing with a length of 0 or none: the same position or the same start.
        assert!(nothing_new(
            &send(0.0, "00.000", "PLAYING", Some(0.0)),
            &send(0.0, "04.000", "PLAYING", Some(0.0))
        ));
        assert!(nothing_new(
            &send(5.0, "00.000", "PLAYING", None),
            &send(9.0, "04.000", "PLAYING", None)
        ));
        assert!(!nothing_new(
            &send(5.0, "00.000", "PLAYING", None),
            &send(6.0, "04.000", "PLAYING", None)
        ));
    }

    #[test]
    fn check_sends_counts_and_lists() {
        let a = send(0.0, "00.000", "PAUSED", None);
        let b = send(0.0, "01.000", "PAUSED", None);
        let c = send(0.0, "02.000", "PAUSED", None);
        // The first send is new without a send before it.
        assert!(check_sends(None, &[&a], None, 1, 0).is_ok());
        // The first send is compared with the one before the window.
        let fail = check_sends(Some(&a), &[&b], None, 1, 0).unwrap_err();
        assert!(
            fail.msg.contains("1 with nothing new (limit 0)"),
            "{}",
            fail.msg
        );
        assert!(
            fail.msg
                .contains("0 s at 10:00:01.000 PAUSED length none (nothing new)"),
            "{}",
            fail.msg
        );
        // Too many sends fail.
        let fail = check_sends(None, &[&a, &b, &c], None, 2, 5).unwrap_err();
        assert!(
            fail.msg.starts_with("3 position sends (limit 2)"),
            "{}",
            fail.msg
        );
    }

    #[test]
    fn combine_fails_on_a_failed_part() {
        let parts = [
            ("start", Ok("ok".to_owned())),
            ("playing", Err(Fail::skip("nothing plays"))),
        ];
        assert_eq!(
            Some("start: ok; playing: SKIP nothing plays"),
            combine(&parts, None).ok().as_deref()
        );
        let parts = [("start", Err(Fail::new("too many")))];
        assert_eq!(
            "start: FAIL too many; note",
            combine(&parts, Some("note".to_owned())).unwrap_err().msg
        );
    }
}
