// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Artwork of the current item: fetch, cache and URL.

use super::ctx::Handler;
use super::{AppleTvActor, Ctx, IntoSpan};
use crate::config_store::fnv1a;
use crate::device::RemoteAddressChanged;
use crate::device::state::{ARTWORK_SIZE, Dirty};
use bytes::Bytes;
use log::{debug, warn};
use ratv::Protocol;
use ratv::mrp::ErrorCodes;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};

/// An artwork fetch over MRP: the state when it started.
struct ArtworkFetch {
    /// Value of [`AppleTvActor::mrp_gen`].
    mrp_gen: u64,
    /// Value of [`AppleTvActor::artwork_seq`].
    seq: u64,
    id: Option<String>,
    /// Item sequence.
    item: u32,
    item_key: u64,
    /// The item has a key, so the image cache can be used for it.
    keyed: bool,
}

impl AppleTvActor {
    /// Stop showing the image of an older item, unless `Snapshot::keep_artwork` keeps it.
    fn clear_older_artwork(&mut self) -> Dirty {
        let dirty = self.s.clear_older_artwork_url();
        if self.s.artwork_url.is_none() {
            self.shown_file = None;
        }
        dirty
    }

    /// Use the artwork URL, or serve the image from a file. The image comes from Companion, or is
    /// fetched over MRP.
    ///
    /// The image is also fetched without an artwork id: some apps send none, but the Apple TV
    /// has the image. It is not fetched for an item without title, subtitle, artist, album,
    /// series name and artwork id.
    ///
    /// Returns [`Dirty::ARTWORK`] if the shown image was cleared here.
    pub(super) fn update_artwork(&mut self, ctx: &mut Ctx<Self>) -> Dirty {
        self.artwork_seq += 1;
        self.artwork_after_mrp = false;
        // No URL means no file is shown: the file before must not pass to this item.
        if self.s.artwork_url.is_none() {
            self.shown_file = None;
        }
        if !self.s.artwork_fetch {
            if let Some(url) = &self.s.artwork_url {
                debug!("[{}] artwork url: {url}", self.cfg.name);
                // A CDN URL is not a file.
                self.shown_file = None;
            }
            return Dirty::NONE;
        }
        let Some(tv) = self.tv.clone().filter(|_| self.s.state.is_some()) else {
            debug!("[{}] no artwork: nothing plays", self.cfg.name);
            return Dirty::NONE;
        };
        let id = self.s.artwork_id.clone();
        let seq = self.artwork_seq;
        let item = self.s.item_seq;
        let item_key = self.s.item_key();
        // Items without title, artist and album share one key: no image from the cache.
        let keyed = self.s.has_item_key();
        if let Some(data) = self.s.artwork_data.clone() {
            debug!("[{}] artwork {id:?} from Companion", self.cfg.name);
            let id = id.unwrap_or_else(|| format!("{:016x}", fnv1a(&data)));
            return self.save_artwork(&id, self.s.artwork_mime, data, (item, item_key));
        }
        // A fetch fails while the app has no player. The image of the item before must not stay.
        if self.s.item_has_no_artwork() {
            debug!(
                "[{}] no artwork: no item metadata and no artwork id",
                self.cfg.name
            );
            self.shown_file = None;
            return self.s.clear_artwork_url();
        }
        if !tv.is_open(Protocol::Mrp) {
            debug!(
                "[{}] artwork {id:?} is fetched when MRP connects",
                self.cfg.name
            );
            return self.wait_for_mrp_artwork(keyed, item, item_key);
        }
        debug!("[{}] fetching artwork {id:?}", self.cfg.name);
        let fetch = ArtworkFetch {
            mrp_gen: self.mrp_gen,
            seq,
            id,
            item,
            item_key,
            keyed,
        };
        // The Apple TV scales the image.
        ctx.spawn(
            async move { tv.artwork(ARTWORK_SIZE, 0).await }.into_span(self),
            move |result, act, _| {
                act.artwork_fetched(fetch, result.map(|a| a.map(|a| (a.data, a.mime_type))));
            },
        );
        Dirty::NONE
    }

