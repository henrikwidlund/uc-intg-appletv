// Copyright (c) 2027 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! The play of an Apple Music id on the Apple TV.
//!
//! [`plan`] reads the media id when the command is planned. A song plays from its id with no
//! request and no token. An album or a playlist needs the developer token, and in the library
//! also the Music User Token: its songs are read from Apple when the play runs. [`play`] runs in
//! the command lane: it checks for an MRP connection first, then reads the songs, then replaces
//! the queue of the Music app with the ratv call. The Music app plays in the background, so the
//! screen keeps its app.

use super::api::{ApiError, Failed};
use super::browse::{Learned, SessionStart};
use super::ids::{self, Kind, MediaId};
use crate::device::commands::CallError;
use crate::errors::ServiceError;
use crate::logging::RemoteText;
use ratv::mrp::{AppleMusicSongs, MAX_QUEUE_SONGS};
use ratv::{AppleTv, Protocol};

/// The most songs of a play: the most that ratv queues.
pub const MAX_SONGS: usize = MAX_QUEUE_SONGS;
/// The text of a play of an album or a playlist without a developer token.
const NEEDS_TOKEN: &str = "Apple Music needs a developer token";
/// The text of a play of a library item without a Music User Token.
const NEEDS_SIGN_IN: &str = "Apple Music needs a media user token";
/// The text of a play of an artist.
const ARTIST: &str = "An artist cannot be played";
/// The text of an album or a playlist without a song that can be played.
const NO_SONG: &str = "No song can be played";
/// The text of a song read that got no answer.
const UNREACHABLE: &str = "Apple Music could not be reached";
/// The handler status of a queue that the Apple TV refused for a user without Apple Music. Seen
/// on tvOS 27.3.1; Apple does not document it.
const NO_APPLE_MUSIC_STATUS: i32 = 104;
/// The text of [`NO_APPLE_MUSIC_STATUS`].
const NO_APPLE_MUSIC: &str = "The Apple TV did not play the songs. Does its user have Apple Music?";

/// The error for `media_id` that the driver cannot read, or that cannot be browsed or played.
pub fn unknown(media_id: &str) -> ServiceError {
    ServiceError::NotFound(format!("Unknown media_id: {}", RemoteText(media_id)))
}

/// The tokens that a play can use.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tokens {
    /// Apple Music is on: the driver has a developer token and a client.
    pub developer: bool,
    /// The Apple TV has a Music User Token.
    pub user: bool,
}

/// What a play does, from the media id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Play {
    /// One catalog song.
    Song(u64),
    /// The songs of the album or playlist `id` of `kind`, from the catalog song `start` when it
    /// is set.
    Songs {
        kind: Kind,
        id: String,
        start: Option<u64>,
    },
}

impl Play {
    /// The play reads its songs from Apple.
    pub const fn reads_songs(&self) -> bool {
        matches!(self, Self::Songs { .. })
    }
}

/// The play of the Apple Music id `media_id`, with `tokens`. Folders, the sign-in item and ids
/// that the driver cannot read give `Unknown media_id`, an artist cannot be played, and an album
/// or a playlist needs the tokens of [`Tokens`].
pub fn plan(media_id: &str, tokens: Tokens) -> Result<Play, ServiceError> {
    let parsed = MediaId::parse(media_id).ok_or_else(|| unknown(media_id))?;
    // A song id has only digits: it fails to parse only when it is too large for ratv.
    let song = match parsed.song() {
        Some(song) => Some(song.parse().map_err(|_| unknown(media_id))?),
        None => None,
    };
    let (kind, id) = match parsed {
        MediaId::Item {
            kind: Kind::Song, ..
        } => return song.map(Play::Song).ok_or_else(|| unknown(media_id)),
        MediaId::Item {
            kind: Kind::Artist, ..
        } => return Err(ServiceError::NotSupported(ARTIST.into())),
        MediaId::Item { kind, id } | MediaId::SongOf { kind, id, .. } => (kind, id),
        MediaId::Root | MediaId::Folder(_) | MediaId::SignIn => return Err(unknown(media_id)),
    };
    if !tokens.developer {
        return Err(ServiceError::ServiceUnavailable(NEEDS_TOKEN.into()));
    }
    if ids::is_library(id) && !tokens.user {
        return Err(ServiceError::ServiceUnavailable(NEEDS_SIGN_IN.into()));
    }
    Ok(Play::Songs {
        kind,
        id: id.to_owned(),
        start: song,
    })
}

