// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! The position pre-filter of the media player: drops a position pair that gives the Remotes
//! nothing new, so that the library does not send it and does not count on from a new base.
//!
//! The actor sends the position as a pair: `media_position` in whole seconds and
//! `media_position_updated_at`, the time at which the Apple TV was at that position. While
//! playing with a length, the Remote counts on from the pair. Each pair that the actor builds
//! from one MRP value has the same start (time minus position), so it is not sent again.

use crate::entities::media_player::position_text;
use jiff::{SignedDuration, Timestamp};
use serde_json::{Map, Value};

/// Attribute with the state of the media player.
const STATE: &str = "state";

/// Attribute with the playback position in seconds.
const MEDIA_POSITION: &str = "media_position";

/// Attribute with the time of the position.
const POSITION_UPDATED_AT: &str = "media_position_updated_at";

/// Attribute with the length of the item in seconds.
const MEDIA_DURATION: &str = "media_duration";

/// Largest difference of two starts (time minus position) that counts as the same start. The
/// time of the actor comes from floating point math, see `media_player::position_pair`, so the
/// same start could differ by some microseconds. 1 ms is far above that and far below the whole
/// seconds that the Remote shows.
const SAME_START_TOLERANCE: SignedDuration = SignedDuration::from_millis(1);

/// A position pair that was sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pair {
    position: u64,
    /// `None` for a time that is not a valid time text.
    time: Option<Timestamp>,
}

/// What the Remotes have of the position of a media player: the last pair that was sent, and
/// the last known state and length.
#[derive(Debug, Clone, Copy, Default)]
struct Shown<'a> {
    pair: Option<Pair>,
    state: Option<&'a str>,
    duration: Option<u64>,
}

/// True if the position in `attrs` gives the Remotes nothing new against `shown`. Each Remote
/// has the shown pair, or a pair counted on from it. The position is not new if the
/// state and the length are the same as shown or left out, and:
/// - the position and the time are those of the shown pair.
/// - while `PLAYING` with a length (counted on), with a time: the position starts at the same
///   time as the shown one (time minus position is the same, see [`same_start`]). The Remote
///   counts on to the same values.
/// - while not counted on (a state that is not `PLAYING`, or a length of 0 or no length), with
///   or without a time: the position is the shown position. A new time changes nothing.
/// - while `PLAYING` with a length of 0 or no length, with a time: also a position that starts at
///   the same time as the shown one, as the Apple TV can send new values with the same start for
///   live content.
///
/// A new state or length always sends the pair: the library counts on from the time of a state
/// change. Without a known state, only the same position and time are not new.
fn same_position(shown: Shown<'_>, attrs: &Map<String, Value>) -> bool {
    let (Some(time), Some(position)) = (attrs.get(POSITION_UPDATED_AT), attrs.get(MEDIA_POSITION))
    else {
        return false;
    };
    let Some(sent) = shown.pair else {
        return false;
    };
    let same_state = attrs
        .get(STATE)
        .is_none_or(|state| state.as_str().is_some_and(|s| shown.state == Some(s)));
    let same_duration = attrs
        .get(MEDIA_DURATION)
        .is_none_or(|duration| duration.as_u64().is_some_and(|d| shown.duration == Some(d)));
    if !same_state || !same_duration {
        return false;
    }
    let Some(position) = position.as_u64() else {
        return false;
    };
    // `None`: no time. `Some(None)`: a time that is not a valid text.
    let time = match time {
        Value::Null => None,
        Value::String(text) => Some(text.parse::<Timestamp>().ok()),
        _ => return false,
    };
    if let Some(Some(time)) = time
        && sent.time == Some(time)
        && position == sent.position
    {
        return true;
    }
    let Some(state) = shown.state else {
        return false;
    };
    let playing = state == "PLAYING";
    // The length of `attrs` is the shown one, or left out.
    let counting = playing && shown.duration.is_some_and(|length| length > 0);
    let starts_same = |time: Option<Timestamp>| match (time, sent.time) {
        (Some(time), Some(sent_time)) => same_start(time, position, sent_time, sent.position),
        _ => false,
    };
    match time {
        Some(time) if counting => starts_same(time),
        Some(time) => position == sent.position || (playing && starts_same(time)),
        None => !counting && position == sent.position,
    }
}

