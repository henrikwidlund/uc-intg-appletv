// Copyright (c) 2027 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! The Apple Music REST API: the HTTPS client, the requests and the answers.
//!
//! The request builders and the answer parsers are pure functions, so the tests need no network.
//! A request names its kind for log lines (`charts`, `library albums`, ...): a log line never has
//! the URL, because the query has the search text of the user.
//!
//! The answers are read with small types that have only the fields that the driver uses. An
//! answer that does not match them is [`ApiError::Unreadable`].
//!
//! [`Api::get`] sends a request: only `GET`, with the developer token, and with the Music User
//! Token only on the paths that need it. Both header values are marked sensitive.

use super::ids::{self, Folder, Kind, LibraryFolder, MediaId, TopFolder};
use super::token::{DeveloperToken, MusicUserToken};
use reqwest::header::{ACCEPT, AUTHORIZATION, HeaderName, HeaderValue, ORIGIN};
use serde::Deserialize;
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, MutexGuard, Notify};
use tokio::time::Instant;
use ucr_integration::media::{MediaItem, Paging};

/// The address of the Apple Music API.
pub const BASE_URL: &str = "https://api.music.apple.com";
/// The address of the Apple Music web player.
pub const WEB_PLAYER_URL: &str = "https://music.apple.com";
/// The address of the API that the web player uses, for its developer token.
const WEB_PLAYER_API_URL: &str = "https://amp-api.music.apple.com";
/// Time limit for a connect to Apple.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// Time limit for one request, from the start to the end of the answer.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);
/// Time limit for all requests of one browse or search. It is below the 10 s that the library
/// gives a browse, so the Remote gets the answer of the driver.
pub const DEADLINE: Duration = Duration::from_secs(8);
/// The most bytes of the body of an answer.
pub const MAX_BODY: usize = 2 * 1024 * 1024;
/// The most requests that fill one browse page.
pub const MAX_REQUESTS: usize = 10;
/// The header of the Music User Token.
const USER_TOKEN: &str = "music-user-token";
/// The header of the Music User Token at the API of the web player.
const WEB_PLAYER_USER_TOKEN: &str = "media-user-token";
/// The answer that a request accepts.
const JSON: &str = "application/json";
/// The width and height of the images of the items, in pixels.
const ARTWORK_SIZE: &str = "480";
/// The most characters of a text of an item. The library cuts longer texts with a warning.
const MAX_TEXT: usize = 255;
/// The title of an item without a name: the library drops an item with an empty title.
const NO_TITLE: &str = "---";
/// The paths that need the Music User Token.
const USER_PATH: &str = "/v1/me/";
/// Page size of the library lists and of the songs of an album or a playlist.
const LIST_PAGE: usize = 100;
/// Page size of the charts, the search, the recently added items and the albums of an artist.
const SMALL_PAGE: usize = 25;
/// Page size of the recently played items.
const PLAYED_PAGE: usize = 10;
/// The fewest characters of a search text.
const MIN_QUERY_CHARS: usize = 2;

/// Why the HTTPS client could not be built.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("TLS: {0}")]
    Tls(#[from] rustls::Error),
    #[error("{0}")]
    Build(#[from] reqwest::Error),
}

/// The HTTPS client for the Apple Music API. It trusts the root certificates of Mozilla that are
/// built into the binary, and no certificate files of the system, so it works without them. It
/// uses the `ring` provider of rustls, follows no redirect, and has the time limits
/// [`CONNECT_TIMEOUT`] and [`REQUEST_TIMEOUT`]. Build it once: a clone shares the connections.
pub fn client() -> Result<reqwest::Client, ClientError> {
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let provider = Arc::new(super::crypto_provider());
    let mut tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    // reqwest sets no protocols for a TLS config that it gets. It is built without HTTP/2.
    tls.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(REQUEST_TIMEOUT)
        .build()?)
}

/// The HTTPS client and the address of the Apple Music API. A clone shares the client.
#[derive(Debug, Clone)]
pub struct Api {
    client: reqwest::Client,
    /// [`BASE_URL`], or the address of a test server.
    base: Arc<str>,
    /// [`WEB_PLAYER_API_URL`], or the address of a test server.
    player_base: Arc<str>,
    /// [`WEB_PLAYER_URL`], or the address of a test server.
    web_player: Arc<str>,
    /// Apple refused the developer token of the web player.
    refused: Arc<Notify>,
    /// Held while the stored developer token changes.
    writes: Arc<Mutex<()>>,
}

/// The tokens of the requests of one browse or search.
#[derive(Debug, Clone)]
pub struct Auth {
    pub developer: DeveloperToken,
    /// Sent only on the paths that need it, see [`Request::needs_user_token`].
    pub user: Option<MusicUserToken>,
}

/// A request that failed: the kind of the request and why. The text has no URL and no token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{error} ({what})")]
pub struct Failed {
    /// The kind of the request, see [`Request::what`].
    pub what: &'static str,
    pub error: ApiError,
}

/// The sensitive header value `prefix` and `token`. `None` for a value that cannot be a header,
/// which the character check of the tokens does not let through.
fn secret_header(prefix: &str, token: &str) -> Option<HeaderValue> {
    let mut value = HeaderValue::try_from(format!("{prefix}{token}")).ok()?;
    value.set_sensitive(true);
    Some(value)
}

/// What a failed send or read of the body means. The error of reqwest is not logged: its text
/// can have the URL, which has the search text.
fn transport(e: &reqwest::Error) -> ApiError {
    if e.is_timeout() {
        ApiError::Timeout
    } else {
        ApiError::Unreachable
    }
}

impl Api {
    /// The API at `base`, without a `/` at the end, with `client`. A test server at `base` is
    /// also the web player and its API.
    pub fn new(client: reqwest::Client, base: &str) -> Self {
        let (player_base, web_player) = if base == BASE_URL {
            (WEB_PLAYER_API_URL, WEB_PLAYER_URL)
        } else {
            (base, base)
        };
        Self {
            client,
            base: base.into(),
            player_base: player_base.into(),
            web_player: web_player.into(),
            refused: Arc::default(),
            writes: Arc::default(),
        }
    }

    /// The HTTPS client.
    pub(super) const fn client(&self) -> &reqwest::Client {
        &self.client
    }

    /// The address of the web player, without a `/` at the end.
    pub(super) fn web_player(&self) -> &str {
        &self.web_player
    }

    /// Apple refused the developer token of the web player: [`Self::refused`] ends.
    pub(super) fn token_refused(&self) {
        self.refused.notify_one();
    }

    /// Waits until Apple refuses the developer token of the web player.
    pub(super) async fn refused(&self) {
        self.refused.notified().await;
    }

    /// Hold it while the stored developer token changes.
    pub async fn lock_token(&self) -> MutexGuard<'_, ()> {
        self.writes.lock().await
    }

    /// Send `request` with the tokens of `auth`, and read the body of the answer, before
    /// `deadline` and within [`REQUEST_TIMEOUT`]. `None`: an empty page, see [`status`]. A body
    /// over [`MAX_BODY`] is [`ApiError::TooLarge`].
    pub async fn get(
        &self,
        request: &Request,
        auth: &Auth,
        deadline: Instant,
    ) -> Result<Option<Vec<u8>>, Failed> {
        let failed = |error| Failed {
            what: request.what,
            error,
        };
        let web_player = auth.developer.web_player_end().is_some();
        let (base, user_token) = if web_player {
            (&self.player_base, WEB_PLAYER_USER_TOKEN)
        } else {
            (&self.base, USER_TOKEN)
        };
        let mut url = String::with_capacity(base.len() + request.path.len());
        url.push_str(base);
        url.push_str(&request.path);
        let developer = secret_header("Bearer ", auth.developer.expose())
            .ok_or_else(|| failed(ApiError::DeveloperToken))?;
        let mut builder = self
            .client
            .get(url)
            .header(ACCEPT, HeaderValue::from_static(JSON))
            .header(AUTHORIZATION, developer);
        if web_player {
            builder = builder.header(ORIGIN, HeaderValue::from_static(WEB_PLAYER_URL));
        }
        if request.needs_user_token()
            && let Some(user) = &auth.user
        {
            let user =
                secret_header("", user.expose()).ok_or_else(|| failed(ApiError::UserToken))?;
            builder = builder.header(HeaderName::from_static(user_token), user);
        }
        let mut response = match tokio::time::timeout_at(deadline, builder.send()).await {
            Err(_) => return Err(failed(ApiError::Timeout)),
            Ok(Err(e)) => return Err(failed(transport(&e))),
            Ok(Ok(response)) => response,
        };
        let answer = status(response.status().as_u16(), request);
        if web_player && answer == Err(ApiError::DeveloperToken) {
            self.token_refused();
        }
        match answer.map_err(failed)? {
            Answer::Empty => return Ok(None),
            Answer::Body => {}
        }
        let length = response.content_length().unwrap_or(0);
        if length > MAX_BODY as u64 {
            return Err(failed(ApiError::TooLarge));
        }
        let mut body = Vec::with_capacity(length as usize);
        loop {
            match tokio::time::timeout_at(deadline, response.chunk()).await {
                Err(_) => return Err(failed(ApiError::Timeout)),
                Ok(Err(e)) => return Err(failed(transport(&e))),
                Ok(Ok(None)) => return Ok(Some(body)),
                Ok(Ok(Some(chunk))) => {
                    if body.len() + chunk.len() > MAX_BODY {
                        return Err(failed(ApiError::TooLarge));
                    }
                    body.extend_from_slice(&chunk);
                }
            }
        }
    }
}

/// The storefront of the catalog: the country, as 2 lowercase ASCII letters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Storefront([u8; 2]);

impl Storefront {
    /// The storefront of the United States, for a value that cannot be used.
    pub const DEFAULT: Self = Self(*b"us");

    /// The storefront of `text` in lowercase, if it is 2 ASCII letters, else [`Self::DEFAULT`].
    pub const fn parse(text: &str) -> Self {
        match text.as_bytes() {
            &[a, b] if a.is_ascii_alphabetic() && b.is_ascii_alphabetic() => {
                Self([a.to_ascii_lowercase(), b.to_ascii_lowercase()])
            }
            _ => Self::DEFAULT,
        }
    }