/// The songs that a play gives to ratv.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Queue {
    /// Catalog song ids, in play order: at least one and at most [`MAX_SONGS`].
    pub songs: Vec<u64>,
    /// The catalog id of the album of all songs.
    pub album: Option<u64>,
    /// The index of the song to start with.
    pub start: usize,
}

impl Queue {
    /// The one song `song`.
    fn one(song: u64) -> Self {
        Self {
            songs: vec![song],
            album: None,
            start: 0,
        }
    }

    /// The queue of `songs`, the songs that were read of the album or playlist `id` of `kind`.
    /// Only a catalog album passes its id as the album id. The start is the first place of the
    /// song `start`; a start song that is not in `songs` plays alone. Without a start song and
    /// without songs, no song can be played.
    fn of(kind: Kind, id: &str, start: Option<u64>, songs: Vec<u64>) -> Result<Self, ServiceError> {
        let album = if kind == Kind::Album && !ids::is_library(id) {
            id.parse().ok()
        } else {
            None
        };
        let index = match start {
            None if songs.is_empty() => return Err(ServiceError::NotFound(NO_SONG.into())),
            None => 0,
            Some(song) => match songs.iter().position(|s| *s == song) {
                Some(index) => index,
                None => return Ok(Self::one(song)),
            },
        };
        Ok(Self {
            songs,
            album,
            start: index,
        })
    }
}

/// The error of a song read that failed. It names only the status, or that Apple could not be
/// reached; the debug line of the request names its kind.
fn read_error(failed: Failed) -> ServiceError {
    let text = match failed.error {
        ApiError::DeveloperToken => "Apple Music answered 401".to_owned(),
        ApiError::UserToken => "Apple Music answered 403".to_owned(),
        ApiError::NotFound => "Apple Music answered 404".to_owned(),
        ApiError::Status(code) => format!("Apple Music answered {code}"),
        ApiError::Timeout | ApiError::Unreachable => UNREACHABLE.to_owned(),
        ApiError::Unreadable => "The answer of Apple Music cannot be read".to_owned(),
        ApiError::TooLarge => "The answer of Apple Music is too large".to_owned(),
    };
    ServiceError::ServiceUnavailable(text)
}

/// What [`run`] needs of the Apple TV. Tests use a fake.
trait MusicTv {
    /// MRP is connected.
    fn has_mrp(&self) -> bool;
    async fn play_songs(&self, songs: &AppleMusicSongs<'_>) -> Result<(), ratv::Error>;
}

impl MusicTv for AppleTv {
    fn has_mrp(&self) -> bool {
        self.mrp().is_some_and(ratv::mrp::Client::is_connected)
    }

