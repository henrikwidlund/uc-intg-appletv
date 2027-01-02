// Copyright (c) 2027 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! The pages of Apple Music: the `Apple Music` directory, its folders, the items, and the
//! search, with the requests to Apple that they need, and the song read of a play.
//!
//! The device actor decides from the state of its Apple TV what a browse or a search needs: the
//! Music User Token and what Apple said about it. A [`Session`] runs the requests of one browse,
//! search or song read with one deadline, and keeps what Apple said about the Music User Token
//! for the actor.

use super::api::{
    self, Api, ApiError, Auth, Failed, Fill, List, Request, Resource, Scope, Storefront,
};
use super::ids::{self, Folder, Kind, LibraryFolder, MediaId, TopFolder};
use futures::StreamExt as _;
use log::{debug, warn};
use std::collections::HashMap;
use std::time::Duration;
use strum::VariantArray;
use tokio::time::Instant;
use ucr_integration::media::{MediaItem, Paging};

/// The title of the `Apple Music` directory.
const ROOT_TITLE: &str = "Apple Music";
/// The media class of a page that lists other things than the songs of one album or playlist.
const PAGE_CLASS: &str = "music";
/// The most time for the artwork that the items of a page lack. The page then shows without it.
const ARTWORK_TIME: Duration = Duration::from_secs(3);
/// The most requests for artwork at the same time.
const ARTWORK_REQUESTS: usize = 6;
/// The most library artists of one request for artwork.
const ARTWORK_ARTISTS: usize = 25;
/// The title of the item that shows while Apple refuses the Music User Token.
pub const SIGN_IN_TITLE: &str = "Library access has expired";

/// The `Apple Music` directory, as an item of the top level of browse.
pub fn directory() -> MediaItem {
    MediaItem::new(ids::PREFIX, ROOT_TITLE)
        .media_class("directory")
        .media_type("music")
        .browsable()
        .searchable()
}

/// The item `Library access has expired`. It cannot be browsed or played.
pub fn sign_in() -> MediaItem {
    MediaItem::new(MediaId::SignIn.to_string(), SIGN_IN_TITLE)
}

/// The item of `folder`. It can be browsed and searched.
pub fn folder_item(folder: Folder) -> MediaItem {
    MediaItem::new(MediaId::Folder(folder).to_string(), folder.title())
        .media_class(folder.media_class())
        .media_type(folder.media_type())
        .browsable()
        .searchable()
}

/// The page of `folder`. Its class is `music`, not the class of its items: the Remote shows a page
/// of the class `album` or `playlist` as the songs of one album or playlist, with numbers in place
/// of the images and with play buttons for the page.
fn folder_page(folder: Folder) -> MediaItem {
    folder_item(folder).media_class(PAGE_CLASS)
}

/// What the `Apple Music` directory lists before the charts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Library {
    /// Nothing: the Apple TV has no Music User Token.
    None,
    /// The six folders of the library.
    Folders,
    /// The item `Library access has expired`: Apple refused the Music User Token.
    SignIn,
}

/// The page `paging` of the `Apple Music` directory, with the number of its items.
pub fn root(library: Library, paging: Paging) -> (MediaItem, u32) {
    let library: Vec<MediaItem> = match library {
        Library::None => Vec::new(),
        Library::Folders => LibraryFolder::VARIANTS
            .iter()
            .map(|f| folder_item(Folder::Library(*f)))
            .collect(),
        Library::SignIn => vec![sign_in()],
    };
    let charts = TopFolder::VARIANTS
        .iter()
        .map(|f| folder_item(Folder::Top(*f)));
    let all: Vec<MediaItem> = library.into_iter().chain(charts).collect();
    let total = all.len() as u32;
    let page = all
        .into_iter()
        .skip(paging.offset())
        .take(paging.limit as usize);
    (directory().items(page), total)
}

/// The page of a library folder or item `media_id` while Apple refuses the Music User Token:
/// the one item `Library access has expired`.
pub fn signed_out(media_id: &str, paging: Paging) -> (MediaItem, u32) {
    let parent = match MediaId::parse(media_id) {
        Some(MediaId::Folder(folder)) => folder_page(folder),
        Some(MediaId::Item { kind, .. }) => MediaItem::new(media_id, ROOT_TITLE)
            .media_class(PAGE_CLASS)
            .media_type(kind.media_class())
            .browsable(),
        _ => directory(),
    };
    let items = (paging.page == 1).then(sign_in);
    (parent.items(items), 1)
}

/// The search result while Apple refuses the Music User Token: the one item
/// `Library access has expired` on page 1.
pub fn signed_out_search(paging: Paging) -> (Vec<MediaItem>, Option<u32>) {
    let items = (paging.page == 1).then(sign_in).into_iter().collect();
    (items, Some(1))
}

