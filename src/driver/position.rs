// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! The position pre-filter of the media player: drops a position pair that gives the Remotes
//! nothing new, so that the library does not send it and does not count on from a new base.
//!
//! The actor sends the position as a pair: the position in whole seconds and the time at which
//! the Apple TV was at that position. While playing with a length, the Remote counts on from the
//! pair. Each pair that the actor builds from one MRP value has the same start (time minus
//! position), so it is not sent again.

use crate::entities::media_player::{PlayerChange, Position, position_text};
use jiff::{SignedDuration, Timestamp};
use ucr_integration::entity::{MediaPlayerState, MediaPlayerUpdate};

/// Largest difference of two starts (time minus position) that counts as the same start. The
/// time of the actor comes from floating point math, see `media_player::position_pair`, so the
/// same start could differ by some microseconds. 1 ms is far above that and far below the whole
/// seconds that the Remote shows.
const SAME_START_TOLERANCE: SignedDuration = SignedDuration::from_millis(1);

/// A position pair that was sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pair {
    position: u32,
    time: Timestamp,
}

/// True if the pairs (`time`, `position`) and (`sent_time`, `sent_position`) start at the same
/// time: the times differ by the difference of the positions in seconds, at most
/// [`SAME_START_TOLERANCE`] more or less.
fn same_start(time: Timestamp, position: u32, sent_time: Timestamp, sent_position: u32) -> bool {
    let moved = i64::from(position) - i64::from(sent_position);
    time.duration_since(sent_time)
        .checked_sub(SignedDuration::from_secs(moved))
        .is_some_and(|offset| (-SAME_START_TOLERANCE..=SAME_START_TOLERANCE).contains(&offset))
}

/// The position pre-filter of one media player. It keeps what the Remotes have of the position:
/// the last pair that was sent, and the last known state and length.
#[derive(Debug, Default)]
pub struct PositionFilter {
    pair: Option<Pair>,
    state: Option<MediaPlayerState>,
    duration: Option<u32>,
}

impl PositionFilter {
    /// True if `position` gives the Remotes nothing new. Each Remote has the shown pair, or a
    /// pair counted on from it. The position is not new if `state` and `duration` are the
    /// known ones or `None`, and:
    /// - the position and the time are those of the shown pair.
    /// - while `PLAYING` with a length (counted on), with a time: the position starts at the same
    ///   time as the shown one (time minus position is the same, see [`same_start`]). The Remote
    ///   counts on to the same values.
    /// - while not counted on (a state that is not `PLAYING`, or a length of 0 or no length), with
    ///   or without a time: the position is the shown position. A new time changes nothing.
    /// - while `PLAYING` with a length of 0 or no length, with a time: also a position that starts
    ///   at the same time as the shown one, as the Apple TV can send new values with the same
    ///   start for live content.
    ///
    /// A new state or length always sends the pair: the library counts on from the time of a
    /// state change. Without a known state, only the same position and time are not new.
    fn same_position(
        &self,
        state: Option<MediaPlayerState>,
        duration: Option<u32>,
        position: Position,
    ) -> bool {
        let Some(sent) = self.pair else {
            return false;
        };
        let same_state = state.is_none_or(|state| self.state == Some(state));
        let same_duration = duration.is_none_or(|duration| self.duration == Some(duration));
        if !same_state || !same_duration {
            return false;
        }
        let Position { seconds, at } = position;
        if at == Some(sent.time) && seconds == sent.position {
            return true;
        }
        let Some(state) = self.state else {
            return false;
        };
        let playing = state == MediaPlayerState::Playing;
        // The length of the change is the known one, or `None`.
        let counting = playing && self.duration.is_some_and(|length| length > 0);
        let starts_same = |time| same_start(time, seconds, sent.time, sent.position);
        match at {
            Some(time) if counting => starts_same(time),
            Some(time) => seconds == sent.position || (playing && starts_same(time)),
            None => !counting && seconds == sent.position,
        }
    }