    async fn play_songs(&self, songs: &AppleMusicSongs<'_>) -> Result<(), ratv::Error> {
        self.play_apple_music_songs(songs).await
    }
}

/// Run `play` on `tv`, see [`run`].
pub async fn play(
    tv: &AppleTv,
    play: &Play,
    start: Option<SessionStart>,
) -> (Result<(), CallError>, Option<Learned>) {
    run(tv, play, start).await
}

/// Run `play` on `tv`. Without an MRP connection it fails with [`ratv::Error::NotConnected`]
/// before any request to Apple: nothing was sent, so the command can be sent once more. The
/// songs of an album or a playlist are read with a session of `start`. An error of the read is
/// a [`CallError::Music`], which is no command timeout of the Apple TV, and so is a queue that the
/// Apple TV refused for a user without Apple Music. Gives what the read learned about the Music
/// User Token.
#[allow(
    clippy::future_not_send,
    reason = "the device actor runs it as a local task, and the fake of the tests is not `Sync`"
)]
async fn run(
    tv: &impl MusicTv,
    play: &Play,
    start: Option<SessionStart>,
) -> (Result<(), CallError>, Option<Learned>) {
    if !tv.has_mrp() {
        let e = ratv::Error::NotConnected(Protocol::Mrp);
        return (Err(CallError::Tv(e)), None);
    }
    let (queue, learned) = match play {
        Play::Song(song) => (Queue::one(*song), None),
        Play::Songs {
            kind,
            id,
            start: song,
        } => {
            let Some(start) = start else {
                let e = ServiceError::ServiceUnavailable(NEEDS_TOKEN.into());
                return (Err(CallError::Music(e)), None);
            };
            let mut session = start.session();
            let read = session.songs(*kind, id, MAX_SONGS).await;
            let learned = Some(session.learned());
            match read
                .map_err(read_error)
                .and_then(|songs| Queue::of(*kind, id, *song, songs))
            {
                Ok(queue) => (queue, learned),
                Err(e) => return (Err(CallError::Music(e)), learned),
            }
        }
    };
    let mut songs = AppleMusicSongs::new(&queue.songs);
    songs.album = queue.album;
    songs.start = queue.start;
    (tv.play_songs(&songs).await.map_err(tv_error), learned)
}

/// The error of the ratv call. A handler status that the driver knows gets its own text.
fn tv_error(e: ratv::Error) -> CallError {
    match e {
        ratv::Error::CommandFailed {
            handler_status: NO_APPLE_MUSIC_STATUS,
            ..
        } => CallError::Music(ServiceError::NotSupported(NO_APPLE_MUSIC.into())),
        e => CallError::Tv(e),
    }
}

/// A fake of the ratv call for the tests of the play and of the command lane.
#[cfg(test)]
pub(crate) mod fake {
    use super::{MusicTv, Play, Queue};
    use crate::apple_music::browse::{Learned, SessionStart};
    use crate::device::commands::CallError;
    use ratv::mrp::AppleMusicSongs;
    use std::cell::{Cell, RefCell};
    use std::time::Duration;

    /// A fake Apple TV: it keeps what reaches ratv, waits `delay` and answers with `answer`.
    pub(crate) struct FakeTv {
        /// MRP is connected.
        pub mrp: Cell<bool>,
        /// MRP joins right after the first check that finds no MRP.
        pub joins: bool,
        pub answer: fn() -> Result<(), ratv::Error>,
        /// The time of the ratv call.
        pub delay: Duration,
        /// The queues that reached ratv.
        pub got: RefCell<Vec<Queue>>,
    }

    impl FakeTv {
        /// A fake with MRP that plays each queue at once.
        pub fn new() -> Self {
            Self {
                mrp: Cell::new(true),
                joins: false,
                answer: || Ok(()),
                delay: Duration::ZERO,
                got: RefCell::new(Vec::new()),
            }
        }

        /// The queues that reached ratv since the last call.
        pub fn got(&self) -> Vec<Queue> {
            self.got.take()
        }

        /// Run `play` on the fake, see [`super::run`].
        #[expect(clippy::future_not_send, reason = "the fake is not `Sync`")]
        pub async fn play(
            &self,
            play: &Play,
            start: Option<SessionStart>,
        ) -> (Result<(), CallError>, Option<Learned>) {
            super::run(self, play, start).await
        }
    }

    impl MusicTv for FakeTv {
        fn has_mrp(&self) -> bool {
            let mrp = self.mrp.get();
            if !mrp && self.joins {
                self.mrp.set(true);
            }
            mrp
        }

