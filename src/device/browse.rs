// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Media browsing: the installed apps and the Up Next queue.

use crate::device::state::Snapshot;
use crate::errors::ServiceError;
use crate::logging::RemoteText;
use uc_api::intg::ws::BrowseMediaResponseMsgData;
use uc_api::model::{Pagination, Paging};
use uc_api::{BrowseMediaItem, MediaClass};

/// Media id prefix of an app. The rest is the bundle id.
pub const APP_PREFIX: &str = "app:";
/// Media id prefix of an Up Next item. The rest is the stable queue item id.
pub const QUEUE_PREFIX: &str = "queue:";

const ROOT: &str = "root";
const APPS: &str = "apps";
const UP_NEXT: &str = "up_next";

/// Largest page size: the upper limit of the Remote API.
const MAX_LIMIT: u32 = 100;

/// Browse one level. A page below 1 counts as page 1. The page size is kept in 1 to
/// [`MAX_LIMIT`].
pub fn browse(
    s: &Snapshot,
    media_id: Option<&str>,
    paging: &Paging,
) -> Result<BrowseMediaResponseMsgData, ServiceError> {
    // `Paging::offset` is not used: it wraps for page 0, and without a limit it counts 1 item
    // for each page.
    let page = paging.page().max(1);
    let page_size = paging.limit().clamp(1, MAX_LIMIT);
    let limit = page_size as usize;
    let offset = ((page - 1) as usize).saturating_mul(limit);
    let (mut root, count, items) = match media_id.unwrap_or(ROOT) {
        ROOT | "" => {
            let items = [
                directory(APPS, "Apps", MediaClass::App),
                directory(UP_NEXT, "Up Next", MediaClass::Playlist),
            ];
            let count = items.len();
            (
                directory(ROOT, "Apple TV", MediaClass::Directory),
                count,
                items.into_iter().skip(offset).take(limit).collect(),
            )
        }
        APPS => {
            let items = s
                .apps
                .iter()
                .skip(offset)
                .take(limit)
                .map(|a| BrowseMediaItem {
                    can_play: Some(true),
                    ..item(
                        format!("{APP_PREFIX}{}", a.bundle_id),
                        a.name.clone(),
                        MediaClass::App,
                    )
                })
                .collect();
            (
                directory(APPS, "Apps", MediaClass::App),
                s.apps.len(),
                items,
            )
        }
        UP_NEXT => {
            let playable = s.up_next.iter().filter_map(|q| Some((q.id.as_deref()?, q)));
            let count = playable.clone().count();
            let items = playable
                .skip(offset)
                .take(limit)
                .map(|(id, q)| BrowseMediaItem {
                    artist: q.artist.clone().filter(|a| !a.is_empty()),
                    duration: q.duration.map(|d| d.max(0.0).round() as u32),
                    can_play: Some(true),
                    ..item(
                        format!("{QUEUE_PREFIX}{id}"),
                        q.title
                            .clone()
                            .filter(|t| !t.is_empty())
                            .unwrap_or_else(|| "Unknown".into()),
                        MediaClass::Track,
                    )
                })
                .collect();
            (
                directory(UP_NEXT, "Up Next", MediaClass::Playlist),
                count,
                items,
            )
        }
        other => {
            return Err(ServiceError::NotFound(format!(
                "Unknown media_id: {}",
                RemoteText(other)
            )));
        }
    };
    root.items = Some(items);
    Ok(BrowseMediaResponseMsgData {
        media: Some(root),
        pagination: Pagination::new(count as u32, page_size, page),
    })
}

fn directory(id: &str, title: &str, class: MediaClass) -> BrowseMediaItem {
    BrowseMediaItem {
        can_browse: Some(true),
        ..item(id.into(), title.into(), class)
    }
}