/// True if the pairs (`time`, `position`) and (`sent_time`, `sent_position`) start at the same
/// time: the times differ by the difference of the positions in seconds, at most
/// [`SAME_START_TOLERANCE`] more or less.
fn same_start(time: Timestamp, position: u64, sent_time: Timestamp, sent_position: u64) -> bool {
    let (Ok(secs), Ok(sent_secs)) = (i64::try_from(position), i64::try_from(sent_position)) else {
        return false;
    };
    let Some(moved) = secs.checked_sub(sent_secs) else {
        return false;
    };
    time.duration_since(sent_time)
        .checked_sub(SignedDuration::from_secs(moved))
        .is_some_and(|offset| (-SAME_START_TOLERANCE..=SAME_START_TOLERANCE).contains(&offset))
}

/// Set `time` to the time of now, and return that time.
fn stamp(time: &mut Value) -> Timestamp {
    let now = Timestamp::now();
    *time = position_text(now).into();
    now
}

/// The position pre-filter of one media player. It keeps the last pair that was sent, and the
/// last known state and length, see [`Shown`].
#[derive(Debug, Default)]
pub struct PositionFilter {
    pair: Option<Pair>,
    /// The text is reused for each new state.
    state: Option<String>,
    duration: Option<u64>,
}

impl PositionFilter {
    fn shown(&self) -> Shown<'_> {
        Shown {
            pair: self.pair,
            state: self.state.as_deref(),
            duration: self.duration,
        }
    }

    /// Prepare the attributes of a media player for the library. A position pair that gives the
    /// Remotes nothing new (see [`same_position`]) is taken out. A pair that stays gets the time
    /// of now if its time is `null`: the library has no `null` time. A time without a position is
    /// taken out: the Remote keeps the position and time that it has.
    pub fn apply(&mut self, attrs: &mut Map<String, Value>) {
        if !attrs.contains_key(MEDIA_POSITION) {
            attrs.remove(POSITION_UPDATED_AT);
        } else if same_position(self.shown(), attrs) {
            attrs.remove(MEDIA_POSITION);
            attrs.remove(POSITION_UPDATED_AT);
        } else {
            self.pair = sent_pair(attrs);
        }
        if let Some(state) = attrs.get(STATE) {
            match (state.as_str(), &mut self.state) {
                (Some(state), Some(known)) => {
                    known.clear();
                    known.push_str(state);
                }
                (Some(state), known) => *known = Some(state.to_owned()),
                (None, known) => *known = None,
            }
        }
        if let Some(duration) = attrs.get(MEDIA_DURATION) {
            self.duration = duration.as_u64();
        }
    }
}