        fn play_songs(
            &self,
            songs: &AppleMusicSongs<'_>,
        ) -> impl Future<Output = Result<(), ratv::Error>> {
            self.got.borrow_mut().push(Queue {
                songs: songs.songs.to_vec(),
                album: songs.album,
                start: songs.start,
            });
            let (delay, answer) = (self.delay, self.answer);
            async move {
                // Fake delay: the time of the ratv call.
                tokio::time::sleep(delay).await;
                answer()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakeTv;
    use super::*;
    use crate::apple_music::api::{self, Auth, Storefront};
    use crate::apple_music::browse::{Catalog, TokenAnswer};
    use crate::apple_music::fake::{FakeApple, Reply};
    use crate::apple_music::token::{DeveloperToken, MusicUserToken};
    use serde_json::{Value, json};
    use std::cell::Cell;
    use std::time::Duration;
    use tokio::time::Instant;

    const ALL: Tokens = Tokens {
        developer: true,
        user: true,
    };

    fn start(fake: &FakeApple, user: bool) -> SessionStart {
        SessionStart {
            api: fake.api(),
            auth: Auth {
                developer: DeveloperToken::parse("dev-token").expect("token"),
                user: user.then(|| MusicUserToken::parse("user-token").expect("token")),
            },
            catalog: Catalog::Known(Storefront::DEFAULT),
            name: "Test".into(),
        }
    }

    /// A catalog song of a list answer.
    fn song(id: u64) -> Value {
        let id = id.to_string();
        json!({ "id": id, "type": "songs", "attributes": { "playParams": { "id": id } } })
    }

    /// A page of `songs` of a list answer, with a `next` when `more`.
    fn page(songs: impl IntoIterator<Item = Value>, more: bool) -> Reply {
        let data: Vec<Value> = songs.into_iter().collect();
        if more {
            Reply::Json(200, json!({ "data": data, "next": "/more" }))
        } else {
            Reply::Json(200, json!({ "data": data }))
        }
    }

    fn error(result: Result<(), CallError>) -> String {
        ServiceError::from(result.expect_err("an error")).to_string()
    }

    fn songs(kind: Kind, id: &str, start: Option<u64>) -> Play {
        Play::Songs {
            kind,
            id: id.into(),
            start,
        }
    }

    /// The plan of each kind of id.
    #[test]
    fn the_plan_of_each_id() {
        let cases = [
            ("am:song:1440857781", Ok(Play::Song(1_440_857_781))),
            ("am:album:1440857", Ok(songs(Kind::Album, "1440857", None))),
            (
                "am:album:1440857/12",
                Ok(songs(Kind::Album, "1440857", Some(12))),
            ),
            (
                "am:album:l.abc/12",
                Ok(songs(Kind::Album, "l.abc", Some(12))),
            ),
            (
                "am:playlist:pl.f4d1",
                Ok(songs(Kind::Playlist, "pl.f4d1", None)),
            ),
            (
                "am:playlist:p.x/7",
                Ok(songs(Kind::Playlist, "p.x", Some(7))),
            ),
            (
                "am:artist:136975",
                Err("Not supported: An artist cannot be played".to_owned()),
            ),
        ];
        for (id, expected) in cases {
            assert_eq!(expected, plan(id, ALL).map_err(|e| e.to_string()), "{id}");
        }
        assert!(!Play::Song(1).reads_songs());
        assert!(songs(Kind::Album, "1", None).reads_songs());
    }

    /// Folders, the sign-in item, broken ids and a song id that is too large for ratv cannot be
    /// played.
    #[test]
    fn ids_that_cannot_be_played() {
        for id in [
            "am:",
            "am:lib/albums",
            "am:top/songs",
            "am:signin",
            "am:album",
            "am:song:l.1",
            "am:song:99999999999999999999",
            "am:album:1/99999999999999999999",
        ] {
            assert_eq!(
                Err(format!("Not found: Unknown media_id: {id:?}")),
                plan(id, ALL).map_err(|e| e.to_string()),
                "{id}"
            );
        }
    }

    /// A song needs no token. An album or a playlist needs the developer token, and in the
    /// library also the Music User Token.
    #[test]
    fn the_tokens_of_a_play() {
        let none = Tokens::default();
        let developer = Tokens {
            developer: true,
            user: false,
        };
        assert_eq!(Ok(Play::Song(1)), plan("am:song:1", none));
        let needs_token = Err(ServiceError::ServiceUnavailable(NEEDS_TOKEN.into()));
        assert_eq!(needs_token, plan("am:album:1", none));
        assert_eq!(needs_token, plan("am:playlist:pl.1/2", none));
        assert_eq!(needs_token, plan("am:album:l.1", none));
        assert!(plan("am:album:1", developer).is_ok());
        let needs_sign_in = Err(ServiceError::ServiceUnavailable(NEEDS_SIGN_IN.into()));
        assert_eq!(needs_sign_in, plan("am:album:l.1", developer));
        assert_eq!(needs_sign_in, plan("am:playlist:p.1/2", developer));
        assert!(plan("am:playlist:p.1", ALL).is_ok());
    }

    /// The start song, the album id only for a catalog album, a start song that is not in the
    /// list, and no song.
    #[test]
    fn the_queue_of_the_songs() {
        let list = || vec![11, 12, 13, 12];
        let queue = |songs, album, start| Queue {
            songs,
            album,
            start,
        };
        assert_eq!(
            Ok(queue(list(), Some(5), 0)),
            Queue::of(Kind::Album, "5", None, list())
        );
        // A song twice starts at its first place.
        assert_eq!(
            Ok(queue(list(), Some(5), 1)),
            Queue::of(Kind::Album, "5", Some(12), list())
        );
        assert_eq!(
            Ok(queue(list(), None, 2)),
            Queue::of(Kind::Album, "l.5", Some(13), list())
        );
        assert_eq!(
            Ok(queue(list(), None, 0)),
            Queue::of(Kind::Playlist, "pl.5", None, list())
        );
        // A catalog album id that is no number is not passed.
        assert_eq!(
            Ok(queue(list(), None, 0)),
            Queue::of(Kind::Album, "a5", None, list())
        );
        assert_eq!(
            Ok(queue(vec![99], None, 0)),
            Queue::of(Kind::Album, "5", Some(99), list())
        );
        assert_eq!(
            Ok(queue(vec![99], None, 0)),
            Queue::of(Kind::Playlist, "pl.5", Some(99), Vec::new())
        );
        assert_eq!(
            Err(ServiceError::NotFound(NO_SONG.into())),
            Queue::of(Kind::Playlist, "pl.5", None, Vec::new())
        );
    }

    /// Without MRP: the text of the living rule, no request to Apple, and nothing reaches ratv.
    /// The error is one of which nothing was sent.
    #[tokio::test]
    async fn no_mrp_makes_no_request() {
        let fake = FakeApple::start(|_| page([song(1)], false)).await;
        let tv = FakeTv {
            mrp: Cell::new(false),
            ..FakeTv::new()
        };
        for play in [Play::Song(1), songs(Kind::Album, "5", None)] {
            let (result, learned) = run(&tv, &play, Some(start(&fake, false))).await;
            let e = result.expect_err("no MRP");
            assert!(e.missing() && !e.timed_out(), "{e:?}");
            assert!(e.not_sent(false));
            assert_eq!(
                "Service unavailable: MRP not connected",
                ServiceError::from(e).to_string()
            );
            assert_eq!(None, learned);
        }
        assert_eq!(Vec::<String>::new(), fake.paths());
        assert_eq!(Vec::<Queue>::new(), tv.got());
    }

    /// A play while MRP joins: the first try sends no request to Apple, and the try after the
    /// join reads the songs and plays them.
    #[tokio::test]
    async fn the_try_after_the_join_reads_the_songs() {
        let fake = FakeApple::start(|_| page([song(1), song(2)], false)).await;
        let joining = FakeTv {
            mrp: Cell::new(false),
            ..FakeTv::new()
        };
        let play = songs(Kind::Playlist, "pl.1", Some(2));
        let (result, _) = run(&joining, &play, Some(start(&fake, false))).await;
        assert!(result.expect_err("no MRP").missing());
        assert_eq!(Vec::<String>::new(), fake.paths());
        let joined = FakeTv::new();
        let (result, _) = run(&joined, &play, Some(start(&fake, false))).await;
        result.expect("played");
        assert_eq!(1, fake.paths().len());
        let queue = Queue {
            songs: vec![1, 2],
            album: None,
            start: 1,
        };
        assert_eq!(vec![queue], joined.got());
    }

    /// A song plays from its id with no request and no session.
    #[tokio::test]
    async fn a_song_plays_with_no_request() {
        let tv = FakeTv::new();
        let (result, learned) = run(&tv, &Play::Song(1_440_857_781), None).await;
        result.expect("played");
        assert_eq!(None, learned);
        assert_eq!(vec![Queue::one(1_440_857_781)], tv.got());
    }

    /// The songs of a catalog album in pages of 100, with its album id and the start song. A
    /// music video and a song without a catalog id are left out.
    #[tokio::test]
    async fn the_songs_of_an_album_in_pages() {
        let fake = FakeApple::start(|path| {
            if path.contains("offset=0") {
                let video = json!({ "id": "9", "type": "music-videos" });
                let uploaded = json!({ "id": "i.1", "type": "library-songs" });
                page((1..=98).map(song).chain([video, uploaded]), true)
            } else {
                page((101..=105).map(song), false)
            }
        })
        .await;
        let tv = FakeTv::new();
        let play = songs(Kind::Album, "5", Some(102));
        let (result, learned) = run(&tv, &play, Some(start(&fake, false))).await;
        result.expect("played");
        assert_eq!(Some(Learned::default()), learned);
        assert_eq!(
            vec![
                "/v1/catalog/us/albums/5/tracks?limit=100&offset=0".to_owned(),
                "/v1/catalog/us/albums/5/tracks?limit=100&offset=100".to_owned(),
            ],
            fake.paths()
        );
        let expected: Vec<u64> = (1..=98).chain(101..=105).collect();
        assert_eq!(
            vec![Queue {
                songs: expected,
                album: Some(5),
                start: 99,
            }],
            tv.got()
        );
    }

    /// A library playlist passes no album id and reads at most 500 songs in 5 requests. A
    /// start song after them plays alone.
    #[tokio::test]
    async fn at_most_500_songs() {
        let fake = FakeApple::start(|path| {
            let offset: u64 = path
                .rsplit_once("offset=")
                .and_then(|(_, o)| o.parse().ok())
                .expect("an offset");
            page((offset + 1..=offset + 100).map(song), true)
        })
        .await;
        let tv = FakeTv::new();
        let playlist = songs(Kind::Playlist, "p.1", None);
        let (result, _) = run(&tv, &playlist, Some(start(&fake, true))).await;
        result.expect("played");
        assert_eq!(5, fake.take().len());
        let got = tv.got();
        assert_eq!(MAX_SONGS, got[0].songs.len());
        assert_eq!((None, 0), (got[0].album, got[0].start));
        let later = songs(Kind::Playlist, "p.1", Some(600));
        let (result, _) = run(&tv, &later, Some(start(&fake, true))).await;
        result.expect("played");
        let paths = fake.paths();
        assert_eq!(5, paths.len());
        assert!(
            paths[0].starts_with("/v1/me/library/playlists/p.1/tracks?"),
            "{paths:?}"
        );
        assert_eq!(vec![Queue::one(600)], tv.got());
    }

    /// A 404 ends the list: on the first page no song can be played, on a later page the songs
    /// before it play.
    #[tokio::test]
    async fn a_404_ends_the_list() {
        let fake = FakeApple::start(|path| {
            if path.contains("/albums/1/") || path.contains("offset=100") {
                Reply::Status(404)
            } else {
                page((1..=100).map(song), true)
            }
        })
        .await;
        let tv = FakeTv::new();
        let first = songs(Kind::Album, "1", None);
        let (result, _) = run(&tv, &first, Some(start(&fake, false))).await;
        assert_eq!("Not found: No song can be played", error(result));
        let later = songs(Kind::Album, "2", None);
        let (result, _) = run(&tv, &later, Some(start(&fake, false))).await;
        result.expect("played");
        assert_eq!(100, tv.got()[0].songs.len());
    }

    /// A failed song request: nothing plays, and the error is no command timeout of the Apple
    /// TV. A 403 is kept for the actor.
    #[tokio::test]
    async fn a_failed_song_read() {
        let fake = FakeApple::start(|path| {
            if path.contains("/albums/1/") || path.contains("offset=100") {
                Reply::Status(401)
            } else if path.contains("/albums/2/") {
                Reply::Broken
            } else if path.contains("/albums/3/") {
                Reply::Status(500)
            } else if path.starts_with("/v1/me/") {
                Reply::Status(403)
            } else {
                page((1..=100).map(song), true)
            }
        })
        .await;
        let tv = FakeTv::new();
        for (id, text) in [
            ("1", "Service unavailable: Apple Music answered 401"),
            ("2", "Service unavailable: Apple Music could not be reached"),
            ("3", "Service unavailable: Apple Music answered 500"),
            ("4", "Service unavailable: Apple Music answered 401"),
        ] {
            let album = songs(Kind::Album, id, None);
            let (result, _) = run(&tv, &album, Some(start(&fake, false))).await;
            let e = result.expect_err("a failed read");
            assert!(!e.timed_out() && !e.missing(), "{e:?}");
            assert!(!e.not_sent(true));
            assert_eq!(text, ServiceError::from(e).to_string(), "{id}");
        }
        let library = songs(Kind::Album, "l.1", None);
        let (result, learned) = run(&tv, &library, Some(start(&fake, true))).await;
        assert_eq!(
            "Service unavailable: Apple Music answered 403",
            error(result)
        );
        assert_eq!(
            Some(TokenAnswer::Refused("library songs of an item")),
            learned.and_then(|l| l.token)
        );
        assert_eq!(Vec::<Queue>::new(), tv.got());
    }

    /// The read ends after 8 s: a first page that hangs gives no song.
    #[tokio::test(start_paused = true)]
    async fn the_read_ends_after_8_s() {
        let fake = FakeApple::start(|_| Reply::Hang).await;
        let tv = FakeTv::new();
        let paused = SessionStart {
            api: fake.paused_api(),
            ..start(&fake, false)
        };
        let begin = Instant::now();
        let hangs = songs(Kind::Album, "1", None);
        let (result, _) = run(&tv, &hangs, Some(paused)).await;
        let e = result.expect_err("no song");
        assert!(!e.timed_out(), "{e:?}");
        assert_eq!(
            "Service unavailable: Apple Music could not be reached",
            ServiceError::from(e).to_string()
        );
        let elapsed = begin.elapsed();
        assert!(
            elapsed >= api::DEADLINE && elapsed < api::DEADLINE + Duration::from_secs(1),
            "{elapsed:?}"
        );
        assert_eq!(Vec::<Queue>::new(), tv.got());
    }

    /// When the time ends after a page, the songs read so far are the answer. Real time: with
    /// paused time, the wait for the first answer moves the clock to the deadline.
    #[tokio::test]
    async fn the_songs_before_the_end_of_the_time() {
        let fake = FakeApple::start(|path| {
            if path.contains("offset=100") {
                Reply::Hang
            } else {
                page((1..=100).map(song), true)
            }
        })
        .await;
        let SessionStart {
            api,
            auth,
            catalog,
            name,
        } = start(&fake, false);
        // Own limit: a short deadline, so the test does not wait 8 s for the page that hangs.
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut session =
            crate::apple_music::browse::Session::new(api, auth, catalog, name, deadline);
        let songs = session.songs(Kind::Album, "2", MAX_SONGS).await;
        assert_eq!(Ok((1..=100).collect::<Vec<u64>>()), songs);
    }

    /// A queue that the Apple TV refuses gives the text of the living rule. ratv got the queue.
    #[tokio::test]
    async fn a_refused_queue() {
        let tv = FakeTv {
            answer: || {
                Err(ratv::Error::CommandFailed {
                    send_error: 0,
                    handler_status: 2,
                })
            },
            ..FakeTv::new()
        };
        let (result, _) = run(&tv, &Play::Song(1), None).await;
        let e = result.expect_err("refused");
        assert!(!e.timed_out() && !e.missing(), "{e:?}");
        let e = ServiceError::from(e);
        assert!(e.is_refusal());
        assert_eq!(
            "Not supported: The app did not run the command",
            e.to_string()
        );
        assert_eq!(vec![Queue::one(1)], tv.got());
    }

    /// A queue that the Apple TV refuses with handler status 104 gives its own text, is no
    /// command timeout, and is not sent again.
    #[tokio::test]
    async fn a_user_without_apple_music() {
        let tv = FakeTv {
            answer: || {
                Err(ratv::Error::CommandFailed {
                    send_error: 0,
                    handler_status: 104,
                })
            },
            ..FakeTv::new()
        };
        let (result, _) = run(&tv, &Play::Song(1), None).await;
        let e = result.expect_err("refused");
        assert!(!e.timed_out() && !e.missing(), "{e:?}");
        assert!(!e.not_sent(true));
        let e = ServiceError::from(e);
        assert!(e.is_refusal());
        assert_eq!(
            "Not supported: The Apple TV did not play the songs. Does its user have Apple Music?",
            e.to_string()
        );
        assert_eq!(vec![Queue::one(1)], tv.got());
    }

    /// A ratv timeout counts as a command timeout of the Apple TV.
    #[tokio::test]
    async fn a_ratv_timeout_counts() {
        let tv = FakeTv {
            answer: || Err(ratv::Error::Timeout),
            ..FakeTv::new()
        };
        let (result, _) = run(&tv, &Play::Song(1), None).await;
        assert!(result.expect_err("timeout").timed_out());
    }

    /// The errors of a play and the level of their log line: a refusal is `not run` at info,
    /// the others are `failed` at warn.
    #[test]
    fn the_errors_and_their_levels() {
        for e in [
            unknown("am:"),
            ServiceError::NotSupported(ARTIST.into()),
            ServiceError::NotFound(NO_SONG.into()),
        ] {
            assert!(e.is_refusal(), "{e}");
        }
        for e in [
            ServiceError::ServiceUnavailable(NEEDS_TOKEN.into()),
            ServiceError::ServiceUnavailable(NEEDS_SIGN_IN.into()),
            ServiceError::ServiceUnavailable(UNREACHABLE.into()),
        ] {
            assert!(!e.is_refusal() && !e.answers_ok(), "{e}");
        }
        for (error, text) in [
            (
                ApiError::Unreadable,
                "The answer of Apple Music cannot be read",
            ),
            (ApiError::TooLarge, "The answer of Apple Music is too large"),
            (ApiError::Unreachable, UNREACHABLE),
            (ApiError::Timeout, UNREACHABLE),
            (ApiError::NotFound, "Apple Music answered 404"),
        ] {
            let failed = Failed {
                what: "songs",
                error,
            };
            assert_eq!(
                ServiceError::ServiceUnavailable(text.into()),
                read_error(failed)
            );
        }
    }
}