    /// The storefront of the country part of a language of the Remote, for example `ch` for
    /// `de_CH`. [`Self::DEFAULT`] for a language without a country.
    pub fn of_language(language: &str) -> Self {
        match language.rsplit_once(['_', '-']) {
            Some((_, country)) => Self::parse(country),
            None => Self::DEFAULT,
        }
    }

    /// The storefront as text.
    pub fn as_str(&self) -> &str {
        // Only ASCII letters are stored.
        std::str::from_utf8(&self.0).unwrap_or("us")
    }
}

/// How a request reads a 404 answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    /// A list or a search: 404 is an empty page.
    List,
    /// One item: 404 is [`ApiError::NotFound`].
    Item,
}

/// A request to the Apple Music API. `Debug` leaves out the path, which has the search text.
#[derive(Clone, PartialEq, Eq)]
pub struct Request {
    /// The kind of request, for log lines.
    pub what: &'static str,
    /// The path and the query, to add to [`BASE_URL`]. It has the search text: never log it.
    pub path: String,
    pub shape: Shape,
}

impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Request")
            .field("what", &self.what)
            .field("shape", &self.shape)
            .finish_non_exhaustive()
    }
}

impl Request {
    /// The request needs the Music User Token. Only these requests send it, so a refused token
    /// does not break the catalog.
    pub fn needs_user_token(&self) -> bool {
        self.path.starts_with(USER_PATH)
    }
}

/// Why a request to Apple gave no answer that can be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ApiError {
    /// 401 on any path.
    #[error("Apple Music did not accept the developer token")]
    DeveloperToken,
    /// 403 on a path that needs the Music User Token.
    #[error("Apple Music did not accept the media user token")]
    UserToken,
    /// 404 on an item.
    #[error("Apple Music does not know the item")]
    NotFound,
    /// Another status.
    #[error("Apple Music answered {0}")]
    Status(u16),
    /// The answer does not have the shape that the driver reads.
    #[error("the answer of Apple Music cannot be read")]
    Unreadable,
    /// The body of the answer is larger than [`MAX_BODY`].
    #[error("the answer of Apple Music is too large")]
    TooLarge,
    /// No answer before the time limit.
    #[error("Apple Music did not answer in time")]
    Timeout,
    /// The request or the answer failed on the network.
    #[error("Apple Music could not be reached")]
    Unreachable,
}

/// What a status means for a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// Read the body.
    Body,
    /// An empty page: the list has no items from the offset on.
    Empty,
}

/// What the status `code` of the answer to `request` means. A 3xx is another status: the client
/// follows no redirect.
pub fn status(code: u16, request: &Request) -> Result<Answer, ApiError> {
    match code {
        200..=299 => Ok(Answer::Body),
        401 => Err(ApiError::DeveloperToken),
        403 if request.needs_user_token() => Err(ApiError::UserToken),
        404 => match request.shape {
            Shape::List => Ok(Answer::Empty),
            Shape::Item => Err(ApiError::NotFound),
        },
        _ => Err(ApiError::Status(code)),
    }
}

/// `text` for a query value: each byte other than ASCII letters, digits, `-`, `.`, `_` and `~`
/// is written as `%XX`.
fn push_query_text(out: &mut String, text: &str) {
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
}

/// The request that checks a developer token: the storefront `storefront`.
pub fn storefront_check(storefront: Storefront) -> Request {
    Request {
        what: "storefront",
        path: format!("/v1/storefronts/{}", storefront.as_str()),
        shape: Shape::Item,
    }
}

/// The request for the storefront of the account of the Music User Token. It also checks the
/// token.
pub fn account_storefront() -> Request {
    Request {
        what: "account storefront",
        path: "/v1/me/storefront".to_owned(),
        shape: Shape::Item,
    }
}

/// The path of the item `id` of `kind`: in the library for a library id, else in the catalog
/// of `storefront`. `id` passes [`ids::is_id_part`].
fn item_path(storefront: Storefront, kind: Kind, id: &str) -> String {
    if ids::is_library(id) {
        format!("/v1/me/library/{}/{id}", kind.resource())
    } else {
        format!(
            "/v1/catalog/{}/{}/{id}",
            storefront.as_str(),
            kind.resource()
        )
    }
}

/// The request for the item `id` of `kind`, see [`item_path`].
pub fn item(storefront: Storefront, kind: Kind, id: &str) -> Request {
    let library = ids::is_library(id);
    Request {
        what: match (library, kind) {
            (true, Kind::Song) => "library song",
            (true, Kind::Album) => "library album",
            (true, Kind::Artist) => "library artist",
            (true, Kind::Playlist) => "library playlist",
            (false, Kind::Song) => "song",
            (false, Kind::Album) => "album",
            (false, Kind::Artist) => "artist",
            (false, Kind::Playlist) => "playlist",
        },
        path: item_path(storefront, kind, id),
        shape: Shape::Item,
    }
}

/// A list that a browse page or a play reads in pages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum List<'a> {
    /// A chart of the catalog.
    Chart(TopFolder),
    /// A folder of the library.
    Library(LibraryFolder),
    /// The songs of an album or a playlist, or the albums of an artist. `kind` is never a song:
    /// Apple has no list of a song.
    Children { kind: Kind, id: &'a str },
}

impl List<'_> {
    /// The list is in the library: its requests need the Music User Token.
    pub fn needs_user_token(self) -> bool {
        match self {
            Self::Chart(_) => false,
            Self::Library(_) => true,
            Self::Children { id, .. } => ids::is_library(id),
        }
    }

    /// The most items of one request.
    pub const fn page_size(self) -> usize {
        match self {
            Self::Chart(_)
            | Self::Library(LibraryFolder::Added)
            | Self::Children {
                kind: Kind::Artist, ..
            } => SMALL_PAGE,
            Self::Library(LibraryFolder::Played) => PLAYED_PAGE,
            Self::Library(_) | Self::Children { .. } => LIST_PAGE,
        }
    }

    /// The request for `limit` items from `offset` on. `limit` is at most
    /// [`Self::page_size`].
    pub fn request(self, storefront: Storefront, offset: usize, limit: usize) -> Request {
        let (what, mut path) = match self {
            Self::Chart(folder) => (
                "charts",
                format!(
                    "/v1/catalog/{}/charts?types={}&",
                    storefront.as_str(),
                    folder.kind().resource()
                ),
            ),
            Self::Library(folder) => {
                let (what, path) = match folder {
                    LibraryFolder::Playlists => ("library playlists", "library/playlists"),
                    LibraryFolder::Albums => ("library albums", "library/albums"),
                    LibraryFolder::Artists => ("library artists", "library/artists"),
                    LibraryFolder::Songs => ("library songs", "library/songs"),
                    LibraryFolder::Added => ("recently added", "library/recently-added"),
                    LibraryFolder::Played => ("recently played", "recent/played"),
                };
                (what, format!("{USER_PATH}{path}?"))
            }
            Self::Children { kind, id } => {
                let (what, children) = match (kind, ids::is_library(id)) {
                    (Kind::Artist, false) => ("artist albums", "albums"),
                    (Kind::Artist, true) => ("library artist albums", "albums"),
                    (_, false) => ("songs", "tracks"),
                    (_, true) => ("library songs of an item", "tracks"),
                };
                (
                    what,
                    format!("{}/{children}?", item_path(storefront, kind, id)),
                )
            }
        };
        let _ = write!(path, "limit={limit}&offset={offset}");
        Request {
            what,
            path,
            shape: Shape::List,
        }
    }
}

/// A resource of an answer: an item of the catalog or the library.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Resource {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    attributes: Option<Attributes>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Attributes {
    name: Option<String>,
    artist_name: Option<String>,
    curator_name: Option<String>,
    album_name: Option<String>,
    duration_in_millis: Option<u64>,
    artwork: Option<ArtworkUrl>,
    play_params: Option<PlayParams>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
struct ArtworkUrl {
    url: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlayParams {
    id: Option<String>,
    catalog_id: Option<String>,
}

/// One page of a list answer.
#[derive(Debug, Default, Deserialize)]
struct ListBody {
    #[serde(default)]
    data: Vec<Resource>,
    next: Option<String>,
    meta: Option<Meta>,
}

#[derive(Debug, Deserialize)]
struct Meta {
    total: Option<u32>,
}

/// The answer of the charts: one list for the asked kind.
#[derive(Debug, Deserialize)]
struct ChartsBody {
    results: ChartResults,
}

#[derive(Debug, Deserialize)]
struct ChartResults {
    #[serde(default)]
    songs: Vec<ListBody>,
    #[serde(default)]
    albums: Vec<ListBody>,
    #[serde(default)]
    playlists: Vec<ListBody>,
}

/// The answer of one item, and of the storefront of the account.
#[derive(Debug, Deserialize)]
struct DataBody {
    data: Vec<Resource>,
}

/// The answer of a search: one group for each kind that has results.
#[derive(Debug, Default, Deserialize)]
struct SearchBody {
    #[serde(default)]
    results: SearchResults,
}

#[derive(Debug, Default, Deserialize)]
struct SearchResults {
    songs: Option<ListBody>,
    albums: Option<ListBody>,
    artists: Option<ListBody>,
    playlists: Option<ListBody>,
    #[serde(rename = "library-songs")]
    library_songs: Option<ListBody>,
    #[serde(rename = "library-albums")]
    library_albums: Option<ListBody>,
    #[serde(rename = "library-artists")]
    library_artists: Option<ListBody>,
    #[serde(rename = "library-playlists")]
    library_playlists: Option<ListBody>,
}

impl SearchResults {
    /// The group of `kind`: of the library or of the catalog.
    const fn take(&mut self, kind: Kind, library: bool) -> Option<ListBody> {
        match (kind, library) {
            (Kind::Song, false) => self.songs.take(),
            (Kind::Album, false) => self.albums.take(),
            (Kind::Artist, false) => self.artists.take(),
            (Kind::Playlist, false) => self.playlists.take(),
            (Kind::Song, true) => self.library_songs.take(),
            (Kind::Album, true) => self.library_albums.take(),
            (Kind::Artist, true) => self.library_artists.take(),
            (Kind::Playlist, true) => self.library_playlists.take(),
        }
    }
}

/// One page of a list, as Apple gave it.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Page {
    pub resources: Vec<Resource>,
    /// Apple has more items after this page.
    pub more: bool,
    /// The number of all items, when Apple gives it.
    pub total: Option<u32>,
}