/// The storefront of the catalog requests of a [`Session`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Catalog {
    /// Known: learned from the account before, or from the Remote language.
    Known(Storefront),
    /// Ask for the storefront of the account first. When that fails other than with a 401,
    /// use `fallback`, the storefront of the Remote language.
    Ask { fallback: Storefront },
}

/// What Apple answered about the Music User Token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenAnswer {
    Accepted,
    /// Refused with a 403 on a request of this kind, see [`Request::what`].
    Refused(&'static str),
}

/// What the requests of a [`Session`] found about the Music User Token.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Learned {
    /// The last answer about the token.
    pub token: Option<TokenAnswer>,
    /// The storefront of the account of the token.
    pub storefront: Option<Storefront>,
}

/// What a [`Session`] needs, before its deadline starts. A play starts the session of its song
/// read only when the read begins, see [`Self::session`].
#[derive(Debug, Clone)]
pub struct SessionStart {
    pub api: Api,
    pub auth: Auth,
    pub catalog: Catalog,
    /// The name of the Apple TV, for the log lines.
    pub name: String,
}

impl SessionStart {
    /// The session, with the deadline [`api::DEADLINE`] from now.
    pub fn session(self) -> Session {
        let deadline = Instant::now() + api::DEADLINE;
        Session::new(self.api, self.auth, self.catalog, self.name, deadline)
    }
}

/// The requests of one browse, search or song read. They share one deadline.
#[derive(Debug)]
pub struct Session {
    api: Api,
    auth: Auth,
    deadline: Instant,
    catalog: Catalog,
    /// The name of the Apple TV, for the log lines.
    name: String,
    learned: Learned,
}

/// Why a page of Apple Music has no items.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageError {
    /// Apple does not know the item.
    NotFound,
    /// A request failed.
    Failed(Failed),
}

impl From<Failed> for PageError {
    fn from(failed: Failed) -> Self {
        Self::Failed(failed)
    }
}

/// An Apple Music id to browse that needs requests to Apple, with the owned id of an item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Folder(Folder),
    /// An album, a playlist or an artist. A song cannot be browsed.
    Item {
        kind: Kind,
        id: String,
    },
}

/// A search of Apple Music. `Debug` leaves out the search text.
#[derive(Clone, PartialEq, Eq)]
pub struct Query {
    /// The search text, see [`api::search_text`].
    pub text: String,
    /// See [`api::search_kinds`].
    pub kinds: Vec<Kind>,
    /// Search the library: the Apple TV has a Music User Token.
    pub library: bool,
    pub paging: Paging,
}

impl std::fmt::Debug for Query {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Query")
            .field("kinds", &self.kinds)
            .field("library", &self.library)
            .field("paging", &self.paging)
            .finish_non_exhaustive()
    }
}

impl Session {
    /// A session with the tokens of `auth` and the storefront `catalog` of the Apple TV `name`.
    /// Its requests end before `deadline`.
    pub fn new(api: Api, auth: Auth, catalog: Catalog, name: String, deadline: Instant) -> Self {
        Self {
            api,
            auth,
            deadline,
            catalog,
            name,
            learned: Learned::default(),
        }
    }

    /// What the requests found about the Music User Token.
    pub const fn learned(&self) -> Learned {
        self.learned
    }

    /// Send `request`. A 403 on a path of the Music User Token is kept in [`Self::learned`].
    async fn get(&mut self, request: &Request) -> Result<Option<Vec<u8>>, Failed> {
        let result = self.api.get(request, &self.auth, self.deadline).await;
        match &result {
            Ok(_) => debug!("[{}] Apple Music {}: OK", self.name, request.what),
            Err(f) => {
                debug!("[{}] Apple Music: {f}", self.name);
                if f.error == ApiError::UserToken {
                    self.learned.token = Some(TokenAnswer::Refused(f.what));
                }
            }
        }
        result
    }

    /// The body of the answer to `request` of [`api::Shape::Item`]. A 404 is
    /// [`ApiError::NotFound`].
    async fn get_item(&mut self, request: &Request) -> Result<Vec<u8>, Failed> {
        self.get(request).await?.ok_or(Failed {
            what: request.what,
            error: ApiError::NotFound,
        })
    }

    /// Ask for the storefront of the account of the Music User Token. The answer also checks
    /// the token.
    async fn account(&mut self) -> Result<Storefront, Failed> {
        let request = api::account_storefront();
        let body = self.get_item(&request).await?;
        let storefront = api::storefront(&body).map_err(|error| Failed {
            what: request.what,
            error,
        })?;
        self.learned.token = Some(TokenAnswer::Accepted);
        self.learned.storefront = Some(storefront);
        Ok(storefront)
    }

    /// The storefront of the catalog requests, see [`Catalog`]. Only a 401 fails.
    async fn storefront(&mut self) -> Result<Storefront, Failed> {
        let fallback = match self.catalog {
            Catalog::Known(storefront) => return Ok(storefront),
            Catalog::Ask { fallback } => fallback,
        };
        let storefront = match self.account().await {
            Ok(storefront) => storefront,
            Err(f) if f.error == ApiError::DeveloperToken => return Err(f),
            Err(_) => fallback,
        };
        self.catalog = Catalog::Known(storefront);
        Ok(storefront)
    }

