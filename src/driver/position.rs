// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! The position pre-filter of the media player: drops a position pair that gives the Remotes
//! nothing new, so that the library does not send it.
//!
//! The actor sends the position as a pair: the position in whole seconds and the time at which
//! the Apple TV was at that position. While playing with a length, the Remote keeps counting from
//! the pair. Each pair that the actor builds from one MRP value has the same start (time minus
//! position), so it is not sent again.

use crate::entities::media_player::{PlayerChange, Position, with_position};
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
    /// True if `position` gives the Remotes nothing new. Each Remote has the shown pair and
    /// keeps counting from it while `PLAYING` with a length. A position with the position and the
    /// time of the shown pair is never new, also with a new state or length. Another position is
    /// not new if `state` and `duration` are the known ones or `None`, and:
    /// - while `PLAYING` with a length (the Remote keeps counting), with a time: the position
    ///   starts at the same time as the shown one (time minus position is the same, see
    ///   [`same_start`]). The Remote keeps counting to the same values.
    /// - while the Remote does not keep counting (a state that is not `PLAYING`, or a length of 0
    ///   or no length), with or without a time: the position is the shown position. A new time
    ///   changes nothing.
    /// - while `PLAYING` with a length of 0 or no length, with a time: also a position that starts
    ///   at the same time as the shown one, as the Apple TV can send new values with the same start
    ///   for live content.
    ///
    /// A new state or length sends each other pair: the Remote keeps counting from the time of the
    /// pair, so the time must be fresh with the new state or length. Without a known state, only
    /// the same position and time are not new.
    /// After [`Self::forget_pair`] or a clear of the media, each position is new.
    fn same_position(
        &self,
        state: Option<MediaPlayerState>,
        duration: Option<u32>,
        position: Position,
    ) -> bool {
        let Some(sent) = self.pair else {
            return false;
        };
        let Position { seconds, at } = position;
        if at == Some(sent.time) && seconds == sent.position {
            return true;
        }
        let same_state = state.is_none_or(|state| self.state == Some(state));
        let same_duration = duration.is_none_or(|duration| self.duration == Some(duration));
        if !same_state || !same_duration {
            return false;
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

    /// Forgets the sent pair, so that the next pair is sent. For a wake of a Remote and for a new
    /// connection: a Remote can show an old pair as the position of now, and the filter would
    /// leave out each pair with the start of the old one.
    pub const fn forget_pair(&mut self) {
        self.pair = None;
    }

    /// The update of a media player for the library. A position pair that gives the Remotes
    /// nothing new (see [`Self::same_position`]) is left out. A pair without a time gets the time
    /// of now: the start check needs a time, and the library adds a time only when the position or
    /// the state changed. A clear of the media forgets the pair and the length, as the Remotes
    /// then have none. `None` if nothing is left.
    pub fn apply(&mut self, change: PlayerChange) -> Option<MediaPlayerUpdate> {
        let PlayerChange {
            update,
            clear_media,
            state,
            duration,
            position,
        } = change;
        if clear_media {
            self.pair = None;
            self.duration = None;
        }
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
        if update.is_none()
            && !clear_media
            && state.is_none()
            && duration.is_none()
            && pair.is_none()
        {
            return None;
        }
        let mut update = update.unwrap_or_default();
        // First, so that the state, the length and the position below are kept.
        if clear_media {
            update = update.clear_media();
        }
        if let Some(state) = state {
            update = update.state(state);
        }
        if let Some(duration) = duration {
            update = update.duration(duration);
        }
        if let Some(Pair { position, time }) = pair {
            update = with_position(update, position, time);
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

    /// [`at`] as the library sends it: in UTC with milliseconds, cut off, not rounded.
    fn time_after(secs: f64) -> String {
        let time = Timestamp::from_millisecond(at(secs).as_millisecond()).expect("time");
        time.strftime("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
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

    /// A pair with a new state or length and the same start as the sent pair is sent, so that
    /// the Remote keeps counting from a fresh time, see [`PositionFilter::same_position`].
    #[test]
    fn a_state_change_with_the_same_start_still_sends_the_pair() {
        let first = || full(S::Playing, Some(300), 85, Some(0.0));
        for next in [
            || full(S::Paused, Some(300), 88, Some(3.0)),
            || full(S::Buffering, Some(300), 88, Some(3.0)),
            || full(S::Playing, Some(400), 88, Some(3.0)),
        ] {
            let mut filter = filter_after(first());
            assert!(sends_pair(&mut filter, next()), "{:?}", next());
            // The same pair with the new state and length again is not new.
            assert!(!sends_pair(&mut filter, next()), "{:?}", next());
        }
    }

    /// A pair with the position and the time of the sent pair is not sent, also with a new state
    /// or length. The new state and length are sent, and the filter keeps them: a later pair is
    /// checked against them.
    #[test]
    fn the_sent_pair_is_not_sent_again_with_a_new_state_or_length() {
        let first = || full(S::Playing, Some(300), 85, Some(0.0));
        for (next, attribute, value) in [
            (
                full(S::Paused, Some(300), 85, Some(0.0)),
                "state",
                json!("PAUSED"),
            ),
            (
                full(S::Playing, Some(400), 85, Some(0.0)),
                "media_duration",
                json!(400),
            ),
            (
                full(S::Paused, Some(400), 85, Some(0.0)),
                "media_duration",
                json!(400),
            ),
        ] {
            let mut filter = filter_after(first());
            let left = apply(&mut filter, next);
            assert!(!left.contains_key(MEDIA_POSITION), "{left:?}");
            assert!(!left.contains_key(POSITION_UPDATED_AT), "{left:?}");
            assert_eq!(Some(&value), left.get(attribute), "{left:?}");
        }
        // Paused now: the same position with a new time is not new, another position is.
        let mut filter = filter_after(first());
        assert!(!sends_pair(
            &mut filter,
            full(S::Paused, Some(300), 85, Some(0.0))
        ));
        assert!(!sends_pair(&mut filter, pair(85, Some(4.0))));
        assert!(sends_pair(&mut filter, pair(86, Some(4.0))));
    }

    /// A position without a time from which the Remote does not keep counting (a state that is not
    /// `PLAYING`, or `PLAYING` with a length of 0 or no length) goes out once. The same position
    /// again with the same state gets no new time. With a length, `PLAYING` gets a new time each
    /// time.
    #[test]
    fn a_position_the_remote_does_not_count_from_gets_no_new_time() {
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
        // `PLAYING` with a length of 0, as for live content: the Remote does not keep counting.
        assert!(sends_pair(&mut filter, zero(S::Playing)));
        assert!(!sends_pair(&mut filter, zero(S::Playing)));
        let no_length = || full(S::Playing, None, 0, None);
        let mut without_length = filter_after(state(S::Playing));
        assert!(sends_pair(&mut without_length, no_length()));
        assert!(!sends_pair(&mut without_length, no_length()));
        // `PLAYING` with a length: the Remote keeps counting, so the position gets the time of now.
        let with_length = || full(S::Playing, Some(300), 0, None);
        assert!(sends_pair(&mut filter, with_length()));
        assert!(sends_pair(&mut filter, with_length()));
    }

    /// A pair with a time from which the Remote does not keep counting is not sent with a new time
    /// for the same position.
    #[test]
    fn a_pair_the_remote_does_not_count_from_is_not_sent_with_a_new_time() {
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
        // Not `PLAYING`: the Remote does not keep counting, so a new position with the same start
        // is new.
        let mut paused = first();
        paused.apply(state(S::Paused));
        assert!(sends_pair(&mut paused, playing(S::Paused, 90, 5.0)));
    }

    /// After [`PositionFilter::forget_pair`], the next pair is sent, also with the same start.
    /// The pairs after it are filtered again. The state and the length are kept.
    #[test]
    fn a_forgotten_pair_sends_the_next_pair() {
        let playing = |position, secs| full(S::Playing, Some(300), position, Some(secs));
        let mut filter = filter_after(playing(85, 0.0));
        assert!(!sends_pair(&mut filter, pair(90, Some(5.0))));
        filter.forget_pair();
        let left = apply(&mut filter, pair(95, Some(10.0)));
        assert_eq!(json!(95), left[MEDIA_POSITION]);
        assert_eq!(json!(time_after(10.0)), left[POSITION_UPDATED_AT]);
        assert!(!sends_pair(&mut filter, pair(96, Some(11.0))));
        assert_eq!(
            (Some(S::Playing), Some(300)),
            (filter.state, filter.duration)
        );
        // Paused: the same position goes out once more.
        let mut paused = filter_after(full(S::Paused, Some(300), 40, None));
        assert!(!sends_pair(&mut paused, pair(40, None)));
        paused.forget_pair();
        assert!(sends_pair(&mut paused, pair(40, None)));
        assert!(!sends_pair(&mut paused, pair(40, None)));
    }

    /// A clear of the media sends `null` for the media attributes, with the state of the change
    /// kept. It forgets the pair and the length: the next pair is sent, also with the same start.
    #[test]
    fn a_media_clear_forgets_the_pair_and_the_length() {
        let playing = |position, secs| full(S::Playing, Some(300), position, Some(secs));
        let mut filter = filter_after(playing(85, 0.0));
        let clear = PlayerChange {
            update: Some(MediaPlayerUpdate::new().title("Song").volume(20)),
            clear_media: true,
            ..state(S::Off)
        };
        let left = apply(&mut filter, clear);
        assert_eq!(json!("OFF"), left["state"]);
        assert_eq!(json!(20), left["volume"]);
        for key in [
            "media_title",
            "media_duration",
            MEDIA_POSITION,
            POSITION_UPDATED_AT,
        ] {
            assert_eq!(Value::Null, left[key], "{key}");
        }
        assert_eq!(
            (None, Some(S::Off), None),
            (filter.pair, filter.state, filter.duration)
        );
        // The same start and length as before the clear go out.
        let left = apply(&mut filter, playing(90, 5.0));
        assert_eq!(json!(90), left[MEDIA_POSITION]);
        assert_eq!(json!(300), left["media_duration"]);
        assert!(!sends_pair(&mut filter, playing(91, 6.0)));
        // A clear alone is not empty.
        let clear = PlayerChange {
            clear_media: true,
            ..PlayerChange::default()
        };
        assert!(filter.apply(clear).is_some());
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
    /// (3 blocks, as the text grows while the library writes it) and the map node.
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
        assert!(allocs.blocks == 6 && allocs.bytes <= 763, "{allocs:?}");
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
}