/// The pair of `attrs` that is sent. A `null` time gets the time of now. `None` without the time
/// attribute, or for a position that is not a whole number of 0 or more.
fn sent_pair(attrs: &mut Map<String, Value>) -> Option<Pair> {
    let time = match attrs.get_mut(POSITION_UPDATED_AT)? {
        Value::String(text) => text.parse::<Timestamp>().ok(),
        time @ Value::Null => Some(stamp(time)),
        _ => None,
    };
    let position = attrs.get(MEDIA_POSITION)?.as_u64()?;
    Some(Pair { position, time })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entities::media_player;
    use serde_json::json;

    /// The position and time of a playing media player with a length, counted on to `now`: the
    /// position grows by the whole seconds from `media_position_updated_at` to `now`, and the
    /// time by the same seconds, so the time stays in the last second. The position stops at the
    /// length (`media_duration`), with the time at which it reached the length. Both pairs have
    /// the same start, see [`same_position`]. The oracle of the parity test with the count of the
    /// library.
    ///
    /// `None` when the state is not `PLAYING`, the position is not a whole number of 0 or more,
    /// the length is 0 or not there, the time is not a valid text, the time is not at least 1 s
    /// before `now`, or the position is at or after the length.
    fn counted_pair(attrs: &Map<String, Value>, now: Timestamp) -> Option<(u64, Timestamp)> {
        if attrs.get(STATE).and_then(Value::as_str) != Some("PLAYING") {
            return None;
        }
        let position = attrs.get(MEDIA_POSITION).and_then(Value::as_u64)?;
        let duration = attrs
            .get(MEDIA_DURATION)
            .and_then(Value::as_u64)
            .filter(|&duration| duration > 0)?;
        let time = attrs
            .get(POSITION_UPDATED_AT)
            .and_then(Value::as_str)
            .and_then(|text| text.parse::<Timestamp>().ok())?;
        // `as_secs` rounds toward zero: whole seconds rounded down for a time in the past.
        let elapsed = u64::try_from(now.duration_since(time).as_secs()).ok()?;
        let step = if position.saturating_add(elapsed) >= duration {
            // Also 0 when the position is at or after the length.
            duration.saturating_sub(position)
        } else {
            elapsed
        };
        if step == 0 {
            return None;
        }
        let new_time = time
            .checked_add(SignedDuration::from_secs(i64::try_from(step).ok()?))
            .ok()?;
        Some((position.saturating_add(step), new_time))
    }

    /// The first attributes of an entity: a position without a time gets the time of now, so that
    /// the Remote has a time for the position.
    fn stamp_first_position(attrs: &mut Map<String, Value>) {
        if attrs.contains_key(MEDIA_POSITION)
            && let Some(time) = attrs.get_mut(POSITION_UPDATED_AT)
            && time.is_null()
        {
            stamp(time);
        }
    }

    fn map(v: Value) -> Map<String, Value> {
        v.as_object().cloned().expect("object")
    }

    /// A filter that has seen `attrs`.
    fn filter_after(attrs: Value) -> PositionFilter {
        let mut filter = PositionFilter::default();
        filter.apply(&mut map(attrs));
        filter
    }

    /// Run the filter on `attrs` and return what is left.
    fn apply(filter: &mut PositionFilter, attrs: Value) -> Map<String, Value> {
        let mut attrs = map(attrs);
        filter.apply(&mut attrs);
        attrs
    }

    /// Whether the filter keeps the position pair of `attrs`.
    fn sends_pair(filter: &mut PositionFilter, attrs: Value) -> bool {
        let left = apply(filter, attrs);
        assert_eq!(
            left.contains_key(MEDIA_POSITION),
            left.contains_key(POSITION_UPDATED_AT),
            "{left:?}"
        );
        left.contains_key(MEDIA_POSITION)
    }

    /// The time `secs` seconds after `2026-12-11T10:00:00.250000Z`.
    fn at(secs: f64) -> Timestamp {
        let base: Timestamp = "2026-12-11T10:00:00.250000Z".parse().expect("time");
        let offset = SignedDuration::try_from_secs_f64(secs).expect("offset");
        base.checked_add(offset).expect("time")
    }

    /// [`at`] as text.
    fn time_after(secs: f64) -> String {
        position_text(at(secs))
    }

    #[test]
    fn position_without_time_is_sent_when_equal_to_the_known_one() {
        // A position without a time is no sent pair.
        let mut filter = filter_after(json!({ MEDIA_POSITION: 0, MEDIA_DURATION: 200 }));
        assert_eq!(None, filter.pair);
        // Without a known state, a position without a time is sent, also when it is equal to the
        // known one.
        for position in [0, 0, 2] {
            let left = apply(
                &mut filter,
                json!({ MEDIA_POSITION: position, POSITION_UPDATED_AT: null }),
            );
            assert!(left[POSITION_UPDATED_AT].is_string(), "{left:?}");
            assert_eq!(json!(position), left[MEDIA_POSITION]);
            assert_eq!(Some(position), filter.pair.map(|pair| pair.position));
        }
    }

    #[test]
    fn position_is_sent_with_new_state() {
        let pair = json!({ "state": "PAUSED", MEDIA_POSITION: 130, POSITION_UPDATED_AT: null });
        let mut filter = filter_after(pair);
        let left = apply(
            &mut filter,
            json!({ "state": "PLAYING", MEDIA_POSITION: 130, POSITION_UPDATED_AT: null }),
        );
        assert!(left[POSITION_UPDATED_AT].is_string(), "{left:?}");
        assert_eq!(Some("PLAYING"), filter.state.as_deref());
    }

    #[test]
    fn position_is_sent_with_new_duration_and_no_time_without_position() {
        let mut filter = filter_after(
            json!({ MEDIA_DURATION: 100, MEDIA_POSITION: 130, POSITION_UPDATED_AT: null }),
        );
        let longer = json!({ MEDIA_DURATION: 200, MEDIA_POSITION: 130, POSITION_UPDATED_AT: null });
        assert!(sends_pair(&mut filter, longer));
        assert_eq!(Some(200), filter.duration);
        // No time without a position.
        let left = apply(
            &mut filter,
            json!({ "media_title": "Song", POSITION_UPDATED_AT: null }),
        );
        assert_eq!(map(json!({ "media_title": "Song" })), left);
    }

    #[test]
    fn same_position_and_time_is_not_sent() {
        let time = time_after(0.0);
        let mut filter = filter_after(json!({ "state": "PLAYING" }));
        let pair = json!({ MEDIA_POSITION: 10, POSITION_UPDATED_AT: time });
        // The time of the actor is kept.
        assert_eq!(map(pair.clone()), apply(&mut filter, pair.clone()));
        assert!(!sends_pair(&mut filter, pair));
        // Paused: a new position is sent, the same position with a new time is not.
        filter.apply(&mut map(json!({ "state": "PAUSED" })));
        let moved = json!({ MEDIA_POSITION: 11, POSITION_UPDATED_AT: time });
        assert!(sends_pair(&mut filter, moved));
        let later = json!({ MEDIA_POSITION: 11, POSITION_UPDATED_AT: time_after(1.0) });
        assert!(!sends_pair(&mut filter, later));
    }

    /// The library counts on from the time of each state change, so a pair with a new state or
    /// length is sent, also with the same position and time or the same start.
    #[test]
    fn a_state_change_with_the_same_start_still_sends_the_pair() {
        let pair = |state: &str, duration: u64, position: u64, secs: f64| {
            json!({
                "state": state,
                MEDIA_POSITION: position,
                MEDIA_DURATION: duration,
                POSITION_UPDATED_AT: time_after(secs),
            })
        };
        let first = pair("PLAYING", 300, 85, 0.0);
        for next in [
            pair("PAUSED", 300, 85, 0.0),
            pair("PAUSED", 300, 88, 3.0),
            pair("BUFFERING", 300, 88, 3.0),
            pair("PLAYING", 400, 85, 0.0),
            pair("PLAYING", 400, 88, 3.0),
        ] {
            let mut filter = filter_after(first.clone());
            assert!(sends_pair(&mut filter, next.clone()), "{next}");
            // The same pair with the new state and length again is not new.
            assert!(!sends_pair(&mut filter, next.clone()), "{next}");
        }
    }

    /// A position without a time that is not counted on (a state that is not `PLAYING`, or
    /// `PLAYING` with a length of 0 or no length) goes out once. The same position again with the
    /// same state gets no new time. With a length, `PLAYING` gets a new time each time.
    #[test]
    fn a_position_that_is_not_counted_on_gets_no_new_time() {
        let zero = |state: &str| {
            json!({
                "state": state,
                MEDIA_POSITION: 0,
                MEDIA_DURATION: 0,
                POSITION_UPDATED_AT: null,
            })
        };
        for state in ["OFF", "STANDBY", "PAUSED", "BUFFERING", "UNAVAILABLE"] {
            let mut filter = filter_after(json!({ "state": state }));
            let first = apply(&mut filter, zero(state));
            assert!(first[POSITION_UPDATED_AT].is_string(), "{state}");
            let sent = filter.pair;
            for _ in 0..3 {
                assert!(!sends_pair(&mut filter, zero(state)), "{state}");
                // A position change only: no state and no length.
                let only_position = json!({ MEDIA_POSITION: 0, POSITION_UPDATED_AT: null });
                assert!(!sends_pair(&mut filter, only_position), "{state}");
            }
            assert_eq!(sent, filter.pair);
        }
        // A new state or a new position goes out with a new time.
        let mut filter = filter_after(zero("STANDBY"));
        assert!(sends_pair(&mut filter, zero("PAUSED")));
        let moved = apply(
            &mut filter,
            json!({ MEDIA_POSITION: 5, POSITION_UPDATED_AT: null }),
        );
        assert!(moved[POSITION_UPDATED_AT].is_string());
        // `PLAYING` with a length of 0, as for live content: not counted on.
        assert!(sends_pair(&mut filter, zero("PLAYING")));
        assert!(!sends_pair(&mut filter, zero("PLAYING")));
        let mut no_length = zero("PLAYING");
        no_length
            .as_object_mut()
            .expect("object")
            .remove(MEDIA_DURATION);
        let mut without_length = filter_after(json!({ "state": "PLAYING" }));
        assert!(sends_pair(&mut without_length, no_length.clone()));
        assert!(!sends_pair(&mut without_length, no_length));
        // `PLAYING` with a length: the Remote counts on, so the position gets the time of now.
        let with_length = || {
            let mut attrs = zero("PLAYING");
            attrs[MEDIA_DURATION] = json!(300);
            attrs
        };
        assert!(sends_pair(&mut filter, with_length()));
        assert!(sends_pair(&mut filter, with_length()));
    }

    /// A pair with a time that is not counted on is not sent with a new time for the same
    /// position.
    #[test]
    fn a_pair_that_is_not_counted_on_is_not_sent_with_a_new_time() {
        let pair = |state: &str, position: u64, secs: f64| {
            json!({
                "state": state,
                MEDIA_POSITION: position,
                MEDIA_DURATION: 300,
                POSITION_UPDATED_AT: time_after(secs),
            })
        };
        for state in ["OFF", "STANDBY", "PAUSED", "BUFFERING", "UNAVAILABLE"] {
            let mut filter = filter_after(pair(state, 90, 0.0));
            let sent = filter.pair;
            assert!(!sends_pair(&mut filter, pair(state, 90, 5.0)), "{state}");
            assert_eq!(sent, filter.pair);
            // A new position goes out, also with the same start.
            assert!(sends_pair(&mut filter, pair(state, 96, 6.0)), "{state}");
            // A change to `PLAYING` sends the new pair with the state.
            assert!(sends_pair(&mut filter, pair("PLAYING", 96, 7.0)), "{state}");
        }
        // `PLAYING` with a length of 0 or no length: the same position with a new time is not
        // sent, nor live content whose position moves on with the same start.
        for length in [Some(0), None] {
            let live = |position: u64, secs: f64| {
                let mut attrs = pair("PLAYING", position, secs);
                let fields = attrs.as_object_mut().expect("object");
                match length {
                    Some(length) => fields.insert(MEDIA_DURATION.into(), json!(length)),
                    None => fields.remove(MEDIA_DURATION),
                };
                attrs
            };
            let mut filter = filter_after(live(0, 0.0));
            let sent = filter.pair;
            assert!(!sends_pair(&mut filter, live(0, 5.0)), "{length:?}");
            assert!(!sends_pair(&mut filter, live(5, 5.0)), "{length:?}");
            assert_eq!(sent, filter.pair);
            // Another start goes out.
            assert!(sends_pair(&mut filter, live(9, 5.0)), "{length:?}");
        }
    }

    /// While playing, each pair that the actor builds from one MRP value has the time of its whole
    /// second: the start (time minus position) stays the same, up to float noise. Such a pair is
    /// not sent. A pair with another start is sent, also one that differs by more than 1 ms.
    #[test]
    fn a_playing_pair_with_the_same_start_is_not_sent() {
        let playing = |state: &str, position: u64, secs: f64| {
            json!({
                "state": state,
                MEDIA_POSITION: position,
                MEDIA_DURATION: 300,
                POSITION_UPDATED_AT: time_after(secs),
            })
        };
        let first = || filter_after(playing("PLAYING", 85, 0.0));
        let mut filter = first();
        let sent = filter.pair;
        for second in 1..=7_u32 {
            let next = playing("PLAYING", 85 + u64::from(second), f64::from(second));
            assert!(!sends_pair(&mut filter, next), "{second}");
        }
        // Float noise of the actor time: up to 1 ms.
        for secs in [3.000_001, 2.999_999, 3.001, 2.999] {
            assert!(
                !sends_pair(&mut filter, playing("PLAYING", 88, secs)),
                "{secs}"
            );
        }
        // The filter keeps the first pair.
        assert_eq!(sent, filter.pair);
        // A seek, a jump, a new item or a start that moved by more than 1 ms.
        for (position, secs) in [(95, 3.0), (90, 5.3), (3, 10.0), (88, 3.0015), (88, 2.9985)] {
            let mut filter = first();
            let left = apply(&mut filter, playing("PLAYING", position, secs));
            assert_eq!(json!(position), left[MEDIA_POSITION], "{secs}");
            assert_eq!(json!(time_after(secs)), left[POSITION_UPDATED_AT]);
        }
        // Not `PLAYING`: the Remote does not count on, so a new position with the same start is
        // new.
        let mut paused = first();
        paused.apply(&mut map(json!({ "state": "PAUSED" })));
        assert!(sends_pair(&mut paused, playing("PAUSED", 90, 5.0)));
    }

    /// The pair that the actor sends while playing has the same start for each second of the
    /// same MRP value, so it is sent once.
    #[test]
    fn actor_pairs_of_one_mrp_value_are_sent_once() {
        use crate::device::state::{Dirty, Power, Snapshot};
        use crate::entities::{EntityKind, attributes};
        use ratv::mrp::PlaybackState;

        // MRP values with many digits.
        let s = Snapshot {
            connected: true,
            power: Power::On,
            state: Some(PlaybackState::Playing),
            elapsed: Some(10.123_456_789),
            elapsed_timestamp: Some(818_000_000.987_654_3),
            rate: Some(1.0),
            duration: Some(3600.0),
            ..Snapshot::default()
        };
        let mut filter = PositionFilter::default();
        let mut sends = 0;
        for tenth in 0..600_u32 {
            let now = 818_000_000.987_654_3 + f64::from(tenth) / 10.0;
            let mut attrs = Map::new();
            let dirty = if tenth == 0 {
                Dirty::PLAYBACK
            } else {
                Dirty::POSITION
            };
            attributes(&s, EntityKind::MediaPlayer, dirty, now, &mut attrs);
            filter.apply(&mut attrs);
            if attrs.contains_key(MEDIA_POSITION) {
                sends += 1;
            }
        }
        assert_eq!(1, sends);
    }

    /// While playing with a length, the Remote counts the position on, so it also needs a
    /// position without a time that is equal to the known one, with a new time.
    #[test]
    fn a_counted_position_without_a_time_is_sent_again() {
        let attrs = || {
            json!({
                "state": "PLAYING",
                MEDIA_POSITION: 0,
                MEDIA_DURATION: 300,
                POSITION_UPDATED_AT: null,
            })
        };
        let mut filter = PositionFilter::default();
        for _ in 0..2 {
            let left = apply(&mut filter, attrs());
            assert_eq!(json!(0), left[MEDIA_POSITION]);
            assert!(left[POSITION_UPDATED_AT].is_string(), "{left:?}");
        }
    }

    #[test]
    fn counted_pair_of_a_playing_position() {
        let now: Timestamp = "2026-12-11T10:00:05.900000Z".parse().expect("time");
        let attrs = map(json!({
            "state": "PLAYING",
            MEDIA_POSITION: 10,
            MEDIA_DURATION: 100,
            POSITION_UPDATED_AT: "2026-12-11T10:00:00.250000+00:00",
        }));
        assert_eq!(Some((15, at(5.0))), counted_pair(&attrs, now));

        // At most to the length, with the time at which it reached the length.
        let mut short = attrs.clone();
        short.insert(MEDIA_DURATION.into(), json!(12));
        assert_eq!(Some((12, at(2.0))), counted_pair(&short, now));

        // Not counted: less than 1 s, not playing, at the length, a time after now, no time.
        let soon: Timestamp = "2026-12-11T10:00:01.200000Z".parse().expect("time");
        assert_eq!(None, counted_pair(&attrs, soon));
        let mut paused = attrs.clone();
        paused.insert("state".into(), json!("PAUSED"));
        assert_eq!(None, counted_pair(&paused, now));
        let mut at_end = attrs.clone();
        at_end.insert(MEDIA_DURATION.into(), json!(10));
        assert_eq!(None, counted_pair(&at_end, now));
        let early: Timestamp = "2026-12-11T09:59:00Z".parse().expect("time");
        assert_eq!(None, counted_pair(&attrs, early));
        let mut no_time = attrs.clone();
        no_time.insert(POSITION_UPDATED_AT.into(), Value::Null);
        assert_eq!(None, counted_pair(&no_time, now));
        // Live content has a length of 0 or none: the Remote does not count on.
        let mut live = attrs;
        live.insert(MEDIA_DURATION.into(), json!(0));
        assert_eq!(None, counted_pair(&live, now));
        live.remove(MEDIA_DURATION);
        assert_eq!(None, counted_pair(&live, now));
    }

    /// The counted pair has the start of the sent pair, so the next actor pair with that start
    /// is not sent.
    #[test]
    fn an_actor_pair_after_a_counted_send_is_not_sent() {
        let now: Timestamp = "2026-12-11T10:00:21.900000Z".parse().expect("time");
        let first = json!({
            "state": "PLAYING",
            MEDIA_POSITION: 2,
            MEDIA_DURATION: 300,
            POSITION_UPDATED_AT: time_after(0.0),
        });
        assert_eq!(Some((23, at(21.0))), counted_pair(&map(first.clone()), now));
        let mut filter = filter_after(first);
        let sent = filter.pair;
        let pair = |position: u64, secs: f64| json!({ MEDIA_POSITION: position, POSITION_UPDATED_AT: time_after(secs) });
        assert!(!sends_pair(&mut filter, pair(23, 21.0)));
        assert!(!sends_pair(&mut filter, pair(24, 22.0)));
        assert_eq!(sent, filter.pair);
        assert!(sends_pair(&mut filter, pair(40, 22.0)));
    }

    #[test]
    fn first_position_gets_timestamp() {
        let mut attrs = map(json!({ MEDIA_POSITION: 5, POSITION_UPDATED_AT: null }));
        stamp_first_position(&mut attrs);
        assert!(attrs[POSITION_UPDATED_AT].is_string());

        let mut attrs = map(json!({ "state": "ON" }));
        stamp_first_position(&mut attrs);
        assert!(!attrs.contains_key(POSITION_UPDATED_AT));

        // The time of the actor is kept.
        let time = json!("2026-12-11T10:00:00.250000+00:00");
        let mut attrs = map(json!({ MEDIA_POSITION: 5, POSITION_UPDATED_AT: time }));
        stamp_first_position(&mut attrs);
        assert_eq!(time, attrs[POSITION_UPDATED_AT]);
    }

    /// The check of a pair with the same start, the most common position change while playing.
    #[test]
    fn alloc_same_start_check() {
        let filter = filter_after(json!({
            "state": "PLAYING",
            MEDIA_POSITION: 85,
            MEDIA_DURATION: 300,
            POSITION_UPDATED_AT: time_after(0.0),
        }));
        let attrs = map(json!({ MEDIA_POSITION: 86, POSITION_UPDATED_AT: time_after(1.0) }));
        let (same, allocs) =
            crate::util::alloc_count::measure(|| same_position(filter.shown(), &attrs));
        assert!(same);
        assert_eq!(0, allocs.blocks, "{allocs:?}");
    }

    /// The filter with a known state on a pair with the same start: the pair is taken out and
    /// the state text is reused.
    #[test]
    fn alloc_filter_of_a_same_start_pair() {
        let mut filter = filter_after(json!({
            "state": "PLAYING",
            MEDIA_POSITION: 85,
            MEDIA_DURATION: 300,
            POSITION_UPDATED_AT: time_after(0.0),
        }));
        let attrs = map(json!({
            "state": "PLAYING",
            MEDIA_POSITION: 86,
            POSITION_UPDATED_AT: time_after(1.0),
        }));
        let mut runs =
            Vec::with_capacity(usize::try_from(crate::util::alloc_count::RUNS + 1).expect("runs"));
        runs.resize(runs.capacity(), attrs);
        let (left, allocs) = crate::util::alloc_count::measure(|| {
            let mut attrs = runs.pop().expect("a run");
            filter.apply(&mut attrs);
            attrs
        });
        assert_eq!(map(json!({ "state": "PLAYING" })), left);
        assert_eq!(0, allocs.blocks, "{allocs:?}");
    }

    /// A time that is not a valid text gives no start: the pair is sent.
    #[test]
    fn a_pair_with_a_bad_time_is_sent() {
        let pair = |position: u64, time: &str| {
            json!({
                "state": "PLAYING",
                MEDIA_POSITION: position,
                MEDIA_DURATION: 300,
                POSITION_UPDATED_AT: time,
            })
        };
        let mut filter = filter_after(pair(85, "bad"));
        assert_eq!(Some(None), filter.pair.map(|pair| pair.time));
        assert!(sends_pair(&mut filter, pair(86, &time_after(1.0))));
        assert!(sends_pair(&mut filter, pair(87, "bad")));
        assert!(sends_pair(&mut filter, pair(87, "bad")));
    }

    /// [`counted_pair`] counts on as the library does when it sends a kept position later: whole
    /// seconds since the report, at most to the length. The library counts from the time it got
    /// the report and gives the counted position the time of the send (G7). It also counts on
    /// live content (a length of 0), which [`counted_pair`] does not.
    #[tokio::test]
    async fn counted_pair_matches_the_library_count() {
        use crate::test_support::TestDriver;
        use ucr_integration::entity::{
            CommandError, EntityHandle, MediaPlayer, MediaPlayerCommand,
        };

        let driver = TestDriver::start().await;
        // (id, state, length)
        let cases = [
            ("media_player.playing", "PLAYING", 100),
            ("media_player.short", "PLAYING", 11),
            ("media_player.paused", "PAUSED", 100),
            ("media_player.live", "PLAYING", 0),
        ];
        let mut reported = Vec::new();
        for (id, state, length) in cases {
            let entity = driver
                .handle()
                .add_entity(
                    MediaPlayer::entity(id, id),
                    |_: EntityHandle<MediaPlayer>, _: MediaPlayerCommand| async {
                        Ok::<(), CommandError>(())
                    },
                )
                .await
                .expect("add the entity");
            let attrs = map(json!({
                "state": state,
                MEDIA_POSITION: 10,
                MEDIA_DURATION: length,
                POSITION_UPDATED_AT: media_player::position_timestamp(),
            }));
            let update = media_player::update(attrs.clone()).expect("an update");
            entity.update(update).await.expect("update");
            reported.push((id, attrs));
        }
        // Part of the time check: the library counts whole seconds, so 1.5 s give 1 s.
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        let mut remote = driver.remote().await;
        let before = Timestamp::now();
        let answer = remote
            .request(
                "subscribe_events",
                Some(json!({ "entity_ids": cases.map(|(id, ..)| id) })),
            )
            .await
            .expect("an answer");
        assert_eq!(200, answer["code"], "{answer}");
        let mut counted = Map::new();
        for _ in &cases {
            let event = remote.expect_event("entity_change").await.expect("event");
            let data = &event["msg_data"];
            let id = data["entity_id"].as_str().expect("id").to_owned();
            counted.insert(id, data["attributes"][MEDIA_POSITION].clone());
        }
        let after = Timestamp::now();
        for (id, attrs) in &reported {
            let library = counted[*id].as_u64().expect("a position");
            if *id == "media_player.live" {
                assert_eq!(None, counted_pair(attrs, after), "{id}");
                assert!(library > 10, "{id}: {library}");
                continue;
            }
            let ours = |now| counted_pair(attrs, now).map_or(10, |(position, _)| position);
            // The library counts from the time it got the report, so on a slow machine it can be
            // one second behind.
            assert!(
                (ours(before).saturating_sub(1)..=ours(after)).contains(&library),
                "{id}: library {library}, ours {}..={}",
                ours(before),
                ours(after)
            );
        }
        remote.close().await;
        driver.stop().await.expect("a clean stop");
    }
}