    /// The resources of the page `paging` of `list` and the total, see [`Fill`].
    async fn fill(
        &mut self,
        list: List<'_>,
        paging: Paging,
    ) -> Result<(Vec<Resource>, Option<u32>), Failed> {
        let storefront = if list.needs_user_token() {
            Storefront::DEFAULT
        } else {
            self.storefront().await?
        };
        let mut fill = Fill::new(list, paging);
        while let Some((offset, limit)) = fill.next() {
            let request = list.request(storefront, offset, limit);
            match self.get(&request).await? {
                Some(body) => fill.add(api::page(list, &body).map_err(|error| Failed {
                    what: request.what,
                    error,
                })?),
                None => fill.add_empty(),
            }
        }
        Ok(fill.finish())
    }

    /// The body of the answer to the artwork `request`. `None` also when it failed: the items show
    /// without the image, and nothing is learned about the Music User Token.
    async fn artwork_body(&self, request: &Request, deadline: Instant) -> Option<Vec<u8>> {
        match self.api.get(request, &self.auth, deadline).await {
            Ok(body) => body,
            Err(f) => {
                debug!("[{}] Apple Music: {f}", self.name);
                None
            }
        }
    }

    /// Find artwork for the library items of `resources` that Apple gives none for, within
    /// [`ARTWORK_TIME`]: for a playlist the artwork of its first song, for an artist the one of
    /// its artist in the catalog, and for an artist or an album else the one of the same name in
    /// a search of the catalog.
    async fn add_artwork(&self, resources: &mut [Resource]) {
        let deadline = self.deadline.min(Instant::now() + ARTWORK_TIME);
        let artists: Vec<String> = resources
            .iter()
            .filter_map(Resource::without_artwork)
            .filter(|(kind, _)| *kind == Kind::Artist)
            .map(|(_, id)| id.to_owned())
            .collect();
        for ids in artists.chunks(ARTWORK_ARTISTS) {
            let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
            let request = api::library_artists(&ids);
            let Some(body) = self.artwork_body(&request, deadline).await else {
                continue;
            };
            let found: HashMap<String, String> = api::catalog_artwork(&body).into_iter().collect();
            for resource in &mut *resources {
                let url = resource.without_artwork().and_then(|(_, id)| found.get(id));
                if let Some(url) = url.cloned() {
                    resource.set_artwork(url);
                }
            }
        }
        let (Catalog::Known(storefront)
        | Catalog::Ask {
            fallback: storefront,
        }) = self.catalog;
        let reads: Vec<_> = resources
            .iter()
            .enumerate()
            .filter_map(|(i, r)| Some((i, r, r.without_artwork()?)))
            .map(|(i, resource, (kind, id))| async move {
                let url = if kind == Kind::Playlist {
                    let request = List::Children { kind, id }.request(storefront, 0, 1);
                    api::first_artwork(&self.artwork_body(&request, deadline).await?)
                } else {
                    let request = resource.artwork_search(storefront, kind)?;
                    let body = self.artwork_body(&request, deadline).await?;
                    api::found_artwork(&body, resource, kind)
                };
                url.map(|url| (i, url))
            })
            .collect();
        let found: Vec<Option<(usize, String)>> = futures::stream::iter(reads)
            .buffer_unordered(ARTWORK_REQUESTS)
            .collect()
            .await;
        for (i, url) in found.into_iter().flatten() {
            resources[i].set_artwork(url);
        }
    }

    /// The `Apple Music` directory after a check of the Music User Token with Apple. `before`:
    /// what it lists when the check fails other than with a 403 or a 401; the failure is logged.
    pub async fn checked_root(
        &mut self,
        before: Library,
        paging: Paging,
    ) -> Result<(MediaItem, u32), Failed> {
        let library = match self.account().await {
            Ok(_) => Library::Folders,
            Err(f) if f.error == ApiError::UserToken => Library::SignIn,
            Err(f) if f.error == ApiError::DeveloperToken => return Err(f),
            Err(f) => {
                warn!(
                    "[{}] The sign-in to Apple Music was not checked: {f}",
                    self.name
                );
                before
            }
        };
        Ok(root(library, paging))
    }

    /// The page `paging` of `target`, with the total when it is known. A 403 gives the page of
    /// [`signed_out`].
    pub async fn page(
        &mut self,
        target: &Target,
        paging: Paging,
    ) -> Result<(MediaItem, Option<u32>), PageError> {
        match self.target_page(target, paging).await {
            Err(PageError::Failed(Failed {
                error: ApiError::UserToken,
                ..
            })) => {
                let media_id = match target {
                    Target::Folder(folder) => MediaId::Folder(*folder).to_string(),
                    Target::Item { kind, id } => MediaId::Item { kind: *kind, id }.to_string(),
                };
                let (item, total) = signed_out(&media_id, paging);
                Ok((item, Some(total)))
            }
            result => result,
        }
    }