impl From<ListBody> for Page {
    fn from(body: ListBody) -> Self {
        Self {
            resources: body.data,
            more: body.next.is_some(),
            total: body.meta.and_then(|m| m.total),
        }
    }
}

/// The page of the answer `body` to a request of `list`.
pub fn page(list: List<'_>, body: &[u8]) -> Result<Page, ApiError> {
    let body = match list {
        List::Chart(folder) => {
            let ChartResults {
                songs,
                albums,
                playlists,
            } = serde_json::from_slice::<ChartsBody>(body)
                .map_err(|_| ApiError::Unreadable)?
                .results;
            let charts = match folder {
                TopFolder::Songs => songs,
                TopFolder::Albums => albums,
                TopFolder::Playlists => playlists,
            };
            // No chart of the kind: an empty page.
            charts.into_iter().next().unwrap_or_default()
        }
        List::Library(_) | List::Children { .. } => {
            serde_json::from_slice::<ListBody>(body).map_err(|_| ApiError::Unreadable)?
        }
    };
    Ok(body.into())
}

/// The first resource of the answer `body` to [`item`]. An answer without it is
/// [`ApiError::Unreadable`].
pub fn item_resource(body: &[u8]) -> Result<Resource, ApiError> {
    let body: DataBody = serde_json::from_slice(body).map_err(|_| ApiError::Unreadable)?;
    body.data.into_iter().next().ok_or(ApiError::Unreadable)
}

/// The storefront of the answer `body` to [`account_storefront`], see [`Storefront::parse`].
pub fn storefront(body: &[u8]) -> Result<Storefront, ApiError> {
    item_resource(body).map(|r| Storefront::parse(&r.id))
}

/// Fills a browse page from a [`List`]: requests in order, each of at most
/// [`List::page_size`] items, until the limit of the page, the end of the list, or
/// [`MAX_REQUESTS`] requests.
#[derive(Debug)]
pub struct Fill {
    /// The offset of the page in the list.
    start: usize,
    limit: usize,
    size: usize,
    resources: Vec<Resource>,
    requests: usize,
    total: Option<u32>,
    ended: bool,
}

impl Fill {
    /// A fill of the page `paging` of `list`.
    pub fn new(list: List<'_>, paging: Paging) -> Self {
        let limit = paging.limit as usize;
        Self {
            start: paging.offset(),
            limit,
            size: list.page_size(),
            resources: Vec::with_capacity(limit.min(LIST_PAGE)),
            requests: 0,
            total: None,
            ended: false,
        }
    }

    /// The offset and the limit of the next request. `None` when the page is full, the list
    /// has ended, or [`MAX_REQUESTS`] requests were made.
    pub fn next(&self) -> Option<(usize, usize)> {
        let left = self.limit.saturating_sub(self.resources.len());
        (!self.ended && left > 0 && self.requests < MAX_REQUESTS).then(|| {
            (
                self.start.saturating_add(self.resources.len()),
                left.min(self.size),
            )
        })
    }

    /// Add the answer to the request of [`Self::next`]. A page without items, or without more
    /// items after it, ends the list.
    pub fn add(&mut self, page: Page) {
        self.requests += 1;
        let Page {
            resources,
            more,
            total,
        } = page;
        // The offset in the list after this answer.
        let end = self
            .start
            .saturating_add(self.resources.len())
            .saturating_add(resources.len());
        let left = self.limit.saturating_sub(self.resources.len());
        let empty = resources.is_empty();
        self.resources.extend(resources.into_iter().take(left));
        if total.is_some() {
            self.total = total;
        }
        if !more || empty {
            self.end(end);
        }
    }

    /// Add the answer to the request of [`Self::next`] when it was a 404: the list has ended.
    pub fn add_empty(&mut self) {
        self.requests += 1;
        self.end(self.start.saturating_add(self.resources.len()));
    }

    /// The list has ended at the offset `end`. Without a total from Apple, `end` is the total.
    fn end(&mut self, end: usize) {
        self.ended = true;
        if self.total.is_none() {
            self.total = Some(u32::try_from(end).unwrap_or(u32::MAX));
        }
    }

    /// The resources of the page and the total, when it is known.
    pub fn finish(self) -> (Vec<Resource>, Option<u32>) {
        (self.resources, self.total)
    }
}

/// `text` cut to [`MAX_TEXT`] characters, at a character border.
fn cut(text: &str) -> &str {
    match text.char_indices().nth(MAX_TEXT) {
        Some((at, _)) => &text[..at],
        None => text,
    }
}

/// A text of Apple that is set and not empty.
fn given(text: Option<&String>) -> Option<&str> {
    text.map(String::as_str).filter(|t| !t.is_empty())
}

/// The catalog id of a song: `playParams.catalogId`, else `playParams.id` of a catalog song.
/// Only digits count. `None` for another kind and for a song without `playParams`, for example
/// a song that the user uploaded.
pub fn catalog_id(resource: &Resource) -> Option<&str> {
    if Kind::of_resource(&resource.kind) != Some(Kind::Song) {
        return None;
    }
    let params = resource.attributes.as_ref()?.play_params.as_ref()?;
    let id = match params.catalog_id.as_deref() {
        Some(id) => Some(id),
        None if resource.kind == Kind::Song.resource() => params.id.as_deref(),
        None => None,
    };
    id.filter(|id| ids::is_catalog_song(id))
}

/// The image URL of the artwork in `url`, with the size 480 by 480 pixels.
fn artwork(url: &str) -> String {
    url.replace("{w}", ARTWORK_SIZE)
        .replace("{h}", ARTWORK_SIZE)
        .replace("{c}", "bb")
        .replace("{f}", "jpg")
}

/// The item of `resource`. `parent`: the album or playlist that lists it, for the id of a song.
/// `None` for another kind than songs, albums, artists and playlists, for a song without a
/// catalog id, for a song whose parent is not an album or a playlist, and for an id that the
/// driver cannot make a media id of.
pub fn media_item(resource: &Resource, parent: Option<(Kind, &str)>) -> Option<MediaItem> {
    let kind = Kind::of_resource(&resource.kind)?;
    let id = match (kind, parent) {
        (Kind::Song, Some((kind @ (Kind::Album | Kind::Playlist), id))) => MediaId::SongOf {
            kind,
            id,
            song: catalog_id(resource)?,
        },
        (Kind::Song, Some(_)) => return None,
        (Kind::Song, None) => MediaId::Item {
            kind,
            id: catalog_id(resource)?,
        },
        _ if ids::is_id_part(&resource.id) => MediaId::Item {
            kind,
            id: &resource.id,
        },
        _ => return None,
    }
    .to_string();
    if id.len() > ids::MAX_CHARS {
        return None;
    }
    Some(describe(kind, id, resource.attributes.as_ref()))
}

/// The item that a browse of the item `media_id` of `kind` shows, with the texts of `resource`,
/// the answer of Apple to [`item`].
pub fn browsed_item(resource: &Resource, kind: Kind, media_id: String) -> MediaItem {
    describe(kind, media_id, resource.attributes.as_ref())
}

/// The item `id` of `kind` with the texts, the image, the flags and the duration of
/// `attributes`.
fn describe(kind: Kind, id: String, attributes: Option<&Attributes>) -> MediaItem {
    let none = Attributes::default();
    let a = attributes.unwrap_or(&none);
    let title = given(a.name.as_ref()).map_or(NO_TITLE, cut);
    let mut item = MediaItem::new(id, title)
        .media_class(kind.media_class())
        .media_type(kind.media_class());
    let artist = given(a.artist_name.as_ref());
    let curator = if kind == Kind::Playlist {
        given(a.curator_name.as_ref())
    } else {
        None
    };
    if let Some(subtitle) = artist.or(curator) {
        item = item.subtitle(cut(subtitle));
    }
    if let Some(artist) = artist {
        item = item.artist(cut(artist));
    }
    if let Some(album) = given(a.album_name.as_ref()) {
        item = item.album(cut(album));
    }
    if let Some(url) = given(a.artwork.as_ref().and_then(|w| w.url.as_ref())) {
        item = item.thumbnail(artwork(url));
    }
    match kind {
        Kind::Song => {
            item = item.playable();
            if let Some(ms) = a.duration_in_millis {
                item = item.duration(u32::try_from(ms / 1000).unwrap_or(u32::MAX));
            }
        }
        Kind::Album | Kind::Playlist => item = item.browsable().playable(),
        Kind::Artist => item = item.browsable(),
    }
    item
}

impl Resource {
    /// The image URL of the artwork, as Apple gives it.
    fn artwork_url(&self) -> Option<&str> {
        let artwork = self.attributes.as_ref()?.artwork.as_ref()?;
        given(artwork.url.as_ref())
    }

    /// The artwork of `other`, when this resource has none.
    pub fn take_artwork(&mut self, other: &Self) {
        if self.artwork_url().is_none()
            && let Some(url) = other.artwork_url()
        {
            self.set_artwork(url.to_owned());
        }
    }

    /// Use the image `url`, from [`catalog_artwork`], [`first_artwork`] or [`found_artwork`].
    pub fn set_artwork(&mut self, url: String) {
        self.attributes.get_or_insert_default().artwork = Some(ArtworkUrl { url: Some(url) });
    }

    /// The kind and the id of an album, a playlist or an artist of the library that has no
    /// artwork. Apple gives library artists never one, and playlists of the user often none.
    pub fn without_artwork(&self) -> Option<(Kind, &str)> {
        let kind = Kind::of_resource(&self.kind).filter(|k| *k != Kind::Song)?;
        (self.artwork_url().is_none() && ids::is_library(&self.id) && ids::is_id_part(&self.id))
            .then_some((kind, &*self.id))
    }

    /// The request that searches the catalog for the artist or the album with the name of this
    /// one, for its artwork, see [`found_artwork`]. `None` without a name.
    pub fn artwork_search(&self, storefront: Storefront, kind: Kind) -> Option<Request> {
        let attributes = self.attributes.as_ref()?;
        let mut text = given(attributes.name.as_ref())?.to_owned();
        if let Some(artist) = given(attributes.artist_name.as_ref()) {
            text.push(' ');
            text.push_str(artist);
        }
        // Three results: the first one can have another name.
        let paging = Paging::new(1, 3);
        let request = search(Scope::Catalog(storefront), &text, &[kind], paging);
        Some(Request {
            what: "artwork search",
            ..request
        })
    }
}