    /// Use the result of an artwork fetch: the image data and its MIME type. Not used if MRP
    /// connected again or a newer artwork update came after the start of the fetch. A new handle
    /// that keeps the MRP connection does not stop it.
    fn artwork_fetched(
        &mut self,
        fetch: ArtworkFetch,
        result: Result<Option<(Bytes, Option<String>)>, ratv::Error>,
    ) {
        let ArtworkFetch {
            mrp_gen,
            seq,
            id,
            item,
            item_key,
            keyed,
        } = fetch;
        if self.mrp_gen != mrp_gen || self.artwork_seq != seq {
            return;
        }
        match result {
            Ok(Some((data, mime_type))) => {
                // Without an artwork id, the image data gives a stable file name.
                let id = id.unwrap_or_else(|| format!("{:016x}", fnv1a(&data)));
                let dirty = self.save_artwork(&id, mime_type.as_deref(), data, (item, item_key));
                self.emit(dirty);
            }
            // Some apps drop the image of the same item. Keep it until the item changes.
            Ok(None) if self.s.artwork_item == item && self.s.artwork_url.is_some() => {
                debug!(
                    "[{}] no artwork, keeping the image of this item",
                    self.cfg.name
                );
            }
            Ok(None) if self.s.keep_artwork(item) => {
                debug!(
                    "[{}] no artwork, keeping the image of the short item before {:?}",
                    self.cfg.name, self.s.prev_item_lasted
                );
                self.s.artwork_item = item;
                self.s.artwork_kept = true;
                if let Some(name) = self.shown_file.clone() {
                    self.item_art.remember(item_key, name);
                }
            }
            Ok(None) => {
                if keyed
                    && let Some(name) = self.cached_art(item_key)
                    && self.show_file(name, item)
                {
                    debug!("[{}] no artwork, using the cached image", self.cfg.name);
                    return;
                }
                debug!(
                    "[{}] no artwork for this item, item before lasted {:?}",
                    self.cfg.name, self.s.prev_item_lasted
                );
                self.shown_file = None;
                if self.s.clear_artwork_url().any(Dirty::ARTWORK) {
                    self.emit(Dirty::ARTWORK);
                }
            }
            Err(e) if no_player(&e) => debug!("[{}] no artwork: no app plays", self.cfg.name),
            Err(e) => {
                warn!("[{}] artwork failed: {e}", self.cfg.name);
                let dirty = self.show_cached_or_clear_older(keyed, item, item_key);
                self.emit(dirty);
            }
        }
    }

    /// Fetch the artwork when MRP connects. Until then, the rule of
    /// [`Self::show_cached_or_clear_older`] applies. Returns its result.
    fn wait_for_mrp_artwork(&mut self, keyed: bool, item: u32, item_key: u64) -> Dirty {
        self.artwork_after_mrp = true;
        self.show_cached_or_clear_older(keyed, item, item_key)
    }

    /// The rule while no image can be fetched: show the image seen before for this item, else
    /// stop showing the image of an older item. `item` and `item_key` are the item sequence and
    /// the item key. Items without key get no image from the cache. The image of this item
    /// comes before the image of a short item before (see `Snapshot::keep_artwork`).
    /// Returns [`Dirty::ARTWORK`] if the image was cleared here.
    fn show_cached_or_clear_older(&mut self, keyed: bool, item: u32, item_key: u64) -> Dirty {
        let shown = self.s.artwork_item == item && self.s.artwork_url.is_some();
        if keyed
            && !shown
            && let Some(name) = self.cached_art(item_key)
            && self.show_file(name, item)
        {
            debug!(
                "[{}] showing the image seen before for this item",
                self.cfg.name
            );
            return Dirty::NONE;
        }
        self.clear_older_artwork()
    }

