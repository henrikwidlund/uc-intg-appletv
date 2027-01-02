// Copyright (c) 2027 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Browse and search of Apple Music for the device: what Apple said about the Music User Token
//! of the Apple TV, and the tasks that ask Apple.
//!
//! A browse or a search that needs Apple runs as a task of the actor ([`Ctx::spawn`]), at most
//! [`MAX_TASKS`] at a time. Each task ends within [`api::DEADLINE`], so the count goes down by
//! itself. A browse that needs no request is answered at once.
//!
//! A play of an Apple Music id runs in the command lane, see [`play`]: the actor gives it the
//! tokens and the storefront, and keeps what its song read learned.

use super::{AppleTvActor, Ctx};
use crate::apple_music::api::{self, Api, Auth, Storefront};
use crate::apple_music::browse::{
    self, Catalog, Learned, Library, PageError, Query, Session, SessionStart, Target, TokenAnswer,
};
use crate::apple_music::ids::{self, Kind, MediaId};
use crate::apple_music::play::{self, unknown};
use crate::apple_music::token::DeveloperToken;
use crate::device::{Browse, Search, browse as own};
use crate::errors::ServiceError;
use log::warn;
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::time::Instant;
use ucr_integration::media::{BrowseResult, MediaItem, SearchResult};

/// How long a refused Music User Token stays marked, and how long the check of an accepted one
/// holds.
pub(super) const MARK: Duration = Duration::from_secs(600);
/// The most Apple Music browses and searches of a device at a time.
pub(super) const MAX_TASKS: usize = 4;
/// The text of a browse or search over [`MAX_TASKS`].
pub(super) const BUSY: &str = "Apple Music is busy";

/// What Apple said about the Music User Token of the Apple TV.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum UserCheck {
    /// Not asked since the start or since the token changed, or no answer of Apple since then.
    #[default]
    Unchecked,
    /// Accepted; the check holds until this time.
    Accepted(Instant),
    /// Refused (403); the mark holds until this time.
    Refused(Instant),
}

/// The mark that ends at `until` holds.
fn live(until: Instant) -> bool {
    Instant::now() < until
}

/// The Apple Music state of the device.
#[derive(Debug, Default)]
pub(super) struct MusicState {
    /// The browses and searches that wait for Apple.
    tasks: usize,
    user: UserCheck,
    /// The storefront of the account of the Music User Token.
    storefront: Option<Storefront>,
    /// Incremented when the Music User Token changes: what a task from before learned is not
    /// used.
    version: u64,
}

fn browse_result((media, total): (MediaItem, Option<u32>)) -> BrowseResult {
    let result = BrowseResult::new(media);
    match total {
        Some(total) => result.total(total),
        None => result,
    }
}

fn search_result((items, total): (Vec<MediaItem>, Option<u32>)) -> SearchResult {
    let result = SearchResult::new(items);
    match total {
        Some(total) => result.total(total),
        None => result,
    }
}

impl AppleTvActor {
    /// Apple Music is on: the driver has a client and a developer token. The token, for the
    /// requests.
    fn music_token(&self) -> Option<(Api, DeveloperToken)> {
        let api = self.ctx.apple_music.api.as_ref()?;
        let token = self.ctx.developer_token.borrow().clone()?;
        Some((api.clone(), token))
    }

    /// Apple Music is on, see [`Self::music_token`]: the top level of browse lists it.
    pub(super) fn music_on(&self) -> bool {
        self.ctx.apple_music.api.is_some() && self.ctx.developer_token.borrow().is_some()
    }

    /// Apple refused the Music User Token less than [`MARK`] ago.
    fn music_refused(&self) -> bool {
        matches!(self.music.user, UserCheck::Refused(until) if live(until))
    }

    /// The Music User Token changed: what Apple said about the old one is dropped.
    pub(super) const fn music_user_token_changed(&mut self) {
        self.music.user = UserCheck::Unchecked;
        self.music.storefront = None;
        self.music.version += 1;
    }

    /// A session for the requests of one browse or search.
    fn music_session(&self, api: Api, developer: DeveloperToken) -> Session {
        self.music_session_start(api, developer).session()
    }

    /// What a session needs, with the tokens and the storefront of the Apple TV.
    fn music_session_start(&self, api: Api, developer: DeveloperToken) -> SessionStart {
        let user = self.cfg.apple_music_user_token.clone();
        let catalog = self.music.storefront.map_or_else(
            || {
                let fallback = self.ctx.apple_music.languages.storefront();
                if user.is_some() && !self.music_refused() {
                    Catalog::Ask { fallback }
                } else {
                    Catalog::Known(fallback)
                }
            },
            Catalog::Known,
        );
        SessionStart {
            api,
            auth: Auth { developer, user },
            catalog,
            name: self.cfg.name.clone(),
        }
    }