/// The request for the library artists `ids` with their artists of the catalog, which have the
/// artwork. At most [`SMALL_PAGE`] ids.
pub fn library_artists(ids: &[&str]) -> Request {
    Request {
        what: "artwork of library artists",
        path: format!(
            "{USER_PATH}library/artists?ids={}&include=catalog",
            ids.join(",")
        ),
        shape: Shape::List,
    }
}

/// The ids and the image URLs of the answer `body` to [`library_artists`].
pub fn catalog_artwork(body: &[u8]) -> Vec<(String, String)> {
    #[derive(Deserialize)]
    struct Body {
        data: Vec<Artist>,
    }
    #[derive(Deserialize)]
    struct Artist {
        id: String,
        relationships: Option<Relationships>,
    }
    #[derive(Deserialize)]
    struct Relationships {
        catalog: Option<ListBody>,
    }
    let Ok(body) = serde_json::from_slice::<Body>(body) else {
        return Vec::new();
    };
    body.data
        .into_iter()
        .filter_map(|artist| {
            let catalog = artist.relationships?.catalog?;
            let url = catalog.data.iter().find_map(Resource::artwork_url)?;
            Some((artist.id, url.to_owned()))
        })
        .collect()
}

/// The image URL of the first song of the answer `body` to a request of [`List::Children`].
pub fn first_artwork(body: &[u8]) -> Option<String> {
    let body: ListBody = serde_json::from_slice(body).ok()?;
    body.data
        .iter()
        .find_map(Resource::artwork_url)
        .map(str::to_owned)
}

/// The image URL of the answer `body` to [`Resource::artwork_search`] for `resource`: of the
/// first result with the same name and the same artist, without regard to case.
pub fn found_artwork(body: &[u8], resource: &Resource, kind: Kind) -> Option<String> {
    let text = |r: &Resource| {
        let a = r.attributes.as_ref()?;
        let name = given(a.name.as_ref())?.to_lowercase();
        Some((name, a.artist_name.as_ref().map(|t| t.to_lowercase())))
    };
    let wanted = text(resource)?;
    let mut results = serde_json::from_slice::<SearchBody>(body).ok()?.results;
    let found = results.take(kind, false)?;
    found
        .data
        .iter()
        .filter(|r| text(r).as_ref() == Some(&wanted))
        .find_map(Resource::artwork_url)
        .map(str::to_owned)
}

/// The search text of `query`: without white space at both ends. `None` for a text with fewer
/// than 2 characters, which is not searched.
pub fn search_text(query: &str) -> Option<&str> {
    let text = query.trim();
    (text.chars().nth(MIN_QUERY_CHARS - 1).is_some()).then_some(text)
}

/// The kinds of a search in the order of the results.
const SEARCH_ORDER: [Kind; 4] = [Kind::Album, Kind::Playlist, Kind::Artist, Kind::Song];

/// The kinds of a search, in the order of the results, see [`SEARCH_ORDER`]. They
/// are the kinds of the media classes `classes`, else the kind of `folder`, else all four.
pub fn search_kinds(classes: &[String], folder: Option<Folder>) -> Vec<Kind> {
    let of_class = |kind: Kind| classes.iter().any(|c| c == kind.media_class());
    let mut kinds: Vec<Kind> = SEARCH_ORDER.into_iter().filter(|k| of_class(*k)).collect();
    if kinds.is_empty() {
        kinds = folder
            .and_then(Folder::kind)
            .map_or_else(|| SEARCH_ORDER.to_vec(), |kind| vec![kind]);
    }
    kinds
}

/// A search that starts in `folder`, or whose media classes `classes` have `directory`, searches
/// the library, when the Apple TV has a Music User Token.
pub fn searches_library(classes: &[String], folder: Option<Folder>) -> bool {
    folder.is_some_and(Folder::is_library) || classes.iter().any(|c| c == "directory")
}

/// The limit of each kind of a search: the page limit split between the kinds, at least 1 and
/// at most 25. Apple applies it to each kind.
fn per_kind(limit: u32, kinds: usize) -> usize {
    (limit as usize / kinds.max(1)).clamp(1, SMALL_PAGE)
}

/// Where a search looks. The request and the reading of its answer take the same value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// The library of the Music User Token.
    Library,
    /// The catalog of a storefront.
    Catalog(Storefront),
}

impl Scope {
    /// The search looks in the library.
    pub const fn is_library(self) -> bool {
        matches!(self, Self::Library)
    }
}

/// The search request for `text` and `kinds` (from [`search_kinds`]) on the page `paging`, in
/// `scope`.
pub fn search(scope: Scope, text: &str, kinds: &[Kind], paging: Paging) -> Request {
    let limit = per_kind(paging.limit, kinds.len());
    let offset = limit.saturating_mul(paging.page.saturating_sub(1) as usize);
    let (what, mut path, prefix) = match scope {
        Scope::Library => {
            let path = "/v1/me/library/search?term=".to_owned();
            ("library search", path, "library-")
        }
        Scope::Catalog(storefront) => {
            let path = format!("/v1/catalog/{}/search?term=", storefront.as_str());
            ("search", path, "")
        }
    };
    push_query_text(&mut path, text);
    path.push_str("&types=");
    for (i, kind) in kinds.iter().enumerate() {
        if i > 0 {
            path.push(',');
        }
        path.push_str(prefix);
        path.push_str(kind.resource());
    }
    let _ = write!(path, "&limit={limit}&offset={offset}");
    Request {
        what,
        path,
        shape: Shape::List,
    }
}

/// What a search found.
#[derive(Debug, Default)]
pub struct Found {
    /// The resources, joined in the order of the kinds.
    pub resources: Vec<Resource>,
    /// A kind has more results.
    more: bool,
}

impl Found {
    /// The items for the page `paging`, cut to the page limit, and the total: the count on page 1
    /// when no kind has more and the join was not cut. An earlier page can have fewer items than
    /// the limit, so a later page has no total.
    pub fn items(&self, paging: Paging) -> (Vec<MediaItem>, Option<u32>) {
        let items = self.resources.iter().filter_map(|r| media_item(r, None));
        joined(items.collect(), self.more, paging)
    }
}

/// What the answer `body` to [`search`] with `scope` and `kinds` has.
pub fn search_results(body: &[u8], scope: Scope, kinds: &[Kind]) -> Result<Found, ApiError> {
    let mut results = serde_json::from_slice::<SearchBody>(body)
        .map_err(|_| ApiError::Unreadable)?
        .results;
    let mut found = Found::default();
    for &kind in kinds {
        let Some(group) = results.take(kind, scope.is_library()) else {
            continue;
        };
        found.more |= group.next.is_some();
        found.resources.extend(group.data);
    }
    Ok(found)
}

/// The items of an empty search page, as a 404 gives it, with the total of
/// [`Found::items`].
pub fn no_search_results(paging: Paging) -> (Vec<MediaItem>, Option<u32>) {
    joined(Vec::new(), false, paging)
}