    /// Keep the image and show it. `item` is the item sequence and the item key at fetch time.
    /// Without a URL for the file, the image of an older item is not shown any more. Returns
    /// [`Dirty::ARTWORK`] if it was cleared here.
    fn save_artwork(
        &mut self,
        id: &str,
        mime_type: Option<&str>,
        data: Bytes,
        (item, item_key): (u32, u64),
    ) -> Dirty {
        let name = self.ctx.artwork.save(&self.key, id, mime_type, data);
        self.item_art.remember(item_key, name.clone());
        if self.show_file(name, item) {
            Dirty::NONE
        } else {
            self.clear_older_artwork()
        }
    }

    /// Show a kept artwork file. Returns `false` if there is no local address for the URL.
    #[must_use]
    fn show_file(&mut self, name: Box<str>, item: u32) -> bool {
        let remote = self.ctx.remote_ip();
        if self.http_base.as_ref().is_none_or(|(ip, _)| *ip != remote) {
            self.http_base = self.find_http_base(remote).map(|base| (remote, base));
        }
        let Some((_, base)) = &self.http_base else {
            warn!("[{}] no local address for the artwork URL", self.cfg.name);
            return false;
        };
        let url = format!("{base}/artwork/{}/{name}", self.key);
        debug!("[{}] artwork file: {url}", self.cfg.name);
        self.s.artwork_url = Some(url);
        self.s.artwork_item = item;
        self.s.artwork_kept = false;
        self.shown_file = Some(name);
        self.emit(Dirty::ARTWORK);
        true
    }

    /// The file seen before for the item, if it is still kept.
    fn cached_art(&self, item_key: u64) -> Option<Box<str>> {
        let name = self.item_art.get(item_key)?;
        self.ctx.artwork.touch(&self.key, name).then(|| name.into())
    }

    /// Base URL of the HTTP server. `remote`: local address of the last Remote connection.
    fn find_http_base(&self, remote: Option<IpAddr>) -> Option<String> {
        http_base(
            self.ctx.http_address,
            remote,
            self.cfg.address,
            self.ctx.http_ipv6,
            self.ctx.http_port,
        )
    }
}

/// `true` if the Apple TV answered that no app plays.
const fn no_player(e: &ratv::Error) -> bool {
    const NO_PLAYER: i32 = ErrorCodes::CouldNotFindNowPlayingClient as i32;
    matches!(e.mrp_device_code(), Some(NO_PLAYER))
}

/// Base URL of the HTTP server at `port`. The address is the first of:
/// - `http_address`, the address the server listens on;
/// - `remote`, the local address that the Remote connected to;
/// - the local address on the network of `device`. No packet is sent: connect only selects it.
///
/// A Remote or local address that is unspecified or link-local IPv6 is not used: for link-local,
/// the URL would need the zone of the Remote.
fn http_base(
    http_address: Option<IpAddr>,
    remote: Option<IpAddr>,
    device: Option<IpAddr>,
    ipv6: bool,
    port: u16,
) -> Option<String> {
    let usable = |ip: &IpAddr| {
        !ip.is_unspecified() && !matches!(ip, IpAddr::V6(v6) if v6.is_unicast_link_local())
    };
    let remote = remote.map(|ip| ip.to_canonical()).filter(usable);
    let ip = http_address.or(remote).or_else(|| {
        let device = device?;
        // An IPv6 address only if the server listens on `::`.
        let any = match device {
            IpAddr::V6(_) if ipv6 => IpAddr::V6(Ipv6Addr::UNSPECIFIED),
            _ => IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        };
        let socket = UdpSocket::bind((any, 0)).ok()?;
        socket.connect(SocketAddr::new(device, 9)).ok()?;
        Some(socket.local_addr().ok()?.ip()).filter(usable)
    })?;
    Some(format!("http://{}", SocketAddr::new(ip, port)))
}

impl Handler<RemoteAddressChanged> for AppleTvActor {
    type Result = ();