const fn item(media_id: String, title: String, class: MediaClass) -> BrowseMediaItem {
    BrowseMediaItem {
        media_id,
        title,
        subtitle: None,
        artist: None,
        album: None,
        media_class: Some(class),
        media_type: None,
        can_browse: None,
        can_play: None,
        can_search: None,
        thumbnail: None,
        duration: None,
        items: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::state::AppInfo;
    use ratv::mrp::QueueItem;

    #[test]
    fn browse_root_and_apps() {
        let s = Snapshot {
            apps: (0..15)
                .map(|i| AppInfo {
                    bundle_id: format!("id{i}"),
                    name: format!("App {i}"),
                })
                .collect(),
            ..Snapshot::default()
        };
        let root = browse(&s, None, &Paging::default()).expect("ok");
        assert_eq!(2, root.media.expect("media").items.expect("items").len());

        let page = browse(&s, Some(APPS), &Paging::new(2, 10)).expect("ok");
        let items = page.media.expect("media").items.expect("items");
        assert_eq!(5, items.len());
        assert_eq!("app:id10", items[0].media_id);
        assert_eq!(Some(15), page.pagination.count);
        assert!(browse(&s, Some("x"), &Paging::default()).is_err());
    }

    #[test]
    fn paging_edges() {
        let s = Snapshot {
            apps: (0..150)
                .map(|i| AppInfo {
                    bundle_id: format!("id{i}"),
                    name: format!("App {i}"),
                })
                .collect(),
            ..Snapshot::default()
        };
        // Page and limit, then the first id, the item count, and the limit and page of the
        // answer.
        for (page, limit, first, len, out_limit, out_page) in [
            // Without a limit, a page has 10 items.
            (Some(2), None, Some("app:id10"), 10, 10, 2),
            (None, None, Some("app:id0"), 10, 10, 1),
            // Page 0 counts as page 1.
            (Some(0), Some(10), Some("app:id0"), 10, 10, 1),
            // The limit is kept in 1 to 100.
            (Some(1), Some(0), Some("app:id0"), 1, 1, 1),
            (Some(2), Some(u32::MAX), Some("app:id100"), 50, 100, 2),
            // A page after the last one is empty.
            (Some(u32::MAX), Some(u32::MAX), None, 0, 100, u32::MAX),
            (Some(16), Some(10), None, 0, 10, 16),
        ] {
            let what = format!("page {page:?}, limit {limit:?}");
            let answer = browse(&s, Some(APPS), &Paging::new(page, limit)).expect("ok");
            let items = answer.media.expect("media").items.expect("items");
            assert_eq!(len, items.len(), "{what}");
            assert_eq!(first, items.first().map(|i| i.media_id.as_str()), "{what}");
            assert_eq!(Some(150), answer.pagination.count, "{what}");
            assert_eq!(out_limit, answer.pagination.limit, "{what}");
            assert_eq!(out_page, answer.pagination.page, "{what}");
        }
    }

    #[test]
    fn up_next_needs_ids() {
        let mut a = QueueItem::default();
        a.id = Some("1".into());
        a.title = Some("Song".into());
        let s = Snapshot {
            up_next: vec![QueueItem::default(), a],
            ..Snapshot::default()
        };
        let page = browse(&s, Some(UP_NEXT), &Paging::default()).expect("ok");
        let items = page.media.expect("media").items.expect("items");
        assert_eq!(1, items.len());
        assert_eq!("queue:1", items[0].media_id);
    }

    // The `#[proptest]` macro writes paths that the lint finds too long.
    #[allow(unused_qualifications)]
    mod props {
        use super::super::{APPS, MAX_LIMIT, ROOT, UP_NEXT, browse};
        use crate::device::state::{AppInfo, Snapshot};
        use proptest::prelude::*;
        use ratv::mrp::QueueItem;
        use test_strategy::proptest;
        use uc_api::model::Paging;

        /// A page or a limit: none, small values, the edge values, or any value.
        fn number() -> impl Strategy<Value = Option<u32>> {
            prop_oneof![
                Just(None),
                (0u32..5).prop_map(Some),
                Just(Some(MAX_LIMIT)),
                Just(Some(u32::MAX)),
                any::<u32>().prop_map(Some),
            ]
        }

        /// Any page and limit on each level: no panic, the page and the limit of the answer are
        /// in their ranges, and the answer has the items of that page.
        #[proptest]
        fn paging_never_panics(
            #[strategy(number())] page: Option<u32>,
            #[strategy(number())] limit: Option<u32>,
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
            let answer = browse(&s, Some(level), &Paging::new(page, limit)).expect("ok");
            let items = answer.media.expect("media").items.expect("items");
            let p = answer.pagination;
            prop_assert!((1..=MAX_LIMIT).contains(&p.limit));
            prop_assert!(p.page >= 1);
            prop_assert_eq!(Some(count as u32), p.count);
            let offset = (u64::from(p.page) - 1) * u64::from(p.limit);
            let expected = (count as u64)
                .saturating_sub(offset)
                .min(u64::from(p.limit));
            prop_assert_eq!(expected, items.len() as u64);
        }
    }
}