fn joined(mut items: Vec<MediaItem>, more: bool, paging: Paging) -> (Vec<MediaItem>, Option<u32>) {
    let limit = paging.limit as usize;
    let cut = items.len() > limit;
    items.truncate(limit);
    let total = (paging.page == 1 && !more && !cut).then_some(items.len() as u32);
    (items, total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const US: Storefront = Storefront::DEFAULT;
    const CATALOG: Scope = Scope::Catalog(US);

    fn to_json(item: &MediaItem) -> Value {
        serde_json::to_value(item).expect("json")
    }

    /// The ids of `items`.
    fn ids_of(items: &[MediaItem]) -> Vec<String> {
        items
            .iter()
            .map(|i| to_json(i)["media_id"].as_str().expect("id").to_owned())
            .collect()
    }

    /// The items and the total of the search answer `body`.
    fn found(
        body: &[u8],
        scope: Scope,
        kinds: &[Kind],
        paging: Paging,
    ) -> Result<(Vec<MediaItem>, Option<u32>), ApiError> {
        search_results(body, scope, kinds).map(|f| f.items(paging))
    }

    fn bytes(value: &Value) -> Vec<u8> {
        serde_json::to_vec(value).expect("json")
    }

    /// A catalog song resource, in the shape of the Apple Music API.
    fn catalog_song(id: &str, name: &str) -> Value {
        json!({
            "id": id,
            "type": "songs",
            "href": format!("/v1/catalog/us/songs/{id}"),
            "attributes": {
                "name": name,
                "artistName": "The Beatles",
                "albumName": "Abbey Road",
                "durationInMillis": 259_946,
                "artwork": {
                    "width": 3000,
                    "height": 3000,
                    "url": "https://is1-ssl.mzstatic.com/image/thumb/Music/ab/{w}x{h}{c}.{f}"
                },
                "playParams": { "id": id, "kind": "song" }
            }
        })
    }

    /// A library song resource with the catalog id `catalog`, or an uploaded song without one.
    fn library_song(id: &str, catalog: Option<&str>) -> Value {
        let mut params = json!({ "id": id, "kind": "song", "isLibrary": true });
        if let Some(catalog) = catalog {
            params["catalogId"] = json!(catalog);
        }
        json!({
            "id": id,
            "type": "library-songs",
            "attributes": { "name": "Song", "playParams": params }
        })
    }

    fn album(id: &str, name: &str) -> Value {
        json!({
            "id": id,
            "type": "albums",
            "attributes": {
                "name": name,
                "artistName": "The Beatles",
                "artwork": { "url": "https://example.com/{w}x{h}bb.jpg" },
                "playParams": { "id": id, "kind": "album" }
            }
        })
    }

    fn resource(value: &Value) -> Resource {
        serde_json::from_value(value.clone()).expect("resource")
    }

    #[test]
    fn the_client_builds() {
        client().expect("client");
    }

    #[test]
    fn storefronts() {
        for (text, storefront) in [
            ("us", "us"),
            ("CH", "ch"),
            ("dE", "de"),
            ("", "us"),
            ("u", "us"),
            ("usa", "us"),
            ("1a", "us"),
            ("é", "us"),
            ("../me", "us"),
        ] {
            assert_eq!(storefront, Storefront::parse(text).as_str(), "{text}");
        }
        for (language, storefront) in [
            ("de_CH", "ch"),
            ("en_US", "us"),
            ("fr-FR", "fr"),
            ("en", "us"),
            ("", "us"),
            ("de_", "us"),
            ("de_CHE", "us"),
            // A language from the Remote cannot change the path.
            ("de_../me", "us"),
            ("xx_../me/../ab", "us"),
        ] {
            assert_eq!(
                storefront,
                Storefront::of_language(language).as_str(),
                "{language}"
            );
        }
        let request = storefront_check(Storefront::of_language("de_../me"));
        assert_eq!("/v1/storefronts/us", request.path);
    }

    #[test]
    fn requests() {
        let ch = Storefront::parse("ch");
        assert_eq!(
            Request {
                what: "storefront",
                path: "/v1/storefronts/ch".into(),
                shape: Shape::Item,
            },
            storefront_check(ch)
        );
        let account = account_storefront();
        assert_eq!("/v1/me/storefront", account.path);
        assert!(account.needs_user_token());
        for (request, path, needs_user_token) in [
            (
                List::Chart(TopFolder::Albums).request(ch, 50, 25),
                "/v1/catalog/ch/charts?types=albums&limit=25&offset=50",
                false,
            ),
            (
                List::Library(LibraryFolder::Albums).request(ch, 0, 100),
                "/v1/me/library/albums?limit=100&offset=0",
                true,
            ),
            (
                List::Library(LibraryFolder::Added).request(ch, 0, 25),
                "/v1/me/library/recently-added?limit=25&offset=0",
                true,
            ),
            (
                List::Library(LibraryFolder::Played).request(ch, 10, 10),
                "/v1/me/recent/played?limit=10&offset=10",
                true,
            ),
            (
                List::Children {
                    kind: Kind::Album,
                    id: "1440857708",
                }
                .request(ch, 0, 100),
                "/v1/catalog/ch/albums/1440857708/tracks?limit=100&offset=0",
                false,
            ),
            (
                List::Children {
                    kind: Kind::Playlist,
                    id: "p.ZOAX",
                }
                .request(ch, 100, 100),
                "/v1/me/library/playlists/p.ZOAX/tracks?limit=100&offset=100",
                true,
            ),
            (
                List::Children {
                    kind: Kind::Artist,
                    id: "136975",
                }
                .request(ch, 0, 25),
                "/v1/catalog/ch/artists/136975/albums?limit=25&offset=0",
                false,
            ),
            (
                item(ch, Kind::Playlist, "pl.f4d1"),
                "/v1/catalog/ch/playlists/pl.f4d1",
                false,
            ),
            (
                item(ch, Kind::Album, "l.AbC"),
                "/v1/me/library/albums/l.AbC",
                true,
            ),
        ] {
            assert_eq!(path, request.path, "{}", request.what);
            assert_eq!(needs_user_token, request.needs_user_token(), "{path}");
        }
        assert_eq!(Shape::Item, item(ch, Kind::Album, "1").shape);
        assert_eq!(
            Shape::List,
            List::Chart(TopFolder::Songs).request(ch, 0, 1).shape
        );
    }

    #[test]
    fn page_sizes() {
        for (list, size) in [
            (List::Chart(TopFolder::Playlists), 25),
            (List::Library(LibraryFolder::Playlists), 100),
            (List::Library(LibraryFolder::Albums), 100),
            (List::Library(LibraryFolder::Artists), 100),
            (List::Library(LibraryFolder::Songs), 100),
            (List::Library(LibraryFolder::Added), 25),
            (List::Library(LibraryFolder::Played), 10),
            (
                List::Children {
                    kind: Kind::Album,
                    id: "1",
                },
                100,
            ),
            (
                List::Children {
                    kind: Kind::Playlist,
                    id: "pl.1",
                },
                100,
            ),
            (
                List::Children {
                    kind: Kind::Artist,
                    id: "1",
                },
                25,
            ),
        ] {
            assert_eq!(size, list.page_size(), "{list:?}");
        }
    }

    #[test]
    fn status_mapping() {
        let list = List::Library(LibraryFolder::Songs).request(US, 0, 10);
        let catalog_list = List::Chart(TopFolder::Songs).request(US, 0, 10);
        let user_item = item(US, Kind::Album, "l.1");
        let catalog_item = item(US, Kind::Album, "1");
        for request in [&list, &catalog_list, &user_item, &catalog_item] {
            assert_eq!(Ok(Answer::Body), status(200, request), "{}", request.what);
            assert_eq!(
                Err(ApiError::DeveloperToken),
                status(401, request),
                "{}",
                request.what
            );
            for code in [301, 302, 304, 400, 429, 500, 503] {
                assert_eq!(Err(ApiError::Status(code)), status(code, request), "{code}");
            }
        }
        assert_eq!(Err(ApiError::UserToken), status(403, &list));
        assert_eq!(Err(ApiError::UserToken), status(403, &user_item));
        assert_eq!(Err(ApiError::UserToken), status(403, &account_storefront()));
        assert_eq!(Err(ApiError::Status(403)), status(403, &catalog_list));
        assert_eq!(Err(ApiError::Status(403)), status(403, &catalog_item));
        assert_eq!(Ok(Answer::Empty), status(404, &list));
        assert_eq!(Ok(Answer::Empty), status(404, &catalog_list));
        let search = search(CATALOG, "ab", &[Kind::Album], Paging::default());
        assert_eq!(Ok(Answer::Empty), status(404, &search));
        assert_eq!(Err(ApiError::NotFound), status(404, &user_item));
        assert_eq!(Err(ApiError::NotFound), status(404, &catalog_item));
        assert_eq!(Err(ApiError::NotFound), status(404, &storefront_check(US)));
        assert_eq!(
            "Apple Music did not accept the developer token",
            ApiError::DeveloperToken.to_string()
        );
        assert_eq!(
            "Apple Music answered 500",
            ApiError::Status(500).to_string()
        );
    }

    /// `Top albums` page 2 with limit 50: two requests of 25 from offset 50, the answer of the
    /// charts has no total, so the page has one only at the end of the chart.
    #[test]
    fn top_albums_page_2_limit_50() {
        let list = List::Chart(TopFolder::Albums);
        let mut fill = Fill::new(list, Paging::new(2, 50));
        let chart = |from: usize, next: bool| {
            let data: Vec<Value> = (from..from + 25)
                .map(|n| album(&n.to_string(), &format!("Album {n}")))
                .collect();
            let mut chart = json!({
                "chart": "most-played",
                "name": "Top Albums",
                "data": data,
            });
            if next {
                chart["next"] = json!(format!("/v1/catalog/us/charts?offset={}", from + 25));
            }
            json!({ "results": { "albums": [chart] } })
        };
        assert_eq!(Some((50, 25)), fill.next());
        let request = list.request(US, 50, 25);
        assert_eq!(
            "/v1/catalog/us/charts?types=albums&limit=25&offset=50",
            request.path
        );
        fill.add(page(list, &bytes(&chart(51, true))).expect("page"));
        assert_eq!(Some((75, 25)), fill.next());
        fill.add(page(list, &bytes(&chart(76, true))).expect("page"));
        assert_eq!(None, fill.next());
        let (resources, total) = fill.finish();
        assert_eq!(None, total);
        let items: Vec<_> = resources
            .iter()
            .filter_map(|r| media_item(r, None))
            .collect();
        assert_eq!(50, items.len());
        assert_eq!("am:album:51", ids_of(&items)[0]);
        assert_eq!("am:album:100", ids_of(&items)[49]);

        // The last page of the chart has a total.
        let mut fill = Fill::new(list, Paging::new(2, 50));
        fill.add(page(list, &bytes(&chart(51, false))).expect("page"));
        assert_eq!(None, fill.next());
        assert_eq!(Some(75), fill.finish().1);
    }

    /// The library albums give `meta.total`, which the page keeps.
    #[test]
    fn library_albums_page_2_limit_50() {
        let list = List::Library(LibraryFolder::Albums);
        let mut fill = Fill::new(list, Paging::new(2, 50));
        assert_eq!(Some((50, 50)), fill.next());
        let data: Vec<Value> = (51..=100)
            .map(|n| {
                json!({
                    "id": format!("l.{n}"),
                    "type": "library-albums",
                    "attributes": { "name": format!("Album {n}"), "artistName": "A" }
                })
            })
            .collect();
        let body = json!({
            "data": data,
            "next": "/v1/me/library/albums?offset=100",
            "meta": { "total": 321 }
        });
        fill.add(page(list, &bytes(&body)).expect("page"));
        assert_eq!(None, fill.next());
        let (resources, total) = fill.finish();
        assert_eq!(Some(321), total);
        assert_eq!(50, resources.len());
        let first = media_item(&resources[0], None).expect("item");
        assert_eq!("am:album:l.51", ids_of(&[first])[0]);
    }

    #[test]
    fn an_empty_library() {
        let list = List::Library(LibraryFolder::Songs);
        let request = list.request(US, 0, 10);
        assert_eq!(Ok(Answer::Empty), status(404, &request));
        let mut fill = Fill::new(list, Paging::default());
        fill.add_empty();
        assert_eq!(None, fill.next());
        assert_eq!((Vec::new(), Some(0)), fill.finish());
        // A 404 after the last item gives the total of the items before it.
        let mut fill = Fill::new(list, Paging::new(3, 10));
        fill.add_empty();
        assert_eq!((Vec::new(), Some(20)), fill.finish());
        // An answer with an empty list ends it too.
        let mut fill = Fill::new(list, Paging::default());
        fill.add(page(list, br#"{"data": []}"#).expect("page"));
        assert_eq!(None, fill.next());
        assert_eq!((Vec::new(), Some(0)), fill.finish());
    }

    /// Recently played has pages of 10: a page of 100 takes the most requests, 10.
    #[test]
    fn the_fill_stops_after_10_requests() {
        let list = List::Library(LibraryFolder::Played);
        let mut fill = Fill::new(list, Paging::new(1, 100));
        let mut requests = 0;
        while let Some((offset, limit)) = fill.next() {
            assert_eq!((requests * 5, 10), (offset, limit));
            requests += 1;
            // Fewer items than asked, with more to come.
            let data: Vec<Value> = (0..5)
                .map(|n| album(&format!("{requests}x{n}"), "A"))
                .collect();
            let body = json!({ "data": data, "next": "/more" });
            fill.add(page(list, &bytes(&body)).expect("page"));
        }
        assert_eq!(MAX_REQUESTS, requests);
        let (resources, total) = fill.finish();
        assert_eq!(50, resources.len());
        assert_eq!(None, total);
    }

    /// A page that Apple fills with more than the limit keeps only the limit.
    #[test]
    fn the_fill_keeps_the_limit() {
        let list = List::Library(LibraryFolder::Albums);
        let mut fill = Fill::new(list, Paging::new(1, 3));
        assert_eq!(Some((0, 3)), fill.next());
        let data: Vec<Value> = (0..5).map(|n| album(&n.to_string(), "A")).collect();
        fill.add(page(list, &bytes(&json!({ "data": data }))).expect("page"));
        let (resources, total) = fill.finish();
        assert_eq!(3, resources.len());
        // The list ended at this answer: the offset and the count that Apple gave.
        assert_eq!(Some(5), total);
    }

    #[test]
    fn unreadable_answers() {
        let list = List::Library(LibraryFolder::Albums);
        for body in [
            &b""[..],
            b"[",
            b"1",
            br#"{"data": 1}"#,
            br#"{"data": [{"type": "albums"}]}"#,
            br#"{"data": [{"id": "1", "type": "albums", "attributes": {"name": 7}}]}"#,
        ] {
            assert_eq!(
                Err(ApiError::Unreadable),
                page(list, body),
                "{}",
                String::from_utf8_lossy(body)
            );
        }
        assert_eq!(
            Err(ApiError::Unreadable),
            page(List::Chart(TopFolder::Albums), br#"{"data": []}"#)
        );
        // No chart of the kind: an empty page.
        let empty = page(List::Chart(TopFolder::Albums), br#"{"results": {}}"#);
        assert_eq!(Ok(Page::default()), empty);
        // A `data` without the item.
        assert_eq!(Err(ApiError::Unreadable), item_resource(br#"{"data": []}"#));
        assert_eq!(Err(ApiError::Unreadable), item_resource(b"{}"));
    }

    #[test]
    fn the_storefront_of_the_account() {
        let body = json!({
            "data": [{ "id": "CH", "type": "storefronts", "attributes": { "name": "Schweiz" } }]
        });
        assert_eq!(Ok(Storefront::parse("ch")), storefront(&bytes(&body)));
        let bad = json!({ "data": [{ "id": "../me", "type": "storefronts" }] });
        assert_eq!(Ok(Storefront::DEFAULT), storefront(&bytes(&bad)));
    }

    #[test]
    fn an_album_with_its_songs() {
        let body = json!({
            "data": [{
                "id": "1440857708",
                "type": "albums",
                "attributes": {
                    "name": "Abbey Road",
                    "artistName": "The Beatles",
                    "trackCount": 3,
                    "artwork": { "url": "https://example.com/a/{w}x{h}{c}.{f}" },
                    "playParams": { "id": "1440857708", "kind": "album" }
                }
            }]
        });
        let album = item_resource(&bytes(&body)).expect("album");
        let album = to_json(&media_item(&album, None).expect("item"));
        assert_eq!(
            json!({
                "media_id": "am:album:1440857708",
                "title": "Abbey Road",
                "subtitle": "The Beatles",
                "artist": "The Beatles",
                "media_class": "album",
                "media_type": "album",
                "can_browse": true,
                "can_play": true,
                "thumbnail": "https://example.com/a/480x480bb.jpg"
            }),
            album
        );
        let list = List::Children {
            kind: Kind::Album,
            id: "1440857708",
        };
        let tracks = json!({
            "data": [
                catalog_song("1440857781", "Come Together"),
                catalog_song("1440857785", "Something"),
                {
                    "id": "1440857790",
                    "type": "music-videos",
                    "attributes": { "name": "A video", "playParams": { "id": "1440857790" } }
                },
            ],
            "meta": { "total": 3 }
        });
        let mut fill = Fill::new(list, Paging::default());
        fill.add(page(list, &bytes(&tracks)).expect("page"));
        let (resources, total) = fill.finish();
        assert_eq!(Some(3), total);
        let songs: Vec<_> = resources
            .iter()
            .filter_map(|r| media_item(r, Some((Kind::Album, "1440857708"))))
            .collect();
        assert_eq!(
            vec![
                "am:album:1440857708/1440857781",
                "am:album:1440857708/1440857785"
            ],
            ids_of(&songs)
        );
        // Only an album or a playlist can hold a song in an id.
        assert!(media_item(&resources[0], Some((Kind::Artist, "136975"))).is_none());
        assert_eq!(
            json!({
                "media_id": "am:album:1440857708/1440857781",
                "title": "Come Together",
                "subtitle": "The Beatles",
                "artist": "The Beatles",
                "album": "Abbey Road",
                "media_class": "track",
                "media_type": "track",
                "can_play": true,
                "thumbnail": "https://is1-ssl.mzstatic.com/image/thumb/Music/ab/480x480bb.jpg",
                "duration": 259
            }),
            to_json(&songs[0])
        );
    }

    /// A library folder of 10 songs, one of them uploaded by the user: 9 songs.
    #[test]
    fn an_uploaded_song_is_left_out() {
        let list = List::Library(LibraryFolder::Songs);
        let mut data: Vec<Value> = (0..9)
            .map(|n| library_song(&format!("i.{n}"), Some(&format!("10{n}"))))
            .collect();
        data.insert(4, library_song("i.uploaded", None));
        let mut fill = Fill::new(list, Paging::default());
        fill.add(page(list, &bytes(&json!({ "data": data }))).expect("page"));
        let (resources, total) = fill.finish();
        assert_eq!(10, resources.len());
        assert_eq!(Some(10), total);
        let items: Vec<_> = resources
            .iter()
            .filter_map(|r| media_item(r, None))
            .collect();
        assert_eq!(9, items.len());
        // A library song is named by its catalog id.
        assert_eq!("am:song:100", ids_of(&items)[0]);
    }

    #[test]
    fn catalog_id_sources() {
        let song = |kind: &str, params: Value| {
            resource(&json!({
                "id": "i.abc",
                "type": kind,
                "attributes": { "name": "S", "playParams": params }
            }))
        };
        // `catalogId` first.
        let r = song("library-songs", json!({ "id": "i.abc", "catalogId": "42" }));
        assert_eq!(Some("42"), catalog_id(&r));
        let r = song("songs", json!({ "id": "7", "catalogId": "42" }));
        assert_eq!(Some("42"), catalog_id(&r));
        // `id` only for a catalog song.
        let r = song("songs", json!({ "id": "7" }));
        assert_eq!(Some("7"), catalog_id(&r));
        let r = song("library-songs", json!({ "id": "7" }));
        assert_eq!(None, catalog_id(&r));
        // Only digits count.
        let r = song("songs", json!({ "id": "i.abc" }));
        assert_eq!(None, catalog_id(&r));
        let r = song("library-songs", json!({ "catalogId": "4a" }));
        assert_eq!(None, catalog_id(&r));
        // No `playParams`.
        let r = resource(&json!({ "id": "7", "type": "songs", "attributes": { "name": "S" } }));
        assert_eq!(None, catalog_id(&r));
        let r = resource(&json!({ "id": "7", "type": "songs" }));
        assert_eq!(None, catalog_id(&r));
        // Another kind.
        let r = song("albums", json!({ "id": "7" }));
        assert_eq!(None, catalog_id(&r));
    }

    #[test]
    fn item_texts() {
        // No name, or an empty one.
        for attributes in [json!({}), json!({ "name": "" }), json!({ "name": null })] {
            let r = resource(&json!({ "id": "1", "type": "albums", "attributes": attributes }));
            let item = to_json(&media_item(&r, None).expect("item"));
            assert_eq!("---", item["title"], "{attributes}");
        }
        let r = resource(&json!({ "id": "1", "type": "albums" }));
        assert_eq!(
            "---",
            to_json(&media_item(&r, None).expect("item"))["title"]
        );
        // A playlist without an artist has the curator as subtitle, and no artist.
        let r = resource(&json!({
            "id": "pl.1",
            "type": "playlists",
            "attributes": { "name": "Today's Hits", "curatorName": "Apple Music" }
        }));
        let item = to_json(&media_item(&r, None).expect("item"));
        assert_eq!("Apple Music", item["subtitle"]);
        assert_eq!(None, item.get("artist"));
        // Only a playlist takes the curator.
        let r = resource(&json!({
            "id": "1",
            "type": "albums",
            "attributes": { "name": "A", "curatorName": "Apple Music" }
        }));
        assert_eq!(
            None,
            to_json(&media_item(&r, None).expect("item")).get("subtitle")
        );
        // Each text is cut to 255 characters, at a character border.
        let long = "ä".repeat(300);
        let r = resource(&json!({
            "id": "1",
            "type": "songs",
            "attributes": {
                "name": long,
                "artistName": long,
                "albumName": long,
                "playParams": { "id": "1" }
            }
        }));
        let item = to_json(&media_item(&r, None).expect("item"));
        for field in ["title", "subtitle", "artist", "album"] {
            let text = item[field].as_str().expect(field);
            assert_eq!(255, text.chars().count(), "{field}");
        }
        assert_eq!("ä".repeat(255), item["title"]);
        assert_eq!("x", cut("x"));
        assert_eq!(255, cut(&"y".repeat(255)).len());
    }

    #[test]
    fn items_of_each_kind() {
        let artist = resource(&json!({
            "id": "136975",
            "type": "artists",
            "attributes": { "name": "The Beatles" }
        }));
        assert_eq!(
            json!({
                "media_id": "am:artist:136975",
                "title": "The Beatles",
                "media_class": "artist",
                "media_type": "artist",
                "can_browse": true
            }),
            to_json(&media_item(&artist, None).expect("artist"))
        );
        let playlist = resource(&json!({
            "id": "p.ZOAX",
            "type": "library-playlists",
            "attributes": { "name": "Mine" }
        }));
        let item = to_json(&media_item(&playlist, None).expect("playlist"));
        assert_eq!("am:playlist:p.ZOAX", item["media_id"]);
        assert_eq!(json!(true), item["can_browse"]);
        assert_eq!(json!(true), item["can_play"]);
        let song = resource(&catalog_song("5", "S"));
        let item = to_json(&media_item(&song, None).expect("song"));
        assert_eq!("am:song:5", item["media_id"]);
        assert_eq!(None, item.get("can_browse"));
        assert_eq!(json!(true), item["can_play"]);
        assert_eq!(None, item.get("can_search"));
        // Other kinds and ids that cannot be media ids are left out.
        for value in [
            json!({ "id": "1", "type": "stations", "attributes": { "name": "Radio" } }),
            json!({ "id": "1", "type": "music-videos", "attributes": { "name": "V" } }),
            json!({ "id": "..", "type": "albums", "attributes": { "name": "A" } }),
            json!({ "id": "a/b", "type": "albums", "attributes": { "name": "A" } }),
            json!({ "id": "1".repeat(250), "type": "albums", "attributes": { "name": "A" } }),
        ] {
            assert_eq!(None, media_item(&resource(&value), None), "{value}");
        }
    }

    #[test]
    fn search_texts() {
        assert_eq!(None, search_text("a"));
        assert_eq!(None, search_text("  a \n"));
        assert_eq!(None, search_text(""));
        assert_eq!(Some("ab"), search_text(" ab "));
        assert_eq!(Some("äö"), search_text("äö"));
        assert_eq!(Some("abbey road"), search_text("abbey road"));
    }

    #[test]
    fn kinds_of_a_search() {
        let classes = |list: &[&str]| list.iter().map(|c| (*c).to_owned()).collect::<Vec<_>>();
        let all = vec![Kind::Album, Kind::Playlist, Kind::Artist, Kind::Song];
        let songs_folder = Some(Folder::Library(LibraryFolder::Songs));
        assert_eq!(vec![Kind::Album], search_kinds(&classes(&["album"]), None));
        // The order of the results, whatever the order of the classes.
        assert_eq!(
            vec![Kind::Playlist, Kind::Song],
            search_kinds(&classes(&["playlist", "track", "track"]), None)
        );
        // The classes come before the folder.
        assert_eq!(
            vec![Kind::Artist],
            search_kinds(&classes(&["artist"]), songs_folder)
        );
        // The kind of the folder.
        assert_eq!(vec![Kind::Song], search_kinds(&[], songs_folder));
        assert_eq!(
            vec![Kind::Album],
            search_kinds(
                &classes(&["directory"]),
                Some(Folder::Top(TopFolder::Albums))
            )
        );
        // All four: no class and no folder, `directory` only, a recent folder.
        assert_eq!(all, search_kinds(&[], None));
        assert_eq!(all, search_kinds(&classes(&["directory"]), None));
        assert_eq!(all, search_kinds(&classes(&["video"]), None));
        assert_eq!(
            all,
            search_kinds(&[], Some(Folder::Library(LibraryFolder::Played)))
        );

        assert!(searches_library(&[], songs_folder));
        assert!(searches_library(&classes(&["directory"]), None));
        assert!(!searches_library(&classes(&["album"]), None));
        assert!(!searches_library(&[], Some(Folder::Top(TopFolder::Songs))));
    }

    #[test]
    fn search_requests() {
        let all = [Kind::Song, Kind::Album, Kind::Artist, Kind::Playlist];
        // The limit is split between the kinds, at least 1, at most 25.
        assert_eq!(2, per_kind(10, 4));
        assert_eq!(1, per_kind(2, 4));
        assert_eq!(25, per_kind(100, 1));
        assert_eq!(25, per_kind(100, 4));
        assert_eq!(16, per_kind(50, 3));
        let catalog = search(
            Scope::Catalog(Storefront::parse("ch")),
            "abbey road & co/ä",
            &all,
            Paging::new(3, 10),
        );
        assert_eq!(
            "/v1/catalog/ch/search?term=abbey%20road%20%26%20co%2F%C3%A4\
             &types=songs,albums,artists,playlists&limit=2&offset=4",
            catalog.path
        );
        assert_eq!("search", catalog.what);
        assert!(!format!("{catalog:?}").contains("abbey"));
        assert!(!catalog.needs_user_token());
        let library = search(Scope::Library, "ab", &[Kind::Song], Paging::default());
        assert_eq!(
            "/v1/me/library/search?term=ab&types=library-songs&limit=10&offset=0",
            library.path
        );
        assert_eq!("library search", library.what);
        assert!(library.needs_user_token());
        // The largest page does not overflow.
        let last = search(CATALOG, "ab", &all, Paging::new(u32::MAX, 100));
        assert!(last.path.ends_with(&format!(
            "&limit=25&offset={}",
            25 * (u32::MAX as usize - 1)
        )));
    }

    #[test]
    fn search_results_are_joined_and_cut() {
        let kinds = [Kind::Song, Kind::Album];
        let body = json!({
            "results": {
                "albums": { "data": [album("1", "A1"), album("2", "A2")], "href": "/x" },
                "songs": { "data": [catalog_song("10", "S1"), catalog_song("11", "S2")] },
                "artists": { "data": [{ "id": "3", "type": "artists" }] }
            },
            "meta": { "results": { "order": ["albums", "songs"] } }
        });
        // Songs first, then albums; artists were not asked for.
        let (items, total) =
            found(&bytes(&body), CATALOG, &kinds, Paging::new(1, 10)).expect("results");
        assert_eq!(
            vec!["am:song:10", "am:song:11", "am:album:1", "am:album:2"],
            ids_of(&items)
        );
        assert_eq!(Some(4), total);
        // Cut to the limit: no total.
        let (items, total) =
            found(&bytes(&body), CATALOG, &kinds, Paging::new(1, 3)).expect("results");
        assert_eq!(3, items.len());
        assert_eq!(None, total);
        // Not page 1: no total.
        let (items, total) =
            found(&bytes(&body), CATALOG, &kinds, Paging::new(2, 10)).expect("results");
        assert_eq!(4, items.len());
        assert_eq!(None, total);
        // A kind with more: no total.
        let mut more = body;
        more["results"]["albums"]["next"] = json!("/v1/catalog/us/search?offset=2");
        let (_, total) =
            found(&bytes(&more), CATALOG, &kinds, Paging::new(1, 10)).expect("results");
        assert_eq!(None, total);
        // A library search reads the groups with the prefix.
        let library = json!({
            "results": {
                "library-songs": { "data": [library_song("i.1", Some("77"))] },
                "songs": { "data": [catalog_song("10", "S1")] }
            }
        });
        let (items, total) = found(
            &bytes(&library),
            Scope::Library,
            &[Kind::Song],
            Paging::default(),
        )
        .expect("results");
        assert_eq!(vec!["am:song:77"], ids_of(&items));
        assert_eq!(Some(1), total);
        // No results.
        let (items, total) =
            found(br#"{"results": {}}"#, CATALOG, &kinds, Paging::default()).expect("results");
        assert_eq!(Vec::<&str>::new(), ids_of(&items));
        assert_eq!(Some(0), total);
        assert_eq!(
            (Vec::new(), Some(0)),
            found(b"{}", CATALOG, &kinds, Paging::default()).expect("results")
        );
        assert_eq!((Vec::new(), Some(0)), no_search_results(Paging::default()));
        assert_eq!((Vec::new(), None), no_search_results(Paging::new(2, 10)));
        assert_eq!(
            Err(ApiError::Unreadable),
            found(br#"{"results": 1}"#, CATALOG, &kinds, Paging::default())
        );
    }

    /// The async part against the fake server of [`crate::apple_music::fake`].
    mod http {
        use super::*;
        use crate::apple_music::browse::{Catalog, PageError, Query, Session, Target};
        use crate::apple_music::fake::{FakeApple, Reply, Seen};
        use crate::test_support::{KeepEvents, keep_logs, take_logs};
        use std::sync::Mutex;

        const DEV: &str = "dev-token-marker";
        const USER: &str = "user-token-marker";

        fn auth(user: bool) -> Auth {
            Auth {
                developer: DeveloperToken::parse(DEV).expect("token"),
                user: user.then(|| MusicUserToken::parse(USER).expect("token")),
            }
        }

        fn deadline() -> Instant {
            // Own limit: the deadline of a browse, which these tests do not reach.
            Instant::now() + DEADLINE
        }

        fn chart() -> Request {
            List::Chart(TopFolder::Albums).request(US, 0, 25)
        }

        fn error(result: Result<Option<Vec<u8>>, Failed>) -> ApiError {
            result.expect_err("an error").error
        }

        /// The answers and the status codes, and the headers of the tokens.
        #[tokio::test]
        async fn answers_and_statuses() {
            let fake = FakeApple::start(|path| match path {
                "/v1/storefronts/us" => Reply::Status(401),
                "/v1/catalog/us/albums/1" => Reply::Status(404),
                "/v1/catalog/us/albums/2" => Reply::Redirect("/v1/catalog/us/albums/3"),
                "/v1/catalog/us/albums/5" => Reply::Status(500),
                p if p.starts_with("/v1/catalog/us/charts") => {
                    Reply::Json(200, json!({ "results": {} }))
                }
                p if p.starts_with("/v1/me/library/albums") => Reply::Status(403),
                p if p.starts_with("/v1/me/library/songs") => Reply::Status(404),
                _ => Reply::Status(400),
            })
            .await;
            let api = fake.api();
            let body = api.get(&chart(), &auth(true), deadline()).await;
            assert_eq!(Ok(Some(br#"{"results":{}}"#.to_vec())), body);
            // The Music User Token goes only to the paths that need it.
            assert_eq!(
                vec![Seen {
                    path: "/v1/catalog/us/charts?types=albums&limit=25&offset=0".into(),
                    authorization: Some(format!("Bearer {DEV}")),
                    user_token: None,
                }],
                fake.take()
            );
            let library = List::Library(LibraryFolder::Albums).request(US, 0, 100);
            let refused = api.get(&library, &auth(true), deadline()).await;
            assert_eq!(
                Err(Failed {
                    what: "library albums",
                    error: ApiError::UserToken
                }),
                refused
            );
            assert_eq!(Some(USER), fake.take()[0].user_token.as_deref());
            let check = storefront_check(US);
            let answer = api.get(&check, &auth(false), deadline()).await;
            assert_eq!(ApiError::DeveloperToken, error(answer));
            // 404 on a list is an empty page, on an item it is an error.
            let songs = List::Library(LibraryFolder::Songs).request(US, 0, 100);
            assert_eq!(Ok(None), api.get(&songs, &auth(true), deadline()).await);
            let missing = item(US, Kind::Album, "1");
            let answer = api.get(&missing, &auth(false), deadline()).await;
            assert_eq!(ApiError::NotFound, error(answer));
            // A redirect is not followed.
            fake.take();
            let moved = item(US, Kind::Album, "2");
            let answer = api.get(&moved, &auth(false), deadline()).await;
            assert_eq!(ApiError::Status(302), error(answer));
            assert_eq!(vec!["/v1/catalog/us/albums/2".to_owned()], fake.paths());
            let failed = item(US, Kind::Album, "5");
            let answer = api.get(&failed, &auth(false), deadline()).await;
            let answer = answer.expect_err("an error");
            assert_eq!(ApiError::Status(500), answer.error);
            // The kind of the request, and no path.
            assert_eq!("Apple Music answered 500 (album)", answer.to_string());
        }

        /// A body over [`MAX_BODY`] is refused, with and without its length in the head. A body
        /// that breaks off, and a server that is gone, cannot be reached.
        #[tokio::test]
        async fn bodies_that_cannot_be_used() {
            let fake = FakeApple::start(|path| match path {
                "/v1/catalog/us/albums/1" => Reply::Large {
                    len: MAX_BODY + 1,
                    length: true,
                },
                "/v1/catalog/us/albums/2" => Reply::Large {
                    len: MAX_BODY + 1,
                    length: false,
                },
                "/v1/catalog/us/albums/3" => Reply::Large {
                    len: MAX_BODY,
                    length: false,
                },
                _ => Reply::Broken,
            })
            .await;
            let api = fake.api();
            for (id, expected) in [
                ("1", Err(ApiError::TooLarge)),
                ("2", Err(ApiError::TooLarge)),
                ("3", Ok(MAX_BODY)),
                ("4", Err(ApiError::Unreachable)),
            ] {
                let request = item(US, Kind::Album, id);
                let answer = api.get(&request, &auth(false), deadline()).await;
                let answer = answer
                    .map(|b| b.map_or(0, |b| b.len()))
                    .map_err(|f| f.error);
                assert_eq!(expected, answer, "{id}");
            }
            let base = fake.base.clone();
            drop(fake);
            let gone = Api::new(client().expect("client"), &base);
            let answer = gone.get(&chart(), &auth(false), deadline()).await;
            assert_eq!(ApiError::Unreachable, error(answer));
        }

        /// A request without an answer ends at the deadline of the browse, 8 s.
        #[tokio::test(start_paused = true)]
        async fn no_answer_ends_at_the_deadline() {
            let fake = FakeApple::start(|_| Reply::Hang).await;
            let api = fake.paused_api();
            let start = Instant::now();
            let answer = api.get(&chart(), &auth(false), deadline()).await;
            assert_eq!(ApiError::Timeout, error(answer));
            let elapsed = start.elapsed();
            assert!(
                elapsed >= DEADLINE && elapsed < DEADLINE + Duration::from_secs(1),
                "{elapsed:?}"
            );
        }

        /// The requests of one page share the deadline: the second one ends with it, before its
        /// own time limit and before a deadline of its own would end. The first answer comes
        /// after `delay`; the second request gets no answer.
        #[tokio::test]
        async fn the_requests_of_a_page_share_the_deadline() {
            let data: Vec<Value> = (0..10)
                .map(|n| json!({ "id": format!("l.{n}"), "type": "library-albums" }))
                .collect();
            let first = json!({ "data": data, "next": "/more" });
            let delay = Duration::from_secs(1);
            let fake = FakeApple::start(move |path| {
                if path.contains("offset=0") {
                    Reply::After(delay, Box::new(Reply::Json(200, first.clone())))
                } else {
                    Reply::Hang
                }
            })
            .await;
            let start = Instant::now();
            // Own limit: far after the first answer, and far before the limit of a request.
            let span = Duration::from_secs(3);
            let deadline = start + span;
            let mut session = Session::new(
                fake.api(),
                auth(true),
                Catalog::Known(US),
                "Test".into(),
                deadline,
            );
            let folder = Target::Folder(Folder::Library(LibraryFolder::Played));
            let answer = session.page(&folder, Paging::new(1, 20)).await;
            assert_eq!(
                Err(PageError::Failed(Failed {
                    what: "recently played",
                    error: ApiError::Timeout
                })),
                answer
            );
            assert_eq!(2, fake.paths().len());
            // A deadline of its own for the second request would end after `span + delay`.
            let elapsed = start.elapsed();
            assert!(elapsed >= span && elapsed < span + delay, "{elapsed:?}");
        }

        /// No client: the driver runs without Apple Music, and the actors see no token.
        #[test]
        fn a_client_that_cannot_be_built() {
            keep_logs();
            let broken = Err(ClientError::Tls(rustls::Error::General("no roots".into())));
            let music = crate::apple_music::AppleMusic {
                api: crate::apple_music::api_of(broken),
                languages: crate::apple_music::Languages::Fixed(None),
            };
            assert!(music.api.is_none());
            let (_token, tokens) =
                tokio::sync::watch::channel(Some(DeveloperToken::parse(DEV).expect("token")));
            assert!(music.tokens(tokens).borrow().is_none());
            assert_eq!(
                vec![(
                    log::Level::Error,
                    "Apple Music is off: the HTTPS client cannot be built: TLS: unexpected error: \
                     no roots"
                        .to_owned()
                )],
                take_logs()
            );
            let good = crate::apple_music::AppleMusic {
                api: crate::apple_music::api_of(client()),
                languages: crate::apple_music::Languages::Fixed(None),
            };
            assert!(good.api.is_some());
            let (_token, tokens) =
                tokio::sync::watch::channel(Some(DeveloperToken::parse(DEV).expect("token")));
            assert!(good.tokens(tokens).borrow().is_some());
        }

        /// The test that runs in the child process of [`no_token_and_no_search_text_at_trace`].
        const TRACE_CHILD: &str = "apple_music::api::tests::http::trace_in_the_child";
        /// The environment variable that tells the child process to run.
        const TRACE_CHILD_VAR: &str = "UC_TEST_APPLE_MUSIC_TRACE_CHILD";

        /// Runs only in the child process of [`no_token_and_no_search_text_at_trace`]: a catalog
        /// search and a refused library search at trace level, with the `log` lines and the
        /// tracing events of all crates kept.
        #[test]
        #[ignore = "runs in the child process of no_token_and_no_search_text_at_trace"]
        fn trace_in_the_child() {
            use tracing_subscriber::layer::SubscriberExt as _;
            if std::env::var_os(TRACE_CHILD_VAR).is_none() {
                return;
            }
            keep_logs();
            log::set_max_level(log::LevelFilter::Trace);
            let events = Arc::new(Mutex::new(Vec::new()));
            let subscriber = tracing_subscriber::registry().with(KeepEvents(events.clone()));
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime");
            tracing::subscriber::with_default(subscriber, || {
                runtime.block_on(async {
                    let fake = FakeApple::start(|path| {
                        if path.starts_with(USER_PATH) {
                            Reply::Status(403)
                        } else {
                            Reply::Json(200, json!({ "results": {} }))
                        }
                    })
                    .await;
                    let mut session = Session::new(
                        fake.api(),
                        auth(true),
                        Catalog::Known(US),
                        "Test".into(),
                        deadline(),
                    );
                    for library in [false, true] {
                        let query = Query {
                            text: "secret words".into(),
                            kinds: vec![Kind::Song],
                            library,
                            paging: Paging::default(),
                        };
                        session.search(&query).await.expect("an answer");
                    }
                    assert_eq!(2, fake.paths().len());
                });
            });
            let mut lines: Vec<String> = take_logs().into_iter().map(|(_, line)| line).collect();
            let events = std::mem::take(&mut *events.lock().expect("lock"));
            println!("{} log lines, {} tracing events", lines.len(), events.len());
            lines.extend(events);
            assert_ne!(0, lines.len());
            for line in &lines {
                println!("{line}");
                for secret in [DEV, USER, "secret", "/v1/"] {
                    assert!(!line.contains(secret), "{secret}: {line}");
                }
            }
        }

        /// At trace level, no log line and no tracing event of any crate has a token, the search
        /// text or a path: the driver, reqwest and hyper. rustls does not run: the fake server
        /// uses plain HTTP.
        #[test]
        fn no_token_and_no_search_text_at_trace() {
            let exe = std::env::current_exe().expect("the test binary");
            let output = std::process::Command::new(exe)
                .args(["--exact", TRACE_CHILD, "--ignored", "--nocapture"])
                .env(TRACE_CHILD_VAR, "1")
                .output()
                .expect("the child runs");
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(output.status.success(), "{stdout}\n{stderr}");
            assert!(stdout.contains("1 passed"), "{stdout}\n{stderr}");
        }
    }

    #[allow(
        unused_qualifications,
        reason = "the `#[proptest]` macro writes full paths that the lint finds not needed"
    )]
    mod props {
        use super::super::*;
        use proptest::prelude::*;
        use test_strategy::proptest;

        /// Any answer to any fill: the requests are in order, at most [`MAX_REQUESTS`], none
        /// over the page size or the limit, and the page has at most the limit.
        #[proptest]
        fn the_fill_stays_in_its_bounds(
            #[strategy(1u32..5)] page: u32,
            #[strategy(1u32..=100)] limit: u32,
            #[strategy(prop::collection::vec((0usize..120, any::<bool>(), any::<bool>()), 0..12))]
            answers: Vec<(usize, bool, bool)>,
        ) {
            let list = List::Library(LibraryFolder::Played);
            let paging = Paging::new(page, limit);
            let mut fill = Fill::new(list, paging);
            let mut expected_offset = paging.offset();
            let mut requests = 0;
            let mut answers = answers.into_iter();
            while let Some((offset, size)) = fill.next() {
                prop_assert_eq!(expected_offset, offset);
                prop_assert!(size >= 1 && size <= list.page_size());
                requests += 1;
                let Some((count, more, empty)) = answers.next() else {
                    break;
                };
                if empty {
                    fill.add_empty();
                    continue;
                }
                let resources: Vec<Resource> = (0..count)
                    .map(|n| Resource {
                        id: n.to_string(),
                        kind: "albums".into(),
                        attributes: None,
                    })
                    .collect();
                let before = fill.resources.len();
                fill.add(Page {
                    resources,
                    more,
                    total: None,
                });
                expected_offset += fill.resources.len() - before;
            }
            prop_assert!(requests <= MAX_REQUESTS);
            let (resources, _) = fill.finish();
            prop_assert!(resources.len() <= limit as usize);
        }
    }
}