    async fn target_page(
        &mut self,
        target: &Target,
        paging: Paging,
    ) -> Result<(MediaItem, Option<u32>), PageError> {
        match target {
            Target::Folder(folder) => {
                let list = match *folder {
                    Folder::Library(f) => List::Library(f),
                    Folder::Top(f) => List::Chart(f),
                };
                let (mut resources, total) = self.fill(list, paging).await?;
                self.add_artwork(&mut resources).await;
                let items = resources.iter().filter_map(|r| api::media_item(r, None));
                Ok((folder_page(*folder).items(items), total))
            }
            Target::Item { kind, id } => {
                let kind = *kind;
                let storefront = if ids::is_library(id) {
                    Storefront::DEFAULT
                } else {
                    self.storefront().await?
                };
                let request = api::item(storefront, kind, id);
                let body = match self.get_item(&request).await {
                    Err(Failed {
                        error: ApiError::NotFound,
                        ..
                    }) => return Err(PageError::NotFound),
                    result => result?,
                };
                let mut resource = api::item_resource(&body).map_err(|error| Failed {
                    what: request.what,
                    error,
                })?;
                let list = List::Children { kind, id };
                let (mut resources, total) = self.fill(list, paging).await?;
                self.add_artwork(&mut resources).await;
                if let (Kind::Album | Kind::Playlist, Some(first)) = (kind, resources.first()) {
                    resource.take_artwork(first);
                }
                let parent = matches!(kind, Kind::Album | Kind::Playlist).then_some((kind, &**id));
                let items = resources.iter().filter_map(|r| api::media_item(r, parent));
                let media_id = MediaId::Item { kind, id }.to_string();
                Ok((
                    api::browsed_item(&resource, kind, media_id).items(items),
                    total,
                ))
            }
        }
    }

    /// The catalog ids of the songs of the album or playlist `id` of `kind`, in their order, for
    /// a play. It reads pages of [`List::page_size`] items, at most `max` items in all. A 404 ends
    /// the list, also on the first page. Items without a catalog id, for example a song that the
    /// user uploaded or a music video, are left out and counted in a debug line. When the
    /// deadline ends after a page, the songs read so far are the answer. Each other failed
    /// request fails the read.
    pub async fn songs(&mut self, kind: Kind, id: &str, max: usize) -> Result<Vec<u64>, Failed> {
        let list = List::Children { kind, id };
        let storefront = if list.needs_user_token() {
            Storefront::DEFAULT
        } else {
            self.storefront().await?
        };
        let size = list.page_size();
        let mut songs = Vec::with_capacity(size.min(max));
        let mut left_out = 0_usize;
        let mut offset = 0;
        while offset < max {
            let request = list.request(storefront, offset, size.min(max - offset));
            let page = match self.get(&request).await {
                Ok(Some(body)) => api::page(list, &body).map_err(|error| Failed {
                    what: request.what,
                    error,
                })?,
                Ok(None) => break,
                Err(f) if f.error == ApiError::Timeout && !songs.is_empty() => {
                    debug!(
                        "[{}] Apple Music: the time ended after {} songs",
                        self.name,
                        songs.len()
                    );
                    break;
                }
                Err(f) => return Err(f),
            };
            offset += page.resources.len();
            for resource in &page.resources {
                match api::catalog_id(resource).and_then(|id| id.parse().ok()) {
                    Some(song) => songs.push(song),
                    None => left_out += 1,
                }
            }
            if !page.more || page.resources.is_empty() {
                break;
            }
        }
        if left_out > 0 {
            debug!(
                "[{}] Apple Music: {left_out} items without a catalog song id left out",
                self.name
            );
        }
        Ok(songs)
    }