    /// Show the shown image again with the new address. Without a URL before, use the image
    /// seen before for the item: its URL could not be built.
    fn handle(&mut self, _: RemoteAddressChanged, _: &mut Ctx<Self>) {
        // With a listen address, the URL does not use the Remote address.
        if self.ctx.http_address.is_some() {
            return;
        }
        let shown = self.s.artwork_url.is_some();
        let (name, item, kept) = match &self.shown_file {
            Some(name) if shown => (name.clone(), self.s.artwork_item, self.s.artwork_kept),
            // Like `update_artwork`, but also without a connection, as in the case above: an
            // image from the cache only for a playing item with images that the driver fetches.
            None if !shown
                && self.s.artwork_fetch
                && self.s.state.is_some()
                && self.s.has_item_key() =>
            {
                let Some(name) = self.cached_art(self.s.item_key()) else {
                    return;
                };
                (name, self.s.item_seq, false)
            }
            _ => return,
        };
        if self.show_file(name, item) {
            self.s.artwork_kept = kept;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::DeviceAddr;
    use crate::device::actor::connect::Link;
    use crate::device::actor::tests::{Run, idle_actor, local};
    use crate::device::state::Power;
    use ratv::mrp::PlaybackState;
    use std::time::Duration;

    #[test]
    fn http_base_address() {
        let lo = IpAddr::from([127, 0, 0, 1]);
        let fixed = IpAddr::from([192, 0, 2, 9]);
        let base = |a, d, v6| http_base(a, None, d, v6, 8080);
        assert_eq!(
            Some("http://192.0.2.9:8080".into()),
            base(Some(fixed), Some(lo), false)
        );
        assert_eq!(
            Some("http://127.0.0.1:8080".into()),
            base(None, Some(lo), false)
        );
        assert_eq!(None, base(None, None, false));
        let lo6 = IpAddr::V6(Ipv6Addr::LOCALHOST);
        assert_eq!(None, base(None, Some(lo6), false), "server not on ::");
        // Some test hosts have no IPv6.
        if UdpSocket::bind((lo6, 0)).is_ok() {
            assert_eq!(
                Some("http://[::1]:8080".into()),
                base(None, Some(lo6), true)
            );
        }
    }

    #[test]
    fn http_base_uses_the_remote_address() {
        let fixed = IpAddr::from([192, 0, 2, 9]);
        let remote = IpAddr::from([192, 0, 2, 20]);
        let v6_device = Some(IpAddr::from(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1)));
        let base = |a, r| http_base(a, r, v6_device, false, 8080);
        assert_eq!(
            Some("http://192.0.2.9:8080".into()),
            base(Some(fixed), Some(remote)),
            "listen address first"
        );
        assert_eq!(
            Some("http://192.0.2.20:8080".into()),
            base(None, Some(remote))
        );
        let mapped = IpAddr::V6(Ipv4Addr::new(192, 0, 2, 20).to_ipv6_mapped());
        assert_eq!(
            Some("http://192.0.2.20:8080".into()),
            base(None, Some(mapped))
        );
        let link_local = IpAddr::from(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1));
        // IPv6 device with the server on 0.0.0.0: no local address is found.
        assert_eq!(None, base(None, Some(link_local)), "link-local is skipped");
        assert_eq!(None, base(None, Some(IpAddr::from([0, 0, 0, 0]))));
        let global6 = IpAddr::from(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 0x20));
        assert_eq!(
            Some("http://[2001:db8::20]:8080".into()),
            base(None, Some(global6))
        );
    }

    /// A new item: build the artwork URL with the cached base and send the image.
    #[tokio::test]
    async fn alloc_artwork_url() {
        local(async {
            let actor = idle_actor("alloc-artwork", Some(IpAddr::from([192, 0, 2, 9])));
            let allocs = actor
                .send(Run(|act: &mut AppleTvActor| {
                    act.s.power = Power::On;
                    act.s.state = Some(PlaybackState::Playing);
                    let save = |act: &AppleTvActor, id: &str| {
                        act.ctx.artwork.save(
                            &act.key,
                            id,
                            Some("image/png"),
                            Bytes::from_static(b"png"),
                        )
                    };
                    let first = save(act, "art1");
                    assert!(act.show_file(first, 1));
                    let second = save(act, "art2");
                    let path = format!("/artwork/{}/{second}", act.key);
                    // The names are made before the measure: the actor keeps the shown name.
                    let mut names = vec![second; crate::util::alloc_count::RUNS as usize + 1];
                    let mut item = 1;
                    let allocs = crate::util::alloc_count::measure(|| {
                        item += 1;
                        let name = names.pop().expect("name");
                        assert!(act.show_file(name, item));
                    })
                    .1;
                    let url = act.s.artwork_url.as_deref().expect("url");
                    assert!(
                        url.starts_with("http://192.0.2.9:0/") && url.ends_with(&path),
                        "{url}"
                    );
                    allocs
                }))
                .await
                .expect("send");
            // The URL, and the attributes and the event of the image.
            assert!(allocs.blocks <= 9 && allocs.bytes <= 1320, "{allocs:?}");
        })
        .await;
    }

    #[tokio::test]
    async fn cached_image_is_shown_until_mrp_connects() {
        local(async {
            let actor = idle_actor("art-wait", Some(IpAddr::from([127, 0, 0, 1])));
            let url = actor
                .send(Run(|act: &mut AppleTvActor| {
                    act.s.title = Some("Movie".into());
                    act.s.item_seq = 2;
                    let key = act.s.item_key();
                    let name =
                        act.ctx
                            .artwork
                            .save(&act.key, "art", Some("image/png"), Bytes::new());
                    act.item_art.remember(key, name);
                    // The image of a short item before is shown. The image of this item comes first.
                    act.s.artwork_url = Some("http://old".into());
                    act.s.artwork_item = 1;
                    act.s.prev_item_lasted = Some(Duration::from_millis(500));
                    assert!(act.s.keep_artwork(2));
                    assert_eq!(Dirty::NONE, act.wait_for_mrp_artwork(true, 2, key));
                    assert!(act.artwork_after_mrp);
                    assert_eq!(2, act.s.artwork_item);
                    assert!(!act.s.artwork_kept);
                    assert!(act.shown_file.is_some());
                    act.s.artwork_url.clone()
                }))
                .await
                .expect("send");
            let url = url.expect("cached image");
            assert!(url.starts_with("http://127.0.0.1:0/artwork/"), "{url}");

            let (no_key, not_kept, shown) = actor
                .send(Run(|act: &mut AppleTvActor| {
                    let key = act.s.item_key();
                    let mut run = |keyed, item_key, url: &str, artwork_item| {
                        act.s.artwork_url = Some(url.into());
                        act.s.artwork_item = artwork_item;
                        act.s.item_seq = 3;
                        let dirty = act.wait_for_mrp_artwork(keyed, 3, item_key);
                        assert!(act.artwork_after_mrp);
                        (dirty, act.s.artwork_url.clone())
                    };
                    (
                        // An item without key gets no image from the cache.
                        run(false, key, "http://old", 1),
                        // No image is kept for the item.
                        run(true, key ^ 1, "http://old", 1),
                        // The item shows an image already.
                        run(true, key, "http://this", 3),
                    )
                }))
                .await
                .expect("send");
            assert_eq!((Dirty::ARTWORK, None), no_key);
            assert_eq!((Dirty::ARTWORK, None), not_kept);
            assert_eq!((Dirty::NONE, Some("http://this".into())), shown);
        })
        .await;
    }

    /// Companion joins during an artwork fetch: the new handle keeps MRP, so the image is used.
    /// After a new MRP connection the result of an older fetch is not used.
    #[tokio::test]
    async fn artwork_fetch_goes_on_when_companion_joins() {
        local(async {
            let actor = idle_actor("art-join", Some(IpAddr::from([127, 0, 0, 1])));
            let (joined, reconnected) = actor
                .send(Run(|act: &mut AppleTvActor| {
                    let fetch = |act: &AppleTvActor| ArtworkFetch {
                        mrp_gen: act.mrp_gen,
                        seq: act.artwork_seq,
                        id: Some("art".into()),
                        item: act.s.item_seq,
                        item_key: act.s.item_key(),
                        keyed: true,
                    };
                    let image = || Ok(Some((Bytes::from_static(b"png"), Some("image/png".into()))));
                    act.s.title = Some("Movie".into());
                    act.s.item_seq = 2;
                    let running = fetch(act);
                    let generation = act.generation;
                    let link = Link::Missing {
                        added: "Companion",
                        keep_companion: false,
                        keep_mrp: true,
                    };
                    assert_eq!(generation + 1, act.count_handle(link, true));
                    act.artwork_fetched(running, image());
                    let joined = act.s.artwork_url.take();

                    let running = fetch(act);
                    let link = Link::New {
                        via: "test",
                        join: None,
                    };
                    act.count_handle(link, true);
                    act.artwork_fetched(running, image());
                    (joined, act.s.artwork_url.clone())
                }))
                .await
                .expect("send");
            let joined = joined.expect("image used");
            assert!(
                joined.starts_with("http://127.0.0.1:0/artwork/"),
                "{joined}"
            );
            assert_eq!(None, reconnected, "older MRP connection");
        })
        .await;
    }

    /// An MRP device error with `code` (1 to 127), as decoded from an answer of the Apple TV.
    fn device_error(code: u8) -> ratv::Error {
        // Field 4 (error code) as varint.
        let env = ratv::mrp::Envelope::decode(Bytes::copy_from_slice(&[0x20, code]));
        env.expect("decode").error().expect("device error").into()
    }

    #[test]
    fn no_player_is_device_code_35() {
        assert!(no_player(&device_error(35)));
        assert!(!no_player(&device_error(6)));
        assert!(!no_player(&ratv::Error::Closed));
    }

    /// The answer that no app plays keeps the shown image and its URL, also where an answer
    /// without image clears both.
    #[tokio::test]
    async fn no_player_answer_keeps_the_image() {
        local(async {
            let actor = idle_actor("art-no-player", None);
            let (kept, cleared) = actor
                .send(Run(|act: &mut AppleTvActor| {
                    let mut run = |result| {
                        act.s.artwork_url = Some("http://shown".into());
                        act.shown_file = Some("art.png".into());
                        // The image belongs to an older item, and no rule keeps it.
                        act.s.item_seq = 2;
                        act.s.artwork_item = 1;
                        assert_eq!(None, act.s.prev_item_lasted);
                        let fetch = ArtworkFetch {
                            mrp_gen: act.mrp_gen,
                            seq: act.artwork_seq,
                            id: None,
                            item: act.s.item_seq,
                            item_key: act.s.item_key(),
                            keyed: true,
                        };
                        assert_eq!(None, act.cached_art(fetch.item_key));
                        act.artwork_fetched(fetch, result);
                        (act.s.artwork_url.clone(), act.shown_file.clone())
                    };
                    (run(Err(device_error(35))), run(Ok(None)))
                }))
                .await
                .expect("send");
            assert_eq!((Some("http://shown".into()), Some("art.png".into())), kept);
            assert_eq!((None, None), cleared);
        })
        .await;
    }

    /// A failed fetch shows the image seen before for this item.
    #[tokio::test]
    async fn fetch_error_shows_the_cached_image() {
        local(async {
            let actor = idle_actor("art-error-cache", Some(IpAddr::from([127, 0, 0, 1])));
            let (name, url, shown) = actor
                .send(Run(|act: &mut AppleTvActor| {
                    act.s.title = Some("Movie".into());
                    act.s.item_seq = 2;
                    let key = act.s.item_key();
                    let name =
                        act.ctx
                            .artwork
                            .save(&act.key, "art", Some("image/png"), Bytes::new());
                    act.item_art.remember(key, name.clone());
                    act.s.artwork_url = Some("http://old".into());
                    act.shown_file = Some("old.png".into());
                    act.s.artwork_item = 1;
                    let fetch = ArtworkFetch {
                        mrp_gen: act.mrp_gen,
                        seq: act.artwork_seq,
                        id: None,
                        item: 2,
                        item_key: key,
                        keyed: true,
                    };
                    act.artwork_fetched(fetch, Err(ratv::Error::Closed));
                    (name, act.s.artwork_url.clone(), act.shown_file.clone())
                }))
                .await
                .expect("send");
            let url = url.expect("cached image shown");
            assert!(url.ends_with(&*name), "{url}");
            assert_eq!(Some(name), shown);
        })
        .await;
    }

    /// A failed fetch without an image seen before clears the image of an older item and keeps
    /// the image of this item.
    #[tokio::test]
    async fn fetch_error_clears_the_older_image() {
        local(async {
            let actor = idle_actor("art-error", None);
            let (older, same) = actor
                .send(Run(|act: &mut AppleTvActor| {
                    let mut run = |artwork_item| {
                        act.s.artwork_url = Some("http://shown".into());
                        act.shown_file = Some("art.png".into());
                        act.s.item_seq = 2;
                        act.s.artwork_item = artwork_item;
                        assert_eq!(None, act.s.prev_item_lasted);
                        let fetch = ArtworkFetch {
                            mrp_gen: act.mrp_gen,
                            seq: act.artwork_seq,
                            id: None,
                            item: act.s.item_seq,
                            item_key: act.s.item_key(),
                            keyed: true,
                        };
                        assert_eq!(None, act.cached_art(fetch.item_key));
                        act.artwork_fetched(fetch, Err(ratv::Error::Closed));
                        (act.s.artwork_url.clone(), act.shown_file.clone())
                    };
                    (run(1), run(2))
                }))
                .await
                .expect("send");
            assert_eq!((None, None), older);
            assert_eq!((Some("http://shown".into()), Some("art.png".into())), same);
        })
        .await;
    }

    #[tokio::test]
    async fn cached_image_without_url_clears_the_older_image() {
        local(async {
            let actor = idle_actor("art-no-url", None);
            let (dirty, url) = actor
                .send(Run(|act: &mut AppleTvActor| {
                    // No local address for the artwork URL.
                    act.cfg.address = None;
                    act.s.title = Some("Movie".into());
                    act.s.item_seq = 2;
                    let key = act.s.item_key();
                    let name =
                        act.ctx
                            .artwork
                            .save(&act.key, "art", Some("image/png"), Bytes::new());
                    act.item_art.remember(key, name);
                    act.s.artwork_url = Some("http://old".into());
                    act.s.artwork_item = 1;
                    let dirty = act.wait_for_mrp_artwork(true, 2, key);
                    assert!(act.artwork_after_mrp);
                    (dirty, act.s.artwork_url.clone())
                }))
                .await
                .expect("send");
            assert_eq!((Dirty::ARTWORK, None), (dirty, url));

            let (older, current) = actor
                .send(Run(|act: &mut AppleTvActor| {
                    let mut run = |url: &str, artwork_item| {
                        act.s.artwork_url = Some(url.into());
                        act.s.artwork_item = artwork_item;
                        let dirty = act.save_artwork("art", None, Bytes::new(), (2, 7));
                        (dirty, act.s.artwork_url.clone())
                    };
                    (
                        // An image of an older item is cleared.
                        run("http://old", 1),
                        // A CDN URL of this item stays.
                        run("https://cdn", 2),
                    )
                }))
                .await
                .expect("send");
            assert_eq!((Dirty::ARTWORK, None), older);
            assert_eq!((Dirty::NONE, Some("https://cdn".into())), current);
        })
        .await;
    }

    #[tokio::test]
    async fn new_remote_address_rebuilds_the_artwork_url() {
        local(async {
            let actor = idle_actor("art-remote", None);
            let url = |actor: &DeviceAddr| {
                actor.send(Run(|act: &mut AppleTvActor| act.s.artwork_url.clone()))
            };
            actor
                .send(Run(|act: &mut AppleTvActor| {
                    act.cfg.address = None;
                    act.s.state = Some(PlaybackState::Playing);
                    act.s.artwork_fetch = true;
                    act.s.title = Some("Movie".into());
                    act.s.item_seq = 1;
                    let key = act.s.item_key();
                    let name =
                        act.ctx
                            .artwork
                            .save(&act.key, "art", Some("image/png"), Bytes::new());
                    act.item_art.remember(key, name.clone());
                    // No address yet: the image could not be shown.
                    assert!(!act.show_file(name, 1));
                    assert!(act.ctx.set_remote_ip(IpAddr::from([192, 0, 2, 20])));
                }))
                .await
                .expect("send");
            actor.send(RemoteAddressChanged).await.expect("send");
            let first = url(&actor)
                .await
                .expect("send")
                .expect("cached image shown");
            assert!(first.starts_with("http://192.0.2.20:0/artwork/"), "{first}");

            actor
                .send(Run(|act: &mut AppleTvActor| {
                    // The shown image keeps its item and its kept flag.
                    act.s.artwork_item = 0;
                    act.s.artwork_kept = true;
                    assert!(act.ctx.set_remote_ip(IpAddr::from([192, 0, 2, 21])));
                }))
                .await
                .expect("send");
            actor.send(RemoteAddressChanged).await.expect("send");
            let (second, item, kept) = actor
                .send(Run(|act: &mut AppleTvActor| {
                    let s = &act.s;
                    (s.artwork_url.clone(), s.artwork_item, s.artwork_kept)
                }))
                .await
                .expect("send");
            let second = second.expect("image");
            assert!(
                second.starts_with("http://192.0.2.21:0/artwork/"),
                "{second}"
            );
            assert_eq!((0, true), (item, kept));

            // A device URL is not a file of the driver: it stays.
            actor
                .send(Run(|act: &mut AppleTvActor| {
                    act.shown_file = None;
                    act.s.artwork_url = Some("https://cdn.example/a.jpg".into());
                    assert!(act.ctx.set_remote_ip(IpAddr::from([192, 0, 2, 22])));
                }))
                .await
                .expect("send");
            actor.send(RemoteAddressChanged).await.expect("send");
            let cdn = url(&actor).await.expect("send");
            assert_eq!(Some("https://cdn.example/a.jpg".into()), cdn);

            // An IPv4 address that comes as IPv6 is stored as IPv4.
            actor
                .send(Run(|act: &mut AppleTvActor| {
                    let mapped = |ip: Ipv4Addr| IpAddr::V6(ip.to_ipv6_mapped());
                    let lan = Ipv4Addr::new(192, 0, 2, 23);
                    assert!(act.ctx.set_remote_ip(mapped(lan)));
                    assert_eq!(Some(IpAddr::V4(lan)), act.ctx.remote_ip());
                    assert!(!act.ctx.set_remote_ip(IpAddr::V4(lan)), "same address");
                    assert!(
                        !act.ctx.set_remote_ip(mapped(Ipv4Addr::LOCALHOST)),
                        "loopback"
                    );
                }))
                .await
                .expect("send");
        })
        .await;
    }

    #[tokio::test]
    async fn listen_address_ignores_the_remote_address() {
        local(async {
            let actor = idle_actor("art-listen", Some(IpAddr::from([192, 0, 2, 9])));
            let url = actor
                .send(Run(|act: &mut AppleTvActor| {
                    let name =
                        act.ctx
                            .artwork
                            .save(&act.key, "art", Some("image/png"), Bytes::new());
                    assert!(act.show_file(name, 1));
                    assert!(act.ctx.set_remote_ip(IpAddr::from([192, 0, 2, 20])));
                    act.s.artwork_url.clone()
                }))
                .await
                .expect("send");
            actor.send(RemoteAddressChanged).await.expect("send");
            let after = actor
                .send(Run(|act: &mut AppleTvActor| act.s.artwork_url.clone()))
                .await
                .expect("send");
            assert_eq!(url, after);
            let url = url.expect("image");
            assert!(url.starts_with("http://192.0.2.9:0/artwork/"), "{url}");
        })
        .await;
    }
}