    /// The update of a media player for the library. A position pair that gives the Remotes
    /// nothing new (see [`Self::same_position`]) is left out. A pair without a time gets the time
    /// of now: the library has no `null` time. `None` if nothing is left.
    pub fn apply(&mut self, change: PlayerChange) -> Option<MediaPlayerUpdate> {
        let PlayerChange {
            update,
            state,
            duration,
            position,
        } = change;
        let pair = position
            .filter(|&position| !self.same_position(state, duration, position))
            .map(|Position { seconds, at }| Pair {
                position: seconds,
                time: at.unwrap_or_else(Timestamp::now),
            });
        if pair.is_some() {
            self.pair = pair;
        }
        if state.is_some() {
            self.state = state;
        }
        if duration.is_some() {
            self.duration = duration;
        }
        if update.is_none() && state.is_none() && duration.is_none() && pair.is_none() {
            return None;
        }
        let mut update = update.unwrap_or_default();
        if let Some(state) = state {
            update = update.state(state);
        }
        if let Some(duration) = duration {
            update = update.duration(duration);
        }
        if let Some(Pair { position, time }) = pair {
            update = update
                .position(position)
                .position_updated_at(position_text(time));
        }
        Some(update)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use MediaPlayerState as S;
    use serde_json::{Map, Value, json};
    use ucr_integration::entity::{EntityKind as _, MediaPlayer};

    /// Attribute with the playback position in seconds.
    const MEDIA_POSITION: &str = "media_position";

    /// Attribute with the time of the position.
    const POSITION_UPDATED_AT: &str = "media_position_updated_at";

    /// The position and time of a playing media player with a length, counted on to `now`: the
    /// position grows by the whole seconds from the time of the pair to `now`, and the time by
    /// the same seconds, so the time stays in the last second. The position stops at the length,
    /// with the time at which it reached the length. Both pairs have the same start, see
    /// [`PositionFilter::same_position`]. The oracle of the parity test with the count of the
    /// library.
    ///
    /// `None` when the state is not `PLAYING`, the length is 0 or not there, there is no
    /// position or no time, the time is not at least 1 s before `now`, or the position is at or
    /// after the length.
    fn counted_pair(change: &PlayerChange, now: Timestamp) -> Option<(u32, Timestamp)> {
        if change.state != Some(S::Playing) {
            return None;
        }
        let Position { seconds, at } = change.position?;
        let time = at?;
        let duration = change.duration.filter(|&duration| duration > 0)?;
        // `as_secs` rounds toward zero: whole seconds rounded down for a time in the past.
        let elapsed = u32::try_from(now.duration_since(time).as_secs()).ok()?;
        let step = if seconds.saturating_add(elapsed) >= duration {
            // Also 0 when the position is at or after the length.
            duration.saturating_sub(seconds)
        } else {
            elapsed
        };
        if step == 0 {
            return None;
        }
        let new_time = time
            .checked_add(SignedDuration::from_secs(i64::from(step)))
            .ok()?;
        Some((seconds.saturating_add(step), new_time))
    }

    /// A change with a state.
    fn state(state: S) -> PlayerChange {
        PlayerChange {
            state: Some(state),
            ..PlayerChange::default()
        }
    }

    /// A change with a position pair. `secs`: the time of [`at`] for `secs`, or `None` for no
    /// time.
    fn pair(position: u32, secs: Option<f64>) -> PlayerChange {
        PlayerChange {
            position: Some(Position {
                seconds: position,
                at: secs.map(at),
            }),
            ..PlayerChange::default()
        }
    }

    /// A change with a state, a length and a position pair, see [`pair`].
    fn full(state: S, duration: Option<u32>, position: u32, secs: Option<f64>) -> PlayerChange {
        PlayerChange {
            state: Some(state),
            duration,
            ..pair(position, secs)
        }
    }

    /// A filter that has seen `change`.
    fn filter_after(change: PlayerChange) -> PositionFilter {
        let mut filter = PositionFilter::default();
        filter.apply(change);
        filter
    }

    /// Run the filter on `change` and return the attributes that the library sends.
    fn apply(filter: &mut PositionFilter, change: PlayerChange) -> Map<String, Value> {
        filter.apply(change).map_or_default(MediaPlayer::attributes)
    }

    /// Whether the filter keeps the position pair of `change`.
    fn sends_pair(filter: &mut PositionFilter, change: PlayerChange) -> bool {
        let left = apply(filter, change);
        assert_eq!(
            left.contains_key(MEDIA_POSITION),
            left.contains_key(POSITION_UPDATED_AT),
            "{left:?}"
        );
        left.contains_key(MEDIA_POSITION)
    }

    /// The time `secs` seconds after `2026-12-11T10:00:00.250000Z`, in whole microseconds as
    /// the times of the actor.
    fn at(secs: f64) -> Timestamp {
        let base: Timestamp = "2026-12-11T10:00:00.250000Z".parse().expect("time");
        let offset = SignedDuration::try_from_secs_f64(secs).expect("offset");
        let time = base.checked_add(offset).expect("time");
        Timestamp::from_microsecond(time.as_microsecond()).expect("time")
    }

    /// [`at`] as text.
    fn time_after(secs: f64) -> String {
        position_text(at(secs))
    }

    #[test]
    fn position_without_time_is_sent_when_equal_to_the_known_one() {
        let mut filter = filter_after(PlayerChange {
            duration: Some(200),
            ..PlayerChange::default()
        });
        // Without a known state, a position without a time is sent, also when it is equal to the
        // known one.
        for position in [0, 0, 2] {
            let left = apply(&mut filter, pair(position, None));
            assert!(left[POSITION_UPDATED_AT].is_string(), "{left:?}");
            assert_eq!(json!(position), left[MEDIA_POSITION]);
            assert_eq!(Some(position), filter.pair.map(|pair| pair.position));
        }
    }

    #[test]
    fn position_is_sent_with_new_state() {
        let mut filter = filter_after(full(S::Paused, None, 130, None));
        let left = apply(&mut filter, full(S::Playing, None, 130, None));
        assert!(left[POSITION_UPDATED_AT].is_string(), "{left:?}");
        assert_eq!(json!("PLAYING"), left["state"]);
        assert_eq!(Some(S::Playing), filter.state);
    }

    #[test]
    fn position_is_sent_with_new_duration() {
        let length = |duration| PlayerChange {
            duration: Some(duration),
            ..pair(130, None)
        };
        let mut filter = filter_after(length(100));
        assert!(sends_pair(&mut filter, length(200)));
        assert_eq!(Some(200), filter.duration);
    }

    /// The other attributes go out as they are, also without a position.
    #[test]
    fn other_attributes_are_kept() {
        let mut filter = PositionFilter::default();
        let title = PlayerChange {
            update: Some(MediaPlayerUpdate::new().title("Song")),
            ..PlayerChange::default()
        };
        let left = apply(&mut filter, title);
        assert_eq!(json!({ "media_title": "Song" }), Value::Object(left));
        assert_eq!(None, filter.apply(PlayerChange::default()));
    }

    #[test]
    fn same_position_and_time_is_not_sent() {
        let time = time_after(0.0);
        let mut filter = filter_after(state(S::Playing));
        // The time of the actor is kept.
        let left = apply(&mut filter, pair(10, Some(0.0)));
        assert_eq!(json!(time), left[POSITION_UPDATED_AT]);
        assert_eq!(2, left.len(), "{left:?}");
        assert!(!sends_pair(&mut filter, pair(10, Some(0.0))));
        // Paused: a new position is sent, the same position with a new time is not.
        filter.apply(state(S::Paused));
        assert!(sends_pair(&mut filter, pair(11, Some(0.0))));
        assert!(!sends_pair(&mut filter, pair(11, Some(1.0))));
    }

    /// The library counts on from the time of each state change, so a pair with a new state or
    /// length is sent, also with the same position and time or the same start.
    #[test]
    fn a_state_change_with_the_same_start_still_sends_the_pair() {
        let first = || full(S::Playing, Some(300), 85, Some(0.0));
        for next in [
            || full(S::Paused, Some(300), 85, Some(0.0)),
            || full(S::Paused, Some(300), 88, Some(3.0)),
            || full(S::Buffering, Some(300), 88, Some(3.0)),
            || full(S::Playing, Some(400), 85, Some(0.0)),
            || full(S::Playing, Some(400), 88, Some(3.0)),
        ] {
            let mut filter = filter_after(first());
            assert!(sends_pair(&mut filter, next()), "{:?}", next());
            // The same pair with the new state and length again is not new.
            assert!(!sends_pair(&mut filter, next()), "{:?}", next());
        }
    }

    /// A position without a time that is not counted on (a state that is not `PLAYING`, or
    /// `PLAYING` with a length of 0 or no length) goes out once. The same position again with the
    /// same state gets no new time. With a length, `PLAYING` gets a new time each time.
    #[test]
    fn a_position_that_is_not_counted_on_gets_no_new_time() {
        let zero = |state| full(state, Some(0), 0, None);
        for state_now in [S::Off, S::Standby, S::Paused, S::Buffering, S::Unavailable] {
            let mut filter = filter_after(state(state_now));
            let first = apply(&mut filter, zero(state_now));
            assert!(first[POSITION_UPDATED_AT].is_string(), "{state_now:?}");
            let sent = filter.pair;
            for _ in 0..3 {
                assert!(!sends_pair(&mut filter, zero(state_now)), "{state_now:?}");
                // A position change only: no state and no length.
                assert!(!sends_pair(&mut filter, pair(0, None)), "{state_now:?}");
            }
            assert_eq!(sent, filter.pair);
        }
        // A new state or a new position goes out with a new time.
        let mut filter = filter_after(zero(S::Standby));
        assert!(sends_pair(&mut filter, zero(S::Paused)));
        let moved = apply(&mut filter, pair(5, None));
        assert!(moved[POSITION_UPDATED_AT].is_string());
        // `PLAYING` with a length of 0, as for live content: not counted on.
        assert!(sends_pair(&mut filter, zero(S::Playing)));
        assert!(!sends_pair(&mut filter, zero(S::Playing)));
        let no_length = || full(S::Playing, None, 0, None);
        let mut without_length = filter_after(state(S::Playing));
        assert!(sends_pair(&mut without_length, no_length()));
        assert!(!sends_pair(&mut without_length, no_length()));
        // `PLAYING` with a length: the Remote counts on, so the position gets the time of now.
        let with_length = || full(S::Playing, Some(300), 0, None);
        assert!(sends_pair(&mut filter, with_length()));
        assert!(sends_pair(&mut filter, with_length()));
    }

    /// A pair with a time that is not counted on is not sent with a new time for the same
    /// position.
    #[test]
    fn a_pair_that_is_not_counted_on_is_not_sent_with_a_new_time() {
        let with = |state, position, secs| full(state, Some(300), position, Some(secs));
        for state_now in [S::Off, S::Standby, S::Paused, S::Buffering, S::Unavailable] {
            let mut filter = filter_after(with(state_now, 90, 0.0));
            let sent = filter.pair;
            assert!(
                !sends_pair(&mut filter, with(state_now, 90, 5.0)),
                "{state_now:?}"
            );
            assert_eq!(sent, filter.pair);
            // A new position goes out, also with the same start.
            assert!(
                sends_pair(&mut filter, with(state_now, 96, 6.0)),
                "{state_now:?}"
            );
            // A change to `PLAYING` sends the new pair with the state.
            assert!(
                sends_pair(&mut filter, with(S::Playing, 96, 7.0)),
                "{state_now:?}"
            );
        }
        // `PLAYING` with a length of 0 or no length: the same position with a new time is not
        // sent, nor live content whose position moves on with the same start.
        for length in [Some(0), None] {
            let live = |position, secs| full(S::Playing, length, position, Some(secs));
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
        let playing = |state, position, secs| full(state, Some(300), position, Some(secs));
        let first = || filter_after(playing(S::Playing, 85, 0.0));
        let mut filter = first();
        let sent = filter.pair;
        for second in 1..=7_u32 {
            let next = playing(S::Playing, 85 + second, f64::from(second));
            assert!(!sends_pair(&mut filter, next), "{second}");
        }
        // Float noise of the actor time: up to 1 ms.
        for secs in [3.000_001, 2.999_999, 3.001, 2.999] {
            assert!(
                !sends_pair(&mut filter, playing(S::Playing, 88, secs)),
                "{secs}"
            );
        }
        // The filter keeps the first pair.
        assert_eq!(sent, filter.pair);
        // A seek, a jump, a new item or a start that moved by more than 1 ms.
        for (position, secs) in [(95, 3.0), (90, 5.3), (3, 10.0), (88, 3.0015), (88, 2.9985)] {
            let mut filter = first();
            let left = apply(&mut filter, playing(S::Playing, position, secs));
            assert_eq!(json!(position), left[MEDIA_POSITION], "{secs}");
            assert_eq!(json!(time_after(secs)), left[POSITION_UPDATED_AT]);
        }
        // Not `PLAYING`: the Remote does not count on, so a new position with the same start is
        // new.
        let mut paused = first();
        paused.apply(state(S::Paused));
        assert!(sends_pair(&mut paused, playing(S::Paused, 90, 5.0)));
    }

    /// The pair that the actor sends while playing has the same start for each second of the
    /// same MRP value, so it is sent once.
    #[test]
    fn actor_pairs_of_one_mrp_value_are_sent_once() {
        use crate::device::state::{Dirty, Power, Snapshot};
        use crate::entities::media_player;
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
            let dirty = if tenth == 0 {
                Dirty::PLAYBACK
            } else {
                Dirty::POSITION
            };
            let change = media_player::change(&s, dirty, now).expect("a change");
            if apply(&mut filter, change).contains_key(MEDIA_POSITION) {
                sends += 1;
            }
        }
        assert_eq!(1, sends);
    }

    /// A whole change of the actor with a new pair: the filter sends each attribute as it is.
    #[test]
    fn a_new_pair_keeps_all_attributes() {
        use crate::device::state::{Dirty, Power, Snapshot};
        use crate::entities::media_player;
        use ratv::mrp::PlaybackState;

        let s = Snapshot {
            connected: true,
            power: Power::On,
            state: Some(PlaybackState::Playing),
            title: Some("Song".into()),
            artist: Some("Band".into()),
            volume_level: Some(0.5),
            muted: Some(false),
            elapsed: Some(10.0),
            elapsed_timestamp: Some(100.0),
            rate: Some(1.0),
            duration: Some(200.0),
            ..Snapshot::default()
        };
        let change = media_player::change(&s, Dirty::ALL, 105.0).expect("a change");
        assert!(change.position.is_some_and(|p| p.at.is_some()));
        let expected = MediaPlayer::attributes(change.clone().into_update());
        assert_eq!(expected, apply(&mut PositionFilter::default(), change));
    }

    /// While playing with a length, the Remote counts the position on, so it also needs a
    /// position without a time that is equal to the known one, with a new time.
    #[test]
    fn a_counted_position_without_a_time_is_sent_again() {
        let mut filter = PositionFilter::default();
        for _ in 0..2 {
            let left = apply(&mut filter, full(S::Playing, Some(300), 0, None));
            assert_eq!(json!(0), left[MEDIA_POSITION]);
            assert!(left[POSITION_UPDATED_AT].is_string(), "{left:?}");
        }
    }

    #[test]
    fn counted_pair_of_a_playing_position() {
        let now: Timestamp = "2026-12-11T10:00:05.900000Z".parse().expect("time");
        let playing = |state, duration| full(state, duration, 10, Some(0.0));
        let change = playing(S::Playing, Some(100));
        assert_eq!(Some((15, at(5.0))), counted_pair(&change, now));

        // At most to the length, with the time at which it reached the length.
        let short = playing(S::Playing, Some(12));
        assert_eq!(Some((12, at(2.0))), counted_pair(&short, now));

        // Not counted: less than 1 s, not playing, at the length, a time after now, no time.
        let soon: Timestamp = "2026-12-11T10:00:01.200000Z".parse().expect("time");
        assert_eq!(None, counted_pair(&change, soon));
        assert_eq!(None, counted_pair(&playing(S::Paused, Some(100)), now));
        assert_eq!(None, counted_pair(&playing(S::Playing, Some(10)), now));
        let early: Timestamp = "2026-12-11T09:59:00Z".parse().expect("time");
        assert_eq!(None, counted_pair(&change, early));
        let no_time = full(S::Playing, Some(100), 10, None);
        assert_eq!(None, counted_pair(&no_time, now));
        // Live content has a length of 0 or none: the Remote does not count on.
        assert_eq!(None, counted_pair(&playing(S::Playing, Some(0)), now));
        assert_eq!(None, counted_pair(&playing(S::Playing, None), now));
    }

    /// The counted pair has the start of the sent pair, so the next actor pair with that start
    /// is not sent.
    #[test]
    fn an_actor_pair_after_a_counted_send_is_not_sent() {
        let now: Timestamp = "2026-12-11T10:00:21.900000Z".parse().expect("time");
        let first = || full(S::Playing, Some(300), 2, Some(0.0));
        assert_eq!(Some((23, at(21.0))), counted_pair(&first(), now));
        let mut filter = filter_after(first());
        let sent = filter.pair;
        assert!(!sends_pair(&mut filter, pair(23, Some(21.0))));
        assert!(!sends_pair(&mut filter, pair(24, Some(22.0))));
        assert_eq!(sent, filter.pair);
        assert!(sends_pair(&mut filter, pair(40, Some(22.0))));
    }

    /// The first position of an entity: a position without a time gets the time of now, so that
    /// the Remote has a time for the position. The time of the actor is kept.
    #[test]
    fn first_position_gets_timestamp() {
        let left = apply(&mut PositionFilter::default(), pair(5, None));
        assert!(left[POSITION_UPDATED_AT].is_string());

        let left = apply(&mut PositionFilter::default(), state(S::On));
        assert!(!left.contains_key(POSITION_UPDATED_AT));

        let left = apply(&mut PositionFilter::default(), pair(5, Some(0.0)));
        assert_eq!(json!(time_after(0.0)), left[POSITION_UPDATED_AT]);
    }

    /// The check of a pair with the same start, the most common position change while playing.
    #[test]
    fn alloc_same_start_check() {
        let filter = filter_after(full(S::Playing, Some(300), 85, Some(0.0)));
        let next = Position {
            seconds: 86,
            at: Some(at(1.0)),
        };
        let (same, allocs) =
            crate::util::alloc_count::measure(|| filter.same_position(None, None, next));
        assert!(same);
        assert_eq!(0, allocs.blocks, "{allocs:?}");
    }

    /// The filter with a known state on a pair with the same start: the pair is left out, and
    /// only the state goes to the library. The update of the library allocates the name, the
    /// text and the map node of the state.
    #[test]
    fn alloc_filter_of_a_same_start_pair() {
        let mut filter = filter_after(full(S::Playing, Some(300), 85, Some(0.0)));
        let (left, allocs) = crate::util::alloc_count::measure(|| {
            filter.apply(full(S::Playing, None, 86, Some(1.0)))
        });
        let left = left.map(MediaPlayer::attributes);
        assert_eq!(Some(json!({ "state": "PLAYING" })), left.map(Value::Object));
        assert_eq!(3, allocs.blocks, "{allocs:?}");
    }

    /// A new pair, as after a seek: the update of the library allocates the 2 names, the time text
    /// and the map node.
    #[test]
    fn alloc_filter_of_a_sent_pair() {
        let mut filter = filter_after(full(S::Playing, Some(300), 85, Some(0.0)));
        let mut position = 85;
        let (left, allocs) = crate::util::alloc_count::measure(|| {
            // Each run jumps to another start.
            position += 10;
            filter.apply(pair(position, Some(3.0)))
        });
        assert!(left.is_some());
        // The bytes limit is about 5 % above the measured value: other targets and Rust versions
        // can allocate a little more.
        assert!(allocs.blocks == 4 && allocs.bytes <= 740, "{allocs:?}");
    }

    /// A position change only, with the same start: nothing goes to the library, and nothing is
    /// allocated.
    #[test]
    fn alloc_filter_of_a_same_start_position() {
        let mut filter = filter_after(full(S::Playing, Some(300), 85, Some(0.0)));
        let (left, allocs) =
            crate::util::alloc_count::measure(|| filter.apply(pair(86, Some(1.0))));
        assert_eq!(None, left);
        assert_eq!(0, allocs.blocks, "{allocs:?}");
    }

    /// [`counted_pair`] counts on as the library does when it sends a kept position later: whole
    /// seconds since the report, at most to the length. The library counts from the time it got
    /// the report and gives the counted position the time of the send. It also counts on
    /// live content (a length of 0), which [`counted_pair`] does not.
    #[tokio::test]
    async fn counted_pair_matches_the_library_count() {
        use crate::test_support::TestDriver;
        use ucr_integration::entity::{CommandError, EntityHandle, MediaPlayerCommand};

        let driver = TestDriver::start().await;
        // (id, state, length)
        let cases = [
            ("media_player.playing", S::Playing, 100),
            ("media_player.short", S::Playing, 11),
            ("media_player.paused", S::Paused, 100),
            ("media_player.live", S::Playing, 0),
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
            let now = Timestamp::now();
            let now = Timestamp::from_microsecond(now.as_microsecond()).expect("time");
            let change = PlayerChange {
                state: Some(state),
                duration: Some(length),
                position: Some(Position {
                    seconds: 10,
                    at: Some(now),
                }),
                ..PlayerChange::default()
            };
            let update = PositionFilter::default()
                .apply(change.clone())
                .expect("an update");
            entity.update(update).await.expect("update");
            reported.push((id, change));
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
        for (id, change) in &reported {
            let library = counted[*id].as_u64().expect("a position");
            if *id == "media_player.live" {
                assert_eq!(None, counted_pair(change, after), "{id}");
                assert!(library > 10, "{id}: {library}");
                continue;
            }
            let ours =
                |now| counted_pair(change, now).map_or(10, |(position, _)| u64::from(position));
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