    /// The items of `query` and the total, see [`api::Found::items`]. A 403 in a library
    /// search gives [`signed_out_search`].
    pub async fn search(&mut self, query: &Query) -> Result<(Vec<MediaItem>, Option<u32>), Failed> {
        let scope = if query.library {
            Scope::Library
        } else {
            Scope::Catalog(self.storefront().await?)
        };
        let request = api::search(scope, &query.text, &query.kinds, query.paging);
        match self.get(&request).await {
            Ok(Some(body)) => {
                let mut found =
                    api::search_results(&body, scope, &query.kinds).map_err(|error| Failed {
                        what: request.what,
                        error,
                    })?;
                self.add_artwork(&mut found.resources).await;
                Ok(found.items(query.paging))
            }
            Ok(None) => Ok(api::no_search_results(query.paging)),
            Err(Failed {
                error: ApiError::UserToken,
                ..
            }) => Ok(signed_out_search(query.paging)),
            Err(f) => Err(f),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apple_music::fake::{FakeApple, Reply};
    use crate::apple_music::token::{DeveloperToken, MusicUserToken};
    use crate::test_support::{keep_logs, take_logs};
    use serde_json::{Value, json};

    const US: Storefront = Storefront::DEFAULT;

    fn auth(user: bool) -> Auth {
        Auth {
            developer: DeveloperToken::parse("dev-token").expect("token"),
            user: user.then(|| MusicUserToken::parse("user-token").expect("token")),
        }
    }

    fn session(fake: &FakeApple, user: bool, catalog: Catalog) -> Session {
        // Own limit: the deadline of a browse, which these tests do not reach.
        let deadline = Instant::now() + api::DEADLINE;
        Session::new(fake.api(), auth(user), catalog, "Test".into(), deadline)
    }

    fn to_json(item: &MediaItem) -> Value {
        serde_json::to_value(item).expect("json")
    }

    /// The ids of the items of `media`.
    fn ids(media: &MediaItem) -> Vec<String> {
        to_json(media)["items"].as_array().map_or_default(|items| {
            items
                .iter()
                .map(|i| i["media_id"].as_str().expect("id").to_owned())
                .collect()
        })
    }

    fn album(id: &str) -> Value {
        json!({ "id": id, "type": "albums", "attributes": { "name": format!("Album {id}") } })
    }

    fn song(id: &str) -> Value {
        json!({
            "id": id,
            "type": "songs",
            "attributes": { "name": format!("Song {id}"), "playParams": { "id": id } }
        })
    }

    const CHARTS: [&str; 3] = ["am:top/playlists", "am:top/albums", "am:top/songs"];
    const LIBRARY: [&str; 6] = [
        "am:lib/playlists",
        "am:lib/albums",
        "am:lib/artists",
        "am:lib/songs",
        "am:lib/added",
        "am:lib/played",
    ];

    #[test]
    fn the_apple_music_directory() {
        let (media, total) = root(Library::None, Paging::default());
        assert_eq!(3, total);
        assert_eq!(CHARTS.to_vec(), ids(&media));
        let (media, total) = root(Library::Folders, Paging::default());
        assert_eq!(9, total);
        let all: Vec<&str> = LIBRARY.iter().chain(&CHARTS).copied().collect();
        assert_eq!(all, ids(&media));
        let (media, total) = root(Library::SignIn, Paging::default());
        assert_eq!(4, total);
        assert_eq!(
            vec!["am:signin", CHARTS[0], CHARTS[1], CHARTS[2]],
            ids(&media)
        );
        let (page, total) = root(Library::Folders, Paging::new(2, 5));
        assert_eq!(9, total);
        assert_eq!(all[5..].to_vec(), ids(&page));
        let json = to_json(&media);
        assert_eq!(
            json!({ "media_id": "am:signin", "title": "Library access has expired" }),
            json["items"][0]
        );
        assert_eq!(
            json!({
                "media_id": "am:",
                "title": "Apple Music",
                "media_class": "directory",
                "media_type": "music",
                "can_browse": true,
                "can_search": true
            }),
            to_json(&directory())
        );
    }

    /// The media classes and types of the folders (design D5).
    #[test]
    fn the_classes_of_the_folders() {
        let (media, _) = root(Library::Folders, Paging::new(1, 100));
        let json = to_json(&media);
        let classes: Vec<(&str, &str)> = json["items"]
            .as_array()
            .expect("items")
            .iter()
            .map(|i| {
                assert_eq!(json!(true), i["can_browse"], "{i}");
                assert_eq!(json!(true), i["can_search"], "{i}");
                (
                    i["media_class"].as_str().expect("class"),
                    i["media_type"].as_str().expect("type"),
                )
            })
            .collect();
        assert_eq!(
            vec![
                ("playlist", "playlist"),
                ("album", "album"),
                ("artist", "artist"),
                ("track", "track"),
                ("directory", "music"),
                ("directory", "music"),
                ("playlist", "playlist"),
                ("album", "album"),
                ("track", "track"),
            ],
            classes
        );
    }

    #[test]
    fn signed_out_pages() {
        let (media, total) = signed_out("am:lib/albums", Paging::default());
        assert_eq!(1, total);
        assert_eq!(vec!["am:signin"], ids(&media));
        assert_eq!("am:lib/albums", to_json(&media)["media_id"]);
        let (media, _) = signed_out("am:album:l.1", Paging::default());
        assert_eq!("am:album:l.1", to_json(&media)["media_id"]);
        assert_eq!(vec!["am:signin"], ids(&media));
        let (media, total) = signed_out("am:lib/albums", Paging::new(2, 10));
        assert_eq!(1, total);
        assert_eq!(Vec::<String>::new(), ids(&media));
        assert_eq!(
            (vec![sign_in()], Some(1)),
            signed_out_search(Paging::default())
        );
        assert_eq!((Vec::new(), Some(1)), signed_out_search(Paging::new(2, 10)));
    }

    /// A chart page with the storefront of the session. The chart has more: no total.
    #[tokio::test]
    async fn a_chart_page() {
        let fake = FakeApple::start(|_| {
            let chart = json!({ "data": [album("1"), album("2")], "next": "/more" });
            Reply::Json(200, json!({ "results": { "albums": [chart] } }))
        })
        .await;
        let ch = Storefront::parse("ch");
        let mut session = session(&fake, false, Catalog::Known(ch));
        let target = Target::Folder(Folder::Top(TopFolder::Albums));
        let (media, total) = session
            .page(&target, Paging::new(1, 2))
            .await
            .expect("page");
        assert_eq!(None, total);
        assert_eq!(vec!["am:album:1", "am:album:2"], ids(&media));
        assert_eq!("am:top/albums", to_json(&media)["media_id"]);
        // Not `album`: the Remote would show the albums as numbered songs without images.
        assert_eq!("music", to_json(&media)["media_class"]);
        assert_eq!("album", to_json(&media)["media_type"]);
        assert_eq!(
            vec!["/v1/catalog/ch/charts?types=albums&limit=2&offset=0".to_owned()],
            fake.paths()
        );
        assert_eq!(Learned::default(), session.learned());
    }

    /// An album with its songs, each playable and named by its album, and the total of Apple.
    #[tokio::test]
    async fn an_album_with_its_songs() {
        let fake = FakeApple::start(|path| match path {
            "/v1/catalog/us/albums/7" => Reply::Json(200, json!({ "data": [album("7")] })),
            _ => Reply::Json(
                200,
                json!({ "data": [song("71"), song("72")], "meta": { "total": 12 } }),
            ),
        })
        .await;
        let mut session = session(&fake, false, Catalog::Known(US));
        let target = Target::Item {
            kind: Kind::Album,
            id: "7".into(),
        };
        let (media, total) = session
            .page(&target, Paging::new(1, 2))
            .await
            .expect("page");
        assert_eq!(Some(12), total);
        assert_eq!(vec!["am:album:7/71", "am:album:7/72"], ids(&media));
        let json = to_json(&media);
        assert_eq!("am:album:7", json["media_id"]);
        assert_eq!("Album 7", json["title"]);
        assert_eq!(json!(true), json["can_play"]);
        assert_eq!(json!(true), json["items"][0]["can_play"]);
        assert_eq!(None, json["items"][0].get("can_browse"));
        assert_eq!(
            vec![
                "/v1/catalog/us/albums/7".to_owned(),
                "/v1/catalog/us/albums/7/tracks?limit=2&offset=0".to_owned()
            ],
            fake.paths()
        );
    }

    /// An artist lists its albums. A library artist asks the library.
    #[tokio::test]
    async fn an_artist_lists_its_albums() {
        let fake = FakeApple::start(|path| {
            if path.contains("/albums?") {
                Reply::Json(200, json!({ "data": [album("1")] }))
            } else {
                let artist = json!({ "id": "r.9", "type": "library-artists" });
                Reply::Json(200, json!({ "data": [artist] }))
            }
        })
        .await;
        let mut session = session(&fake, true, Catalog::Known(US));
        let target = Target::Item {
            kind: Kind::Artist,
            id: "r.9".into(),
        };
        let (media, total) = session
            .page(&target, Paging::default())
            .await
            .expect("page");
        assert_eq!(Some(1), total);
        assert_eq!(vec!["am:album:1"], ids(&media));
        assert_eq!("am:artist:r.9", to_json(&media)["media_id"]);
        assert_eq!(
            vec![
                "/v1/me/library/artists/r.9".to_owned(),
                "/v1/me/library/artists/r.9/albums?limit=10&offset=0".to_owned()
            ],
            fake.paths()
        );
    }

    /// Library items without artwork get one: a playlist from its first song, artists from their
    /// artists in the catalog, and else from a search for the same name. A failed request leaves
    /// the item without an image, and says nothing about the token.
    #[tokio::test]
    async fn artwork_of_the_library() {
        let art = |name: &str| json!({ "url": format!("https://a/{name}/{{w}}x{{h}}.jpg") });
        let fake = FakeApple::start(move |path| {
            let item = |id: &str, kind: &str, name: &str| json!({ "id": id, "type": kind, "attributes": { "name": name } });
            let body = match path {
                "/v1/me/library/playlists?limit=10&offset=0" => {
                    let mut own = item("p.3", "library-playlists", "Own");
                    own["attributes"]["artwork"] = art("own");
                    json!({ "data": [
                        item("p.1", "library-playlists", "One"),
                        item("p.2", "library-playlists", "Two"),
                        own,
                    ] })
                }
                "/v1/me/library/playlists/p.1/tracks?limit=1&offset=0" => {
                    let mut song = song("1");
                    song["attributes"]["artwork"] = art("song");
                    json!({ "data": [song] })
                }
                "/v1/me/library/artists?limit=10&offset=0" => json!({ "data": [
                    item("r.1", "library-artists", "Abba"),
                    item("r.2", "library-artists", "Zaz"),
                    item("r.3", "library-artists", "Nobody"),
                ] }),
                "/v1/me/library/artists?ids=r.1,r.2,r.3&include=catalog" => {
                    let mut abba = item("r.1", "library-artists", "Abba");
                    let catalog = json!({ "id": "9", "type": "artists", "attributes": { "artwork": art("abba") } });
                    abba["relationships"] = json!({ "catalog": { "data": [catalog] } });
                    json!({ "data": [abba, item("r.2", "library-artists", "Zaz")] })
                }
                p if p.contains("/search?") => {
                    let mut other = item("7", "artists", "Zazie");
                    other["attributes"]["artwork"] = art("other");
                    let mut zaz = item("8", "artists", "ZAZ");
                    zaz["attributes"]["artwork"] = art("zaz");
                    json!({ "results": { "artists": { "data": [other, zaz] } } })
                }
                _ => return Reply::Status(403),
            };
            Reply::Json(200, body)
        })
        .await;
        let mut session = session(&fake, true, Catalog::Known(US));
        for (folder, images) in [
            (
                LibraryFolder::Playlists,
                [
                    Some("https://a/song/480x480.jpg"),
                    None,
                    Some("https://a/own/480x480.jpg"),
                ],
            ),
            (
                LibraryFolder::Artists,
                [
                    Some("https://a/abba/480x480.jpg"),
                    Some("https://a/zaz/480x480.jpg"),
                    None,
                ],
            ),
        ] {
            let target = Target::Folder(Folder::Library(folder));
            let (media, _) = session
                .page(&target, Paging::default())
                .await
                .expect("page");
            let json = to_json(&media);
            let found: Vec<Option<&str>> = json["items"]
                .as_array()
                .expect("items")
                .iter()
                .map(|i| i.get("thumbnail").and_then(Value::as_str))
                .collect();
            assert_eq!(images.to_vec(), found);
        }
        assert_eq!(None, session.learned().token);
    }

    /// 404 on an item is not found, 404 on a list an empty page with the total before it.
    #[tokio::test]
    async fn not_found() {
        let fake = FakeApple::start(|_| Reply::Status(404)).await;
        let mut session = session(&fake, true, Catalog::Known(US));
        let target = Target::Item {
            kind: Kind::Playlist,
            id: "pl.1".into(),
        };
        let answer = session.page(&target, Paging::default()).await;
        assert_eq!(Err(PageError::NotFound), answer);
        let songs = Target::Folder(Folder::Library(LibraryFolder::Songs));
        let (media, total) = session.page(&songs, Paging::default()).await.expect("page");
        assert_eq!(Some(0), total);
        assert_eq!(Vec::<String>::new(), ids(&media));
        let (_, total) = session
            .page(&songs, Paging::new(3, 10))
            .await
            .expect("page");
        assert_eq!(Some(20), total);
    }

    /// A 403 in the library gives the sign-in item, and marks the token. A 401 fails the page.
    #[tokio::test]
    async fn refused_tokens() {
        let fake = FakeApple::start(|path| {
            if path.starts_with("/v1/me/") {
                Reply::Status(403)
            } else {
                Reply::Status(401)
            }
        })
        .await;
        let mut session = session(&fake, true, Catalog::Known(US));
        let albums = Target::Folder(Folder::Library(LibraryFolder::Albums));
        let (media, total) = session
            .page(&albums, Paging::default())
            .await
            .expect("page");
        assert_eq!(Some(1), total);
        assert_eq!(vec!["am:signin"], ids(&media));
        assert_eq!(
            Some(TokenAnswer::Refused("library albums")),
            session.learned().token
        );
        let album = Target::Item {
            kind: Kind::Album,
            id: "l.1".into(),
        };
        let (media, _) = session.page(&album, Paging::default()).await.expect("page");
        assert_eq!(vec!["am:signin"], ids(&media));
        let charts = Target::Folder(Folder::Top(TopFolder::Songs));
        let answer = session.page(&charts, Paging::default()).await;
        let failed = Failed {
            what: "charts",
            error: ApiError::DeveloperToken,
        };
        assert_eq!(Err(PageError::Failed(failed)), answer);
        assert_eq!(
            "Apple Music did not accept the developer token (charts)",
            failed.to_string()
        );
    }

    /// The storefront of the account comes first, once; it also checks the token. Another
    /// failure than a 401 uses the storefront of the Remote language.
    #[tokio::test]
    async fn the_storefront_of_the_account() {
        let de = Storefront::parse("de");
        for (answer, path, learned) in [
            (
                Reply::Json(
                    200,
                    json!({ "data": [{ "id": "ch", "type": "storefronts" }] }),
                ),
                "/v1/catalog/ch/charts?types=songs&limit=10&offset=0",
                Learned {
                    token: Some(TokenAnswer::Accepted),
                    storefront: Some(Storefront::parse("ch")),
                },
            ),
            (
                Reply::Status(500),
                "/v1/catalog/de/charts?types=songs&limit=10&offset=0",
                Learned::default(),
            ),
            (
                Reply::Status(403),
                "/v1/catalog/de/charts?types=songs&limit=10&offset=0",
                Learned {
                    token: Some(TokenAnswer::Refused("account storefront")),
                    storefront: None,
                },
            ),
        ] {
            let fake = FakeApple::start(move |path| {
                if path == "/v1/me/storefront" {
                    answer.clone()
                } else {
                    Reply::Json(200, json!({ "results": {} }))
                }
            })
            .await;
            let mut session = session(&fake, true, Catalog::Ask { fallback: de });
            let charts = Target::Folder(Folder::Top(TopFolder::Songs));
            session
                .page(&charts, Paging::default())
                .await
                .expect("page");
            session
                .page(&charts, Paging::default())
                .await
                .expect("page");
            assert_eq!(
                vec!["/v1/me/storefront".to_owned(), path.into(), path.into()],
                fake.paths()
            );
            assert_eq!(learned, session.learned());
        }
        let fake = FakeApple::start(|_| Reply::Status(401)).await;
        let mut session = session(&fake, true, Catalog::Ask { fallback: de });
        let charts = Target::Folder(Folder::Top(TopFolder::Songs));
        let answer = session.page(&charts, Paging::default()).await;
        let failed = Failed {
            what: "account storefront",
            error: ApiError::DeveloperToken,
        };
        assert_eq!(Err(PageError::Failed(failed)), answer);
    }

    /// The check of the sign-in for the `Apple Music` directory. A failure other than 403 and
    /// 401 keeps what the directory listed, with a warning.
    #[tokio::test]
    async fn the_check_of_the_sign_in() {
        keep_logs();
        for (answer, before, expected) in [
            (
                Reply::Json(
                    200,
                    json!({ "data": [{ "id": "us", "type": "storefronts" }] }),
                ),
                Library::SignIn,
                Ok(Library::Folders),
            ),
            (Reply::Status(403), Library::Folders, Ok(Library::SignIn)),
            (Reply::Broken, Library::Folders, Ok(Library::Folders)),
            (Reply::Status(500), Library::SignIn, Ok(Library::SignIn)),
            (
                Reply::Status(401),
                Library::Folders,
                Err(ApiError::DeveloperToken),
            ),
        ] {
            let fake = FakeApple::start(move |_| answer.clone()).await;
            let mut session = session(&fake, true, Catalog::Known(US));
            let result = session.checked_root(before, Paging::default()).await;
            let expected = expected
                .map(|library| root(library, Paging::default()))
                .map_err(|error| Failed {
                    what: "account storefront",
                    error,
                });
            assert_eq!(expected, result);
            assert_eq!(vec!["/v1/me/storefront".to_owned()], fake.paths());
        }
        let warnings: Vec<_> = take_logs()
            .into_iter()
            .filter(|(level, _)| *level == log::Level::Warn)
            .map(|(_, line)| line)
            .collect();
        assert_eq!(
            vec![
                "[Test] The sign-in to Apple Music was not checked: Apple Music could not be \
                 reached (account storefront)",
                "[Test] The sign-in to Apple Music was not checked: Apple Music answered 500 \
                 (account storefront)"
            ],
            warnings
        );
    }

    /// Catalog and library searches, a 404 and a refused library search.
    #[tokio::test]
    async fn searches() {
        let fake = FakeApple::start(|path| {
            if path.starts_with("/v1/catalog/us/search") {
                let songs = json!({ "data": [song("5")] });
                Reply::Json(200, json!({ "results": { "songs": songs } }))
            } else if path.contains("term=none") {
                Reply::Status(404)
            } else {
                Reply::Status(403)
            }
        })
        .await;
        let mut session = session(&fake, true, Catalog::Known(US));
        let query = |text: &str, library| Query {
            text: text.into(),
            kinds: vec![Kind::Song],
            library,
            paging: Paging::default(),
        };
        assert!(!format!("{:?}", query("abbey", false)).contains("abbey"));
        let (items, total) = session.search(&query("ab", false)).await.expect("search");
        assert_eq!(Some(1), total);
        assert_eq!("am:song:5", to_json(&items[0])["media_id"]);
        let answer = session.search(&query("none", true)).await;
        assert_eq!(Ok((Vec::new(), Some(0))), answer);
        let answer = session.search(&query("ab", true)).await;
        assert_eq!(Ok(signed_out_search(Paging::default())), answer);
        assert_eq!(
            vec![
                "/v1/catalog/us/search?term=ab&types=songs&limit=10&offset=0".to_owned(),
                "/v1/me/library/search?term=none&types=library-songs&limit=10&offset=0".to_owned(),
                "/v1/me/library/search?term=ab&types=library-songs&limit=10&offset=0".to_owned(),
            ],
            fake.paths()
        );
    }
}