    /// How the song read of a play starts its session. `None` while Apple Music is off, see
    /// [`Self::music_token`].
    pub(super) fn music_start(&self) -> Option<SessionStart> {
        let (api, developer) = self.music_token()?;
        Some(self.music_session_start(api, developer))
    }

    /// The tokens for the play of an Apple Music id.
    pub(super) fn play_tokens(&self) -> play::Tokens {
        play::Tokens {
            developer: self.music_on(),
            user: self.cfg.apple_music_user_token.is_some(),
        }
    }

    /// The version of the Music User Token, for [`Self::music_learned`].
    pub(super) const fn music_version(&self) -> u64 {
        self.music.version
    }

    /// Run `work` as a task and answer `reply` with its result, unless [`MAX_TASKS`] tasks run.
    fn music_run<T: 'static>(
        &mut self,
        ctx: &mut Ctx<Self>,
        reply: oneshot::Sender<Result<T, ServiceError>>,
        work: impl Future<Output = (Result<T, ServiceError>, Learned)> + 'static,
    ) {
        if self.music.tasks >= MAX_TASKS {
            let _ = reply.send(Err(ServiceError::ServiceUnavailable(BUSY.into())));
            return;
        }
        self.music.tasks += 1;
        let version = self.music.version;
        ctx.spawn(work, move |(result, learned), act: &mut Self, _| {
            act.music.tasks -= 1;
            act.music_learned(version, Some(learned));
            let _ = reply.send(result);
        });
    }

    /// Keep what a task or a play of the token version `version` learned about the Music User
    /// Token, if anything.
    pub(super) fn music_learned(&mut self, version: u64, learned: Option<Learned>) {
        let Some(learned) = learned.filter(|_| version == self.music.version) else {
            return;
        };
        if let Some(storefront) = learned.storefront {
            self.music.storefront = Some(storefront);
        }
        match learned.token {
            Some(TokenAnswer::Accepted) => {
                self.music.user = UserCheck::Accepted(Instant::now() + MARK);
            }
            Some(TokenAnswer::Refused(what)) => {
                if !self.music_refused() {
                    warn!(
                        "[{}] Apple Music did not accept the media user token: status 403 ({what})",
                        self.cfg.name
                    );
                }
                self.music.user = UserCheck::Refused(Instant::now() + MARK);
            }
            None => {}
        }
    }

    /// Browse an Apple Music id, see the `apple-music` spec.
    pub(super) fn music_browse(
        &mut self,
        msg: Browse,
        reply: oneshot::Sender<Result<BrowseResult, ServiceError>>,
        ctx: &mut Ctx<Self>,
    ) {
        let media_id = msg.media_id.unwrap_or_default();
        let paging = msg.paging;
        let Some((api, developer)) = self.music_token() else {
            let _ = reply.send(Err(unknown(&media_id)));
            return;
        };
        let signed_in = self.cfg.apple_music_user_token.is_some();
        let target = match MediaId::parse(&media_id) {
            Some(MediaId::Root) => {
                let library = match (signed_in, self.music.user) {
                    (false, _) => Ok(Library::None),
                    (true, UserCheck::Refused(until)) if live(until) => Ok(Library::SignIn),
                    (true, UserCheck::Accepted(until)) if live(until) => Ok(Library::Folders),
                    // No check yet, or the check ran long ago: what the directory lists when it
                    // fails.
                    (true, UserCheck::Refused(_)) => Err(Library::SignIn),
                    (true, UserCheck::Unchecked | UserCheck::Accepted(_)) => Err(Library::Folders),
                };
                match library {
                    Ok(library) => {
                        let (media, total) = browse::root(library, paging);
                        let _ = reply.send(Ok(BrowseResult::new(media).total(total)));
                    }
                    Err(before) => {
                        let mut session = self.music_session(api, developer);
                        let work = async move {
                            let result = session
                                .checked_root(before, paging)
                                .await
                                .map(|(media, total)| BrowseResult::new(media).total(total))
                                .map_err(|f| ServiceError::ServiceUnavailable(f.to_string()));
                            (result, session.learned())
                        };
                        self.music_run(ctx, reply, work);
                    }
                }
                return;
            }
            Some(MediaId::Folder(folder)) => (Target::Folder(folder), folder.is_library()),
            Some(MediaId::Item {
                kind: kind @ (Kind::Album | Kind::Playlist | Kind::Artist),
                id,
            }) => (
                Target::Item {
                    kind,
                    id: id.to_owned(),
                },
                ids::is_library(id),
            ),
            // A song, a song of a container and the sign-in item cannot be browsed.
            Some(MediaId::Item { .. } | MediaId::SongOf { .. } | MediaId::SignIn) | None => {
                let _ = reply.send(Err(unknown(&media_id)));
                return;
            }
        };
        let (target, library) = target;
        if library && !signed_in {
            let _ = reply.send(Err(unknown(&media_id)));
            return;
        }
        if library && self.music_refused() {
            let (media, total) = browse::signed_out(&media_id, paging);
            let _ = reply.send(Ok(BrowseResult::new(media).total(total)));
            return;
        }
        let mut session = self.music_session(api, developer);
        let work = async move {
            let result = match session.page(&target, paging).await {
                Ok(page) => Ok(browse_result(page)),
                Err(PageError::NotFound) => Err(unknown(&media_id)),
                Err(PageError::Failed(f)) => Err(ServiceError::ServiceUnavailable(f.to_string())),
            };
            (result, session.learned())
        };
        self.music_run(ctx, reply, work);
    }

    /// Search Apple Music, see the `apple-music` spec. Without Apple Music, search is not
    /// supported (501).
    pub(super) fn music_search(
        &mut self,
        msg: Search,
        reply: oneshot::Sender<Result<SearchResult, ServiceError>>,
        ctx: &mut Ctx<Self>,
    ) {
        let Some((api, developer)) = self.music_token() else {
            let text = "media search without an Apple Music developer token";
            let _ = reply.send(Err(ServiceError::NotSupported(text.into())));
            return;
        };
        let folder = match msg.media_id.as_deref() {
            None => None,
            Some(id) if own::is_folder(id) => None,
            Some(id) => match MediaId::parse(id) {
                Some(MediaId::Root) => None,
                Some(MediaId::Folder(folder)) => Some(folder),
                _ => {
                    let _ = reply.send(Err(unknown(id)));
                    return;
                }
            },
        };
        let Some(text) = api::search_text(&msg.query) else {
            let _ = reply.send(Ok(search_result(api::no_search_results(msg.paging))));
            return;
        };
        let signed_in = self.cfg.apple_music_user_token.is_some();
        let library = signed_in && api::searches_library(&msg.media_classes, folder);
        if library && self.music_refused() {
            let _ = reply.send(Ok(search_result(browse::signed_out_search(msg.paging))));
            return;
        }
        let query = Query {
            text: text.to_owned(),
            kinds: api::search_kinds(&msg.media_classes, folder),
            library,
            paging: msg.paging,
        };
        let mut session = self.music_session(api, developer);
        let work = async move {
            let result = session
                .search(&query)
                .await
                .map(search_result)
                .map_err(|f| ServiceError::ServiceUnavailable(f.to_string()));
            (result, session.learned())
        };
        self.music_run(ctx, reply, work);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apple_music::fake::{FakeApple, Gate, Reply};
    use crate::apple_music::token::MusicUserToken;
    use crate::apple_music::{AppleMusic, Languages};
    use crate::device::DeviceAddr;
    use crate::device::actor::tests::{Run, new_actor_with};
    use crate::device::local;
    use crate::entities::media_player::MediaFeatures;
    use crate::test_support::{keep_logs, take_logs};
    use serde_json::json;
    use std::cell::Cell;
    use std::rc::Rc;
    use tokio::sync::{mpsc, watch};
    use ucr_integration::media::Paging;

    /// An actor of a device with Apple Music on, or off without `token`, and the fake API.
    struct Music {
        actor: DeviceAddr,
        fake: FakeApple,
        _events: mpsc::UnboundedReceiver<crate::device::DeviceEvent>,
        _token: watch::Sender<Option<DeveloperToken>>,
    }

    /// The account storefront `ch`, as Apple answers it.
    fn account_ch() -> Reply {
        Reply::Json(
            200,
            json!({ "data": [{ "id": "ch", "type": "storefronts" }] }),
        )
    }

    fn empty_search() -> Reply {
        Reply::Json(200, json!({ "results": {} }))
    }

    /// An empty list, as a library list and as a chart.
    fn empty_list() -> Reply {
        Reply::Json(200, json!({ "data": [], "results": {} }))
    }

    /// A started actor named `name` with the developer token `token`, the Music User Token
    /// `user` and the Remote language `language`. The fake API answers with `answer`.
    async fn music(
        name: &str,
        token: bool,
        user: Option<&str>,
        language: Option<&'static str>,
        answer: impl Fn(&str) -> Reply + Send + Sync + 'static,
    ) -> Music {
        let fake = FakeApple::start(answer).await;
        let music = AppleMusic {
            api: Some(fake.api()),
            languages: Languages::Fixed(language),
        };
        let developer = token.then(|| DeveloperToken::parse("dev-token").expect("token"));
        let (token_tx, tokens) = watch::channel(developer);
        let (link, events) = mpsc::unbounded_channel();
        let features = Rc::new(Cell::new(MediaFeatures::ALL));
        let mut actor = new_actor_with(name, link, features, false, tokens, music);
        actor.cfg.apple_music_user_token = user.map(|u| MusicUserToken::parse(u).expect("token"));
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::task::spawn_local(actor.into_task(rx));
        Music {
            actor: DeviceAddr::new(tx),
            fake,
            _events: events,
            _token: token_tx,
        }
    }

    impl Music {
        async fn browse(
            &self,
            media_id: Option<&str>,
            paging: Paging,
        ) -> Result<BrowseResult, ServiceError> {
            let browse = Browse {
                media_id: media_id.map(Into::into),
                paging,
            };
            self.actor.send(browse).await.expect("an answer")
        }

        async fn search(
            &self,
            query: &str,
            media_id: Option<&str>,
            classes: &[&str],
        ) -> Result<SearchResult, ServiceError> {
            let search = Search {
                query: query.into(),
                media_id: media_id.map(Into::into),
                media_classes: classes.iter().map(|c| (*c).to_owned()).collect(),
                paging: Paging::default(),
            };
            self.actor.send(search).await.expect("an answer")
        }

        /// The top level of browse as the actor makes it with `apple_music`.
        async fn own_root(&self, apple_music: bool) -> Result<BrowseResult, ServiceError> {
            let root = Run(move |act: &mut AppleTvActor| {
                own::browse(&act.s, None, Paging::default(), apple_music)
            });
            self.actor.send(root).await.expect("send")
        }

        async fn set_user(&self, user: UserCheck) {
            let set = Run(move |act: &mut AppleTvActor| act.music.user = user);
            self.actor.send(set).await.expect("send");
        }

        async fn user(&self) -> UserCheck {
            let get = Run(|act: &mut AppleTvActor| act.music.user);
            self.actor.send(get).await.expect("send")
        }
    }

    /// The `Apple Music` directory with `library`, as the Remote gets it.
    #[expect(
        clippy::unnecessary_wraps,
        reason = "compared with the answer of the actor, which is a Result"
    )]
    fn root_page(library: Library) -> Result<BrowseResult, ServiceError> {
        let (media, total) = browse::root(library, Paging::default());
        Ok(BrowseResult::new(media).total(total))
    }

    /// An error text of `result`.
    fn error<T: std::fmt::Debug>(result: Result<T, ServiceError>) -> String {
        result.expect_err("an error").to_string()
    }

    /// Without a developer token: no `Apple Music` directory, `am:` ids are not known, search is
    /// not supported, and no request goes to Apple.
    #[tokio::test]
    async fn without_a_developer_token() {
        local(async {
            let m = music("am-no-token", false, Some("user"), None, |_| empty_list()).await;
            let root = m.browse(None, Paging::default()).await;
            assert_eq!(m.own_root(false).await, root);
            assert_ne!(m.own_root(true).await, root);
            let answer = m.browse(Some("am:"), Paging::default()).await;
            assert_eq!(r#"Not found: Unknown media_id: "am:""#, error(answer));
            let answer = m.browse(Some("am:top/albums"), Paging::default()).await;
            assert!(error(answer).contains("Unknown media_id"));
            let answer = m.search("abbey road", None, &[]).await;
            assert!(
                matches!(answer, Err(ServiceError::NotSupported(_))),
                "{answer:?}"
            );
            assert_eq!(Vec::<String>::new(), m.fake.paths());
        })
        .await;
    }

    /// With a developer token and without a sign-in: the top level has `Apple Music` and the
    /// directory the charts, with no request. Library ids, songs, the sign-in item and broken ids
    /// are not known.
    #[tokio::test]
    async fn the_directory_without_a_sign_in() {
        local(async {
            let m = music("am-no-sign-in", true, None, None, |_| empty_list()).await;
            assert_eq!(
                m.own_root(true).await,
                m.browse(None, Paging::default()).await
            );
            let root = m.browse(Some("am:"), Paging::default()).await;
            assert_eq!(root_page(Library::None), root);
            for id in [
                "am:lib/albums",
                "am:album:l.1",
                "am:playlist:p.1",
                "am:song:1440857781",
                "am:album:1/2",
                "am:signin",
                "am:album",
                "am:lib/x",
                "am:album:../me",
            ] {
                let answer = m.browse(Some(id), Paging::default()).await;
                assert_eq!(
                    format!("Not found: Unknown media_id: {id:?}"),
                    error(answer),
                    "{id}"
                );
            }
            assert_eq!(Vec::<String>::new(), m.fake.paths());
        })
        .await;
    }

    /// Without a sign-in, the catalog uses the country of the Remote language, else `us`.
    #[tokio::test]
    async fn the_storefront_of_the_remote_language() {
        local(async {
            for (language, path) in [
                (
                    Some("de_CH"),
                    "/v1/catalog/ch/charts?types=albums&limit=10&offset=0",
                ),
                (
                    Some("en"),
                    "/v1/catalog/us/charts?types=albums&limit=10&offset=0",
                ),
                (None, "/v1/catalog/us/charts?types=albums&limit=10&offset=0"),
            ] {
                let name = format!("am-language-{language:?}");
                let m = music(&name, true, None, language, |_| empty_list()).await;
                let answer = m.browse(Some("am:top/albums"), Paging::default()).await;
                assert!(answer.is_ok(), "{answer:?}");
                assert_eq!(vec![path.to_owned()], m.fake.paths());
            }
        })
        .await;
    }

    /// After a sign-in: the directory checks the token once in 10 minutes, and the catalog uses
    /// the storefront of the account.
    #[tokio::test]
    async fn the_directory_after_a_sign_in() {
        local(async {
            let m = music("am-signed-in", true, Some("user"), Some("de_DE"), |path| {
                if path == "/v1/me/storefront" {
                    account_ch()
                } else {
                    empty_list()
                }
            })
            .await;
            let root = m.browse(Some("am:"), Paging::default()).await;
            assert_eq!(root_page(Library::Folders), root);
            assert_eq!(vec!["/v1/me/storefront".to_owned()], m.fake.paths());
            assert_eq!(root, m.browse(Some("am:"), Paging::default()).await);
            m.browse(Some("am:top/songs"), Paging::default())
                .await
                .expect("a page");
            assert_eq!(
                vec!["/v1/catalog/ch/charts?types=songs&limit=10&offset=0".to_owned()],
                m.fake.paths()
            );
            // The check is old: it runs again.
            m.set_user(UserCheck::Accepted(Instant::now())).await;
            assert_eq!(root, m.browse(Some("am:"), Paging::default()).await);
            assert_eq!(vec!["/v1/me/storefront".to_owned()], m.fake.paths());
        })
        .await;
    }

    /// A catalog browse after a sign-in asks for the storefront of the account first, once.
    #[tokio::test]
    async fn the_first_catalog_browse_after_a_sign_in() {
        local(async {
            let m = music("am-account", true, Some("user"), Some("de_DE"), |path| {
                if path == "/v1/me/storefront" {
                    account_ch()
                } else {
                    empty_list()
                }
            })
            .await;
            for _ in 0..2 {
                m.browse(Some("am:top/songs"), Paging::default())
                    .await
                    .expect("a page");
            }
            let chart = "/v1/catalog/ch/charts?types=songs&limit=10&offset=0".to_owned();
            assert_eq!(
                vec!["/v1/me/storefront".to_owned(), chart.clone(), chart],
                m.fake.paths()
            );
            assert!(matches!(m.user().await, UserCheck::Accepted(_)));
        })
        .await;
    }

    /// A refused sign-in: the directory has the sign-in item, the library answers it without a
    /// request for 10 minutes, and the catalog still works with the Remote language. Each mark
    /// logs one warning with the kind of request and the status.
    #[tokio::test]
    async fn a_refused_sign_in() {
        local(async {
            keep_logs();
            let m = music("am-refused", true, Some("user"), Some("de_AT"), |path| {
                if path.starts_with("/v1/me/") {
                    Reply::Status(403)
                } else {
                    empty_search()
                }
            })
            .await;
            let root = m.browse(Some("am:"), Paging::default()).await;
            assert_eq!(root_page(Library::SignIn), root);
            assert_eq!(vec!["/v1/me/storefront".to_owned()], m.fake.paths());
            assert_eq!(root, m.browse(Some("am:"), Paging::default()).await);
            let (media, total) = browse::signed_out("am:lib/albums", Paging::default());
            assert_eq!(
                Ok(BrowseResult::new(media).total(total)),
                m.browse(Some("am:lib/albums"), Paging::default()).await
            );
            let expected = search_result(browse::signed_out_search(Paging::default()));
            assert_eq!(
                Ok(expected),
                m.search("ab", Some("am:lib/songs"), &[]).await
            );
            assert_eq!(Vec::<String>::new(), m.fake.paths());
            m.search("ab", None, &["album"]).await.expect("a result");
            assert_eq!(
                vec!["/v1/catalog/at/search?term=ab&types=albums&limit=10&offset=0".to_owned()],
                m.fake.paths()
            );
            // The mark ends after 10 minutes.
            m.set_user(UserCheck::Refused(Instant::now())).await;
            m.browse(Some("am:lib/albums"), Paging::default())
                .await
                .expect("a page");
            assert_eq!(
                vec!["/v1/me/library/albums?limit=10&offset=0".to_owned()],
                m.fake.paths()
            );
            let warnings: Vec<_> = take_logs()
                .into_iter()
                .filter(|(level, line)| *level == log::Level::Warn && line.contains("Apple Music"))
                .map(|(_, line)| line)
                .collect();
            assert_eq!(
                vec![
                    "[Living Room] Apple Music did not accept the media user token: status 403 (account \
                     storefront)",
                    "[Living Room] Apple Music did not accept the media user token: status 403 (library \
                     albums)",
                ],
                warnings
            );
        })
        .await;
    }

    /// A 403 in a library folder marks the token: the directory then has the sign-in item with
    /// no request.
    #[tokio::test]
    async fn a_refused_library_request_marks_the_token() {
        local(async {
            let m = music("am-library-403", true, Some("user"), None, |_| {
                Reply::Status(403)
            })
            .await;
            let (media, total) = browse::signed_out("am:lib/songs", Paging::default());
            assert_eq!(
                Ok(BrowseResult::new(media).total(total)),
                m.browse(Some("am:lib/songs"), Paging::default()).await
            );
            m.fake.take();
            let root = m.browse(Some("am:"), Paging::default()).await;
            assert_eq!(root_page(Library::SignIn), root);
            assert_eq!(Vec::<String>::new(), m.fake.paths());
        })
        .await;
    }

    /// A check that fails on the network keeps the folders: a token not checked since the start
    /// counts as accepted. The mark is not set.
    #[tokio::test]
    async fn a_network_error_in_the_check_keeps_the_folders() {
        local(async {
            let m = music("am-check-broken", true, Some("user"), None, |_| {
                Reply::Broken
            })
            .await;
            let root = m.browse(Some("am:"), Paging::default()).await;
            assert_eq!(root_page(Library::Folders), root);
            assert_eq!(UserCheck::Unchecked, m.user().await);
        })
        .await;
    }

    /// A new Music User Token drops what Apple said about the old one and does not reconnect the
    /// connected device. A sign-out removes the library folders and the refused mark, and the
    /// catalog then uses the Remote language.
    #[tokio::test]
    async fn a_new_user_token_does_not_reconnect() {
        local(async {
            let m = music("am-new-token", true, Some("user"), Some("de_DE"), |path| {
                if path.starts_with("/v1/catalog/") {
                    empty_list()
                } else {
                    account_ch()
                }
            })
            .await;
            // Own limit: a mark that holds.
            m.set_user(UserCheck::Refused(Instant::now() + MARK)).await;
            // The device looks connected: a configuration that needs a reconnect closes it.
            let connected = Run(|act: &mut AppleTvActor| {
                act.want = true;
                act.set_status(crate::device::DeviceStatus::Connected);
            });
            m.actor.send(connected).await.expect("send");
            let counts = |act: &mut AppleTvActor| {
                (
                    act.connects,
                    act.status,
                    act.disconnect_count(),
                    act.close_count(),
                )
            };
            let before = Run(move |act: &mut AppleTvActor| (counts(act), act.cfg.clone()));
            let (counts_before, cfg) = m.actor.send(before).await.expect("send");
            let signed_in = crate::config_store::DeviceConfig {
                apple_music_user_token: Some(MusicUserToken::parse("new").expect("token")),
                ..cfg.clone()
            };
            m.actor
                .send(crate::device::DeviceMsg::UpdateConfig(signed_in))
                .await
                .expect("send");
            assert_eq!(UserCheck::Unchecked, m.user().await);
            let after = Run(counts);
            assert_eq!(counts_before, m.actor.send(after).await.expect("send"));
            assert_eq!(
                root_page(Library::Folders),
                m.browse(Some("am:"), Paging::default()).await
            );
            // Own limit: a mark that holds.
            m.set_user(UserCheck::Refused(Instant::now() + MARK)).await;
            let signed_out = crate::config_store::DeviceConfig {
                apple_music_user_token: None,
                ..cfg
            };
            m.actor
                .send(crate::device::DeviceMsg::UpdateConfig(signed_out))
                .await
                .expect("send");
            let learned = Run(|act: &mut AppleTvActor| (act.music.user, act.music.storefront));
            assert_eq!(
                (UserCheck::Unchecked, None),
                m.actor.send(learned).await.expect("send")
            );
            assert_eq!(
                root_page(Library::None),
                m.browse(Some("am:"), Paging::default()).await
            );
            m.fake.take();
            m.browse(Some("am:top/songs"), Paging::default())
                .await
                .expect("a page");
            assert_eq!(
                vec!["/v1/catalog/de/charts?types=songs&limit=10&offset=0".to_owned()],
                m.fake.paths()
            );
        })
        .await;
    }

    /// A 403 for the old Music User Token that comes after a new token does not mark the new
    /// token. The fake holds the 403 until the actor has the new token.
    #[tokio::test]
    async fn a_late_refusal_does_not_mark_a_new_user_token() {
        local(async {
            let gate = Gate::new();
            let held = gate.clone();
            let m = music("am-late-403", true, Some("user"), None, move |_| {
                Reply::Gated(held.clone(), Box::new(Reply::Status(403)))
            })
            .await;
            let waiting = m.actor.send(Browse {
                media_id: Some("am:lib/songs".into()),
                paging: Paging::default(),
            });
            let cfg = Run(|act: &mut AppleTvActor| act.cfg.clone());
            let cfg = m.actor.send(cfg).await.expect("send");
            let signed_in = crate::config_store::DeviceConfig {
                apple_music_user_token: Some(MusicUserToken::parse("new").expect("token")),
                ..cfg
            };
            m.actor
                .send(crate::device::DeviceMsg::UpdateConfig(signed_in))
                .await
                .expect("send");
            gate.open();
            let (media, total) = browse::signed_out("am:lib/songs", Paging::default());
            assert_eq!(
                Ok(BrowseResult::new(media).total(total)),
                waiting.await.expect("an answer")
            );
            assert_eq!(UserCheck::Unchecked, m.user().await);
        })
        .await;
    }

    /// A 401 gives 503 with the text of the developer token, to a browse and to a search; an
    /// item that Apple does not know gives 404.
    #[tokio::test]
    async fn errors_of_apple() {
        local(async {
            let m = music("am-errors", true, None, None, |path| {
                if path.contains("charts") || path.contains("/search") {
                    Reply::Status(401)
                } else {
                    Reply::Status(404)
                }
            })
            .await;
            let answer = m.browse(Some("am:top/albums"), Paging::default()).await;
            assert_eq!(
                "Service unavailable: Apple Music did not accept the developer token (charts)",
                error(answer)
            );
            let answer = m.search("abbey road", None, &[]).await;
            assert_eq!(
                "Service unavailable: Apple Music did not accept the developer token (search)",
                error(answer)
            );
            let answer = m.browse(Some("am:album:1"), Paging::default()).await;
            assert_eq!(
                r#"Not found: Unknown media_id: "am:album:1""#,
                error(answer)
            );
        })
        .await;
    }

    /// At most 4 Apple Music browses and searches at a time: one more is busy. The count goes
    /// down when they end. The fake holds the answers of the 4 until the checks of the busy
    /// state are done.
    #[tokio::test]
    async fn apple_music_is_busy() {
        local(async {
            let gate = Gate::new();
            let held = gate.clone();
            let m = music("am-busy", true, None, None, move |_| {
                Reply::Gated(held.clone(), Box::new(empty_list()))
            })
            .await;
            let waiting: Vec<_> = (0..MAX_TASKS)
                .map(|_| {
                    m.actor.send(Browse {
                        media_id: Some("am:top/albums".into()),
                        paging: Paging::default(),
                    })
                })
                .collect();
            let answer = m.browse(Some("am:top/songs"), Paging::default()).await;
            assert_eq!("Service unavailable: Apple Music is busy", error(answer));
            let answer = m.search("abbey road", None, &[]).await;
            assert_eq!("Service unavailable: Apple Music is busy", error(answer));
            // A browse without a request is not counted.
            assert_eq!(
                root_page(Library::None),
                m.browse(Some("am:"), Paging::default()).await
            );
            gate.open();
            for answer in futures::future::join_all(waiting).await {
                answer.expect("an answer").expect("a page");
            }
            m.browse(Some("am:top/songs"), Paging::default())
                .await
                .expect("a page");
        })
        .await;
    }

    /// The paths of the searches of `cases`, each a query, a media id and classes.
    async fn search_paths(m: &Music, cases: &[(&str, Option<&str>, &[&str])]) -> Vec<String> {
        for (query, media_id, classes) in cases {
            let answer = m.search(query, *media_id, classes).await;
            assert!(
                answer.is_ok(),
                "{query} {media_id:?} {classes:?}: {answer:?}"
            );
        }
        m.fake.paths()
    }

    /// Catalog searches: the kinds of the classes, else of the folder, else all four; from the
    /// top level, the apps, Up Next and `am:`. A library search without a sign-in searches the
    /// catalog.
    #[tokio::test]
    async fn catalog_searches() {
        local(async {
            let m = music("am-search-catalog", true, None, None, |_| empty_search()).await;
            let all = "/v1/catalog/us/search?term=ab&types=albums,playlists,artists,songs&limit=2\
                       &offset=0";
            let cases: &[(&str, Option<&str>, &[&str])] = &[
                ("abbey road", None, &["album"]),
                ("ab", None, &["track", "album"]),
                ("ab", Some("am:top/playlists"), &[]),
                ("ab", Some("am:lib/songs"), &[]),
                ("ab", None, &["directory"]),
                ("ab", Some("root"), &[]),
                ("ab", Some("apps"), &[]),
                ("ab", Some("up_next"), &[]),
                ("ab", Some("am:"), &[]),
                ("ab", Some("am:lib/played"), &[]),
            ];
            assert_eq!(
                vec![
                    "/v1/catalog/us/search?term=abbey%20road&types=albums&limit=10&offset=0",
                    "/v1/catalog/us/search?term=ab&types=albums,songs&limit=5&offset=0",
                    "/v1/catalog/us/search?term=ab&types=playlists&limit=10&offset=0",
                    "/v1/catalog/us/search?term=ab&types=songs&limit=10&offset=0",
                    all,
                    all,
                    all,
                    all,
                    all,
                    all,
                ],
                search_paths(&m, cases).await
            );
        })
        .await;
    }

    /// Library searches after a sign-in: from a library folder, or with `directory`. A 403 gives
    /// the sign-in item and marks the token.
    #[tokio::test]
    async fn library_searches() {
        local(async {
            let m = music("am-search-library", true, Some("user"), None, |path| {
                if path.contains("term=refused") {
                    Reply::Status(403)
                } else {
                    empty_search()
                }
            })
            .await;
            let cases: &[(&str, Option<&str>, &[&str])] = &[
                ("ab", Some("am:lib/songs"), &[]),
                ("ab", None, &["directory", "album"]),
            ];
            assert_eq!(
                vec![
                    "/v1/me/library/search?term=ab&types=library-songs&limit=10&offset=0",
                    "/v1/me/library/search?term=ab&types=library-albums&limit=10&offset=0",
                ],
                search_paths(&m, cases).await
            );
            let answer = m.search("refused", Some("am:lib/albums"), &[]).await;
            let expected = search_result(browse::signed_out_search(Paging::default()));
            assert_eq!(Ok(expected), answer);
            assert!(matches!(m.user().await, UserCheck::Refused(_)));
        })
        .await;
    }

    /// A short query gives no items and no request, and an item or another id cannot be
    /// searched.
    #[tokio::test]
    async fn searches_without_a_request() {
        local(async {
            let m = music("am-search-short", true, None, None, |_| empty_search()).await;
            let answer = m.search(" a ", None, &[]).await;
            assert_eq!(Ok(SearchResult::new([]).total(0)), answer);
            for id in ["am:album:1", "am:signin", "movies"] {
                let answer = m.search("abbey road", Some(id), &[]).await;
                assert_eq!(
                    format!("Not found: Unknown media_id: {id:?}"),
                    error(answer),
                    "{id}"
                );
            }
            assert_eq!(Vec::<String>::new(), m.fake.paths());
        })
        .await;
    }
}
