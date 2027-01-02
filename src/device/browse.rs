// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Media browsing: the installed apps and the Up Next queue. The top level also lists the
//! `Apple Music` directory while Apple Music is on; its pages come from `crate::apple_music`.

use crate::device::state::Snapshot;
use crate::errors::ServiceError;
use crate::logging::RemoteText;
use ucr_integration::media::{BrowseResult, MediaItem, Paging};

/// Media id prefix of an app. The rest is the bundle id.
pub const APP_PREFIX: &str = "app:";
/// Media id prefix of an Up Next item. The rest is the stable queue item id.
pub const QUEUE_PREFIX: &str = "queue:";

const ROOT: &str = "root";
const APPS: &str = "apps";
const UP_NEXT: &str = "up_next";

/// Browse one level: the item `media_id` with the items of the page that `paging` asks for, and
/// the number of its items. No `media_id`, or an empty one, is the top level. With `apple_music`,
/// the top level also has the `Apple Music` directory. The library checks the paging: the page is
/// 1 or more, the limit is 1 to 100.
pub fn browse(
    s: &Snapshot,
    media_id: Option<&str>,
    paging: Paging,
    apple_music: bool,
) -> Result<BrowseResult, ServiceError> {
    let (media, total) = page(s, media_id, paging, apple_music)?;
    Ok(BrowseResult::new(media).total(total))
}

/// Returns `true` for the id of a folder of this module: the top level, the apps or Up Next.
pub fn is_folder(media_id: &str) -> bool {
    matches!(media_id, ROOT | "" | APPS | UP_NEXT)
}

/// The item of [`browse`] with the items of the page, and the number of its items.
fn page(
    s: &Snapshot,
    media_id: Option<&str>,
    paging: Paging,
    apple_music: bool,
) -> Result<(MediaItem, u32), ServiceError> {
    let offset = paging.offset();
    let limit = paging.limit as usize;
    let (root, count, items): (MediaItem, usize, Vec<MediaItem>) = match media_id.unwrap_or(ROOT) {
        ROOT | "" => {
            let items = [
                Some(directory(APPS, "Apps", "app")),
                Some(directory(UP_NEXT, "Up Next", "playlist")),
                apple_music.then(crate::apple_music::browse::directory),
            ];
            let count = items.iter().flatten().count();
            (
                directory(ROOT, "Apple TV", "directory"),
                count,
                items
                    .into_iter()
                    .flatten()
                    .skip(offset)
                    .take(limit)
                    .collect(),
            )
        }
        APPS => {
            let items = s
                .apps
                .iter()
                .skip(offset)
                .take(limit)
                .map(|a| {
                    MediaItem::new(format!("{APP_PREFIX}{}", a.bundle_id), a.name.as_str())
                        .media_class("app")
                        .playable()
                })
                .collect();
            (directory(APPS, "Apps", "app"), s.apps.len(), items)
        }
        UP_NEXT => {
            let playable = s.up_next.iter().filter_map(|q| Some((q.id.as_deref()?, q)));
            let count = playable.clone().count();
            let items = playable
                .skip(offset)
                .take(limit)
                .map(|(id, q)| {
                    let title = q.title.as_deref().filter(|t| !t.is_empty());
                    let mut item =
                        MediaItem::new(format!("{QUEUE_PREFIX}{id}"), title.unwrap_or("Unknown"))
                            .media_class("track")
                            .playable();
                    if let Some(artist) = q.artist.as_deref() {
                        item = item.artist(artist);
                    }
                    if let Some(duration) = q.duration {
                        item = item.duration(duration.max(0.0).round() as u32);
                    }
                    item
                })
                .collect();
            (directory(UP_NEXT, "Up Next", "playlist"), count, items)
        }
        other => {
            return Err(ServiceError::NotFound(format!(
                "Unknown media_id: {}",
                RemoteText(other)
            )));
        }
    };
    Ok((root.items(items), u32::try_from(count).unwrap_or(u32::MAX)))
}

/// An item that can be browsed.
fn directory(id: &str, title: &str, class: &str) -> MediaItem {
    MediaItem::new(id, title).media_class(class).browsable()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::state::AppInfo;
    use ratv::mrp::QueueItem;
    use serde_json::{Value, json};

    /// The item of a page as JSON, with the number of items.
    fn page_json(
        s: &Snapshot,
        media_id: Option<&str>,
        paging: Paging,
        apple_music: bool,
    ) -> (Value, u32) {
        let (media, total) = page(s, media_id, paging, apple_music).expect("ok");
        (serde_json::to_value(media).expect("json"), total)
    }

    /// The ids of the items of a page.
    fn ids(media: &Value) -> Vec<&str> {
        media["items"]
            .as_array()
            .expect("items")
            .iter()
            .map(|i| i["media_id"].as_str().expect("id"))
            .collect()
    }

    fn apps(n: usize) -> Snapshot {
        Snapshot {
            apps: (0..n)
                .map(|i| AppInfo {
                    bundle_id: format!("id{i}"),
                    name: format!("App {i}"),
                })
                .collect(),
            ..Snapshot::default()
        }
    }

    #[test]
    fn browse_root_and_apps() {
        let s = apps(15);
        let (root, total) = page_json(&s, None, Paging::default(), false);
        assert_eq!(2, total);
        assert_eq!(
            json!({
                "media_id": "root",
                "title": "Apple TV",
                "media_class": "directory",
                "can_browse": true,
                "items": [
                    { "media_id": "apps", "title": "Apps", "media_class": "app", "can_browse": true },
                    {
                        "media_id": "up_next",
                        "title": "Up Next",
                        "media_class": "playlist",
                        "can_browse": true
                    },
                ],
            }),
            root
        );
        assert_eq!(root, page_json(&s, Some(""), Paging::default(), false).0);

        let (apps, total) = page_json(&s, Some(APPS), Paging::new(2, 10), false);
        assert_eq!(15, total);
        assert_eq!(
            vec!["app:id10", "app:id11", "app:id12", "app:id13", "app:id14"],
            ids(&apps)
        );
        assert_eq!(
            json!({ "media_id": "app:id10", "title": "App 10", "media_class": "app", "can_play": true }),
            apps["items"][0]
        );
        assert!(matches!(
            browse(&s, Some("x"), Paging::default(), false),
            Err(ServiceError::NotFound(_))
        ));
    }

    /// With Apple Music on, the top level ends with the `Apple Music` directory, which can be
    /// browsed and searched.
    #[test]
    fn the_root_with_apple_music() {
        let s = apps(1);
        let (root, total) = page_json(&s, None, Paging::default(), true);
        assert_eq!(3, total);
        assert_eq!(vec!["apps", "up_next", "am:"], ids(&root));
        assert_eq!(
            json!({
                "media_id": "am:",
                "title": "Apple Music",
                "media_class": "directory",
                "media_type": "music",
                "can_browse": true,
                "can_search": true
            }),
            root["items"][2]
        );
        let (second, total) = page_json(&s, None, Paging::new(2, 2), true);
        assert_eq!(3, total);
        assert_eq!(vec!["am:"], ids(&second));
        assert!(is_folder("root") && is_folder("") && is_folder("apps") && is_folder("up_next"));
        assert!(!is_folder("am:") && !is_folder("movies"));
    }

    /// The page and limit that the library gives: the page starts at its offset, a page after
    /// the last one is empty, and the total is the number of all items.
    #[test]
    fn paging_edges() {
        let s = apps(150);
        // Page and limit, then the first id and the item count.
        for (page, limit, first, len) in [
            (1, 10, Some("app:id0"), 10),
            (2, 100, Some("app:id100"), 50),
            (16, 10, None, 0),
            (u32::MAX, 100, None, 0),
        ] {
            let what = format!("page {page}, limit {limit}");
            let (media, total) = page_json(&s, Some(APPS), Paging::new(page, limit), false);
            let ids = ids(&media);
            assert_eq!(len, ids.len(), "{what}");
            assert_eq!(first, ids.first().copied(), "{what}");
            assert_eq!(150, total, "{what}");
        }
    }

    #[test]
    fn up_next_needs_ids() {
        let mut a = QueueItem::default();
        a.id = Some("1".into());
        a.title = Some("Song".into());
        a.artist = Some("Band".into());
        a.duration = Some(61.6);
        let mut b = QueueItem::default();
        b.id = Some("2".into());
        b.artist = Some(String::new());
        b.duration = Some(-1.0);
        let s = Snapshot {
            up_next: vec![QueueItem::default(), a, b],
            ..Snapshot::default()
        };
        let (media, total) = page_json(&s, Some(UP_NEXT), Paging::default(), false);
        assert_eq!(2, total);
        assert_eq!(
            json!([
                {
                    "media_id": "queue:1",
                    "title": "Song",
                    "artist": "Band",
                    "media_class": "track",
                    "can_play": true,
                    "duration": 62
                },
                {
                    "media_id": "queue:2",
                    "title": "Unknown",
                    // The driver passes an empty artist on; the library leaves it out when it
                    // sends the item.
                    "artist": "",
                    "media_class": "track",
                    "can_play": true,
                    "duration": 0
                },
            ]),
            media["items"]
        );
    }

    #[allow(
        unused_qualifications,
        reason = "the `#[proptest]` macro writes full paths that the lint finds not needed"
    )]
    mod props {
        use super::super::{APPS, ROOT, UP_NEXT, page};
        use crate::device::state::{AppInfo, Snapshot};
        use proptest::prelude::*;
        use ratv::mrp::QueueItem;
        use test_strategy::proptest;
        use ucr_integration::media::Paging;

        /// A page: small values, the largest value, or any value. Page 0, which the library
        /// refuses, checks that there is no panic.
        fn page_number() -> impl Strategy<Value = u32> {
            prop_oneof![0u32..5, Just(u32::MAX), any::<u32>()]
        }

        /// A limit: the library gives 1 to 100. 0 and the largest value, which the library does
        /// not give, check that there is no panic.
        fn limit() -> impl Strategy<Value = u32> {
            prop_oneof![0u32..5, Just(100), 1u32..=100, Just(u32::MAX)]
        }

        /// Any page and limit, on each level: no panic, the total is the number of all items, and
        /// the answer has the number of items of that page.
        #[proptest]
        fn paging_never_panics(
            #[strategy(page_number())] number: u32,
            #[strategy(limit())] limit: u32,
            #[strategy(0usize..130)] apps: usize,
            #[strategy(0usize..130)] queue: usize,
            #[strategy(prop::sample::select(&[ROOT, APPS, UP_NEXT][..]))] level: &'static str,
        ) {
            let s = Snapshot {
                apps: (0..apps)
                    .map(|i| AppInfo {
                        bundle_id: format!("id{i}"),
                        name: format!("App {i}"),
                    })
                    .collect(),
                up_next: (0..queue)
                    .map(|i| {
                        let mut item = QueueItem::default();
                        item.id = Some(i.to_string());
                        item
                    })
                    .collect(),
                ..Snapshot::default()
            };
            let count = match level {
                ROOT => 2,
                APPS => apps,
                _ => queue,
            };
            let (media, total) =
                page(&s, Some(level), Paging::new(number, limit), false).expect("ok");
            prop_assert_eq!(count as u32, total);
            let media = serde_json::to_value(media).expect("json");
            let items = media["items"].as_array().expect("items");
            let offset = u64::from(number.saturating_sub(1)) * u64::from(limit);
            let expected = (count as u64).saturating_sub(offset).min(u64::from(limit));
            prop_assert_eq!(expected, items.len() as u64);
        }
    }
}
