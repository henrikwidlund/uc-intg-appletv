// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Artwork of the current item: fetch, load into the artwork store, and the shown image.

use super::{AppleTvActor, Ctx, IntoSpan};
use crate::device::state::{ARTWORK_SIZE, Dirty, ShownArtwork};
use bytes::Bytes;
use log::{debug, warn};
use ratv::Protocol;
use ratv::mrp::ErrorCodes;
use ucr_integration::artwork::{Artwork, ArtworkError, ArtworkSource};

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
    /// The item has a key, so the image seen before for the item can be used.
    keyed: bool,
}

/// A load of an image into the artwork store: the state when it started.
struct ArtworkLoad {
    /// Value of [`AppleTvActor::artwork_seq`].
    seq: u64,
    /// Item sequence.
    item: u32,
    item_key: u64,
    /// The item has a key, so the image seen before for the item can be used.
    keyed: bool,
}

/// The fetch of the image of the current item over MRP.
///
/// - Any state becomes `Idle` with an artwork update that needs no fetch, and `Fetching` becomes
///   `Idle` with a result that is used: an image, no image, or an error of the request.
/// - An artwork update that needs a fetch gives `Fetching` if the fetch can start, else
///   `WaitsForMrp`.
/// - `WaitsForMrp` becomes `Fetching` when the fetch can start: at a connect with MRP, when the
///   first MRP now playing value is used, or at the end of the first state wait.
/// - `Fetching` becomes `WaitsForMrp` when MRP is not connected and the connection stays open, when
///   the result says that the connection closed, when a newer MRP connection is open and the fetch
///   cannot start over it, and when the whole connection closes.
/// - `Fetching` becomes `Fetching` over the current MRP connection when a newer MRP connection is
///   open and the fetch can start over it.
///
/// While the device is connected, `AppleTvActor::artwork_waits` alone sets `WaitsForMrp`,
/// and it applies the rule for a waiting item (`AppleTvActor::wait_for_mrp_artwork`). So a
/// waiting item never shows the image of the item before through `ArtworkHold::Loading`:
/// that hold lives only while a fetch or a load runs. Two exceptions: when the whole
/// connection closes, the state changes and the shown image and its hold stay, until a
/// step of the next connect applies the rule or starts the fetch. And after the answer
/// that no app plays, the state is `Idle` and the hold stays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ArtworkFetchState {
    /// No fetch runs and none is needed.
    Idle,
    /// A fetch runs over the MRP connection with this [`AppleTvActor::mrp_gen`]. The state
    /// stays if the item changes with no artwork update: the result is not used then. The
    /// next artwork update or a closed MRP connection ends it.
    Fetching { mrp_gen: u64 },
    /// The item needs a fetch that did not start. `closed` is the [`AppleTvActor::mrp_gen`]
    /// of a connection that a fetch found closed: no fetch starts over this connection.
    WaitsForMrp { closed: Option<u64> },
}

/// What [`AppleTvActor::fetch_artwork_if_wanted`] does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FetchStep {
    /// Nothing: no fetch is needed, or it runs.
    None,
    /// The fetch must wait for MRP or for the first MRP now playing value.
    Wait,
    /// Start the fetch.
    Start,
}

impl AppleTvActor {
    /// Use the artwork URL, or show the image from the artwork store. The image comes from
    /// Companion, or is fetched over MRP.
    ///
    /// The image is also fetched without an artwork id: some apps send none, but the Apple TV
    /// has the image. It is not fetched for an item without title, subtitle, artist, album,
    /// series name and artwork id.
    ///
    /// The snapshot sets the hold of a new item (`ArtworkHold::Loading`). It ends here if no
    /// fetch and no load starts, else with the result. The answer that no app plays keeps
    /// the hold.
    ///
    /// Returns [`Dirty::ARTWORK`] for a change that the caller must send. An image seen
    /// before for the item is sent here.
    pub(super) fn update_artwork(&mut self, ctx: &mut Ctx<Self>) -> Dirty {
        self.artwork_seq += 1;
        self.artwork_state = ArtworkFetchState::Idle;
        if !self.s.artwork_fetch {
            if let Some(ShownArtwork::Url(url)) = self.s.item_artwork() {
                debug!("[{}] artwork url: {url}", self.cfg.name);
            }
            return self.s.end_artwork_hold();
        }
        if self.tv.is_none() || self.s.state.is_none() {
            debug!("[{}] no artwork: nothing plays", self.cfg.name);
            return self.s.end_artwork_hold();
        }
        if let Some(data) = self.s.artwork_data.clone() {
            let id = self.s.artwork_id.clone();
            debug!("[{}] artwork {id:?} from Companion", self.cfg.name);
            let load = ArtworkLoad {
                seq: self.artwork_seq,
                item: self.s.item_seq,
                item_key: self.s.item_key(),
                keyed: self.s.has_item_key(),
            };
            self.load_companion_artwork(ctx, load, id, data);
            return Dirty::NONE;
        }
        // A fetch fails while the app has no player. The image of the item before must not stay.
        if self.s.item_has_no_artwork() {
            debug!(
                "[{}] no artwork: no item metadata and no artwork id",
                self.cfg.name
            );
            return self.s.clear_artwork();
        }
        self.fetch_or_wait(ctx, None)
    }

    /// True if the result of async artwork work is for the current item and no newer artwork
    /// update came: `seq` and `item` are the values of `artwork_seq` and `item_seq` at its
    /// start. Every callback of async artwork work must call this first and stop if it is
    /// false: the newer item or update has its own fetch and hold.
    const fn is_current(&self, seq: u64, item: u32) -> bool {
        self.artwork_seq == seq && self.s.item_seq == item
    }

    /// The whole connection closed: a running fetch is asked for again when MRP connects. An
    /// item that waits for MRP goes on waiting. The shown image and its hold stay until a step
    /// of the next connect. [`Self::fetch_artwork_if_wanted`] starts the fetch if it can.
    /// [`Self::artwork_connected`] and [`Self::artwork_mrp_lost`] start the fetch or apply the
    /// rule for a waiting item.
    pub(super) const fn artwork_connection_closed(&mut self) {
        if matches!(self.artwork_state, ArtworkFetchState::Fetching { .. }) {
            self.artwork_state = ArtworkFetchState::WaitsForMrp { closed: None };
        }
    }

    /// MRP is not connected and the connection stays open: an item that needs a fetch waits
    /// for MRP, and the rule of [`Self::wait_for_mrp_artwork`] applies. Returns
    /// [`Dirty::ARTWORK`] for a change that the caller must send. An image seen before for
    /// the item is sent here.
    #[must_use]
    pub(super) fn artwork_mrp_lost(&mut self) -> Dirty {
        let closed = match self.artwork_state {
            ArtworkFetchState::Idle => return Dirty::NONE,
            ArtworkFetchState::Fetching { .. } => None,
            ArtworkFetchState::WaitsForMrp { closed } => closed,
        };
        self.artwork_waits(closed)
    }

    /// The step of a connect for the artwork: an item that needs a fetch gets it now, else
    /// the rule of [`Self::wait_for_mrp_artwork`] applies. A fetch that runs over the current
    /// MRP connection goes on. Returns [`Dirty::ARTWORK`] for a change that the caller must
    /// send. An image seen before for the item is sent here.
    #[must_use]
    pub(super) fn artwork_connected(&mut self, ctx: &mut Ctx<Self>) -> Dirty {
        let closed = match self.artwork_state {
            ArtworkFetchState::Idle => return Dirty::NONE,
            ArtworkFetchState::Fetching { mrp_gen } if mrp_gen == self.mrp_gen => {
                return Dirty::NONE;
            }
            ArtworkFetchState::Fetching { .. } => None,
            ArtworkFetchState::WaitsForMrp { closed } => closed,
        };
        self.fetch_or_wait(ctx, closed)
    }

    /// The item waits for its fetch. While the device is connected, this is the only place
    /// that sets `WaitsForMrp`, and it applies the rule of [`Self::wait_for_mrp_artwork`].
    /// `closed` is the value for the state. A second call for the same item sends nothing.
    /// Returns [`Dirty::ARTWORK`] for a change that the caller must send. An image seen
    /// before for the item is sent here.
    #[must_use]
    fn artwork_waits(&mut self, closed: Option<u64>) -> Dirty {
        self.artwork_state = ArtworkFetchState::WaitsForMrp { closed };
        self.wait_for_mrp_artwork(self.s.has_item_key(), self.s.item_key())
    }

    /// The item needs a fetch: start it if it can start, else the item waits, see
    /// [`Self::artwork_waits`]. `closed` is the [`Self::mrp_gen`] of a connection that a fetch
    /// found closed. Returns [`Dirty::ARTWORK`] for a change that the caller must send.
    #[must_use]
    fn fetch_or_wait(&mut self, ctx: &mut Ctx<Self>, closed: Option<u64>) -> Dirty {
        let waits = ArtworkFetchState::WaitsForMrp { closed };
        if self.fetch_step_from(waits, self.mrp_open()) == FetchStep::Start
            && self.start_artwork_fetch(ctx)
        {
            Dirty::NONE
        } else {
            self.artwork_waits(closed)
        }
    }

    /// True if MRP is open in the handle.
    fn mrp_open(&self) -> bool {
        self.tv.as_ref().is_some_and(|tv| tv.is_open(Protocol::Mrp))
    }

    /// True if the image of the current item must be fetched over MRP: an image is wanted,
    /// something plays, Companion sent no image data, and the item has metadata or an
    /// artwork id.
    fn needs_artwork_fetch(&self) -> bool {
        self.s.artwork_fetch
            && self.s.state.is_some()
            && self.s.artwork_data.is_none()
            && !self.s.item_has_no_artwork()
    }

    /// [`Self::fetch_step_from`] for the current state.
    fn artwork_fetch_step(&self, mrp_open: bool) -> FetchStep {
        self.fetch_step_from(self.artwork_state, mrp_open)
    }

    /// Decide if a fetch can start from `state`. `mrp_open` tells if MRP is open in the
    /// handle. A fetch starts only from `WaitsForMrp`, or from `Fetching` over an MRP
    /// connection from before, and not over a connection that a fetch found closed.
    fn fetch_step_from(&self, state: ArtworkFetchState, mrp_open: bool) -> FetchStep {
        let closed = match state {
            ArtworkFetchState::WaitsForMrp { closed } => closed,
            ArtworkFetchState::Fetching { mrp_gen } if mrp_gen != self.mrp_gen => None,
            ArtworkFetchState::Idle | ArtworkFetchState::Fetching { .. } => {
                return FetchStep::None;
            }
        };
        if !self.needs_artwork_fetch() {
            FetchStep::None
        } else if mrp_open && !self.mrp_first && closed != Some(self.mrp_gen) {
            FetchStep::Start
        } else {
            FetchStep::Wait
        }
    }

    /// Start the fetch of the image of the current item if it waits for one, MRP is open and
    /// the first MRP now playing value is known, see [`Self::fetch_step_from`]. A fetch over
    /// an MRP connection from before that cannot start again waits, see
    /// [`Self::artwork_waits`]. Returns [`Dirty::ARTWORK`] for a change that the caller must
    /// send. An image seen before for the item is sent here.
    #[must_use]
    pub(super) fn fetch_artwork_if_wanted(&mut self, ctx: &mut Ctx<Self>) -> Dirty {
        let step = self.artwork_fetch_step(self.mrp_open());
        let started = step == FetchStep::Start && self.start_artwork_fetch(ctx);
        if step != FetchStep::None
            && !started
            && matches!(self.artwork_state, ArtworkFetchState::Fetching { .. })
        {
            self.artwork_waits(None)
        } else {
            Dirty::NONE
        }
    }

    /// Start a fetch of the image of the current item. The only place that starts a fetch.
    /// A start needs the step `Start` of [`Self::fetch_step_from`]. That step comes for an
    /// artwork update, from `WaitsForMrp`, or from `Fetching` over an MRP connection from
    /// before. At most one fetch starts for each item, artwork update and MRP connection.
    /// The item, its key and the artwork id are read here, at the start.
    ///
    /// Returns `false` without a handle: no fetch started.
    fn start_artwork_fetch(&mut self, ctx: &mut Ctx<Self>) -> bool {
        let Some(tv) = self.tv.clone() else {
            return false;
        };
        let fetch = ArtworkFetch {
            mrp_gen: self.mrp_gen,
            seq: self.artwork_seq,
            id: self.s.artwork_id.clone(),
            item: self.s.item_seq,
            item_key: self.s.item_key(),
            // Items without title, artist and album share one key: they get no image seen
            // before for the item.
            keyed: self.s.has_item_key(),
        };
        debug!("[{}] fetching artwork {:?}", self.cfg.name, fetch.id);
        self.artwork_state = ArtworkFetchState::Fetching {
            mrp_gen: fetch.mrp_gen,
        };
        // The Apple TV scales the image.
        ctx.spawn(
            async move { tv.artwork(ARTWORK_SIZE, 0).await }.into_span(self),
            move |result, act, ctx| {
                act.artwork_fetched(ctx, fetch, result.map(|a| a.map(|a| a.data)));
            },
        );
        true
    }

    /// Use the result of an artwork fetch: the image data. See [`Self::is_current`]. Only the
    /// result of the fetch that [`Self::artwork_state`] names is used. A new handle that
    /// keeps the MRP connection does not stop the fetch.
    ///
    /// A result over an MRP connection from before, and an error that says that the
    /// connection closed, are no artwork failures: the item waits for MRP, and the artwork
    /// is fetched again over another MRP connection. Any other error starts no new fetch.
    fn artwork_fetched(
        &mut self,
        ctx: &mut Ctx<Self>,
        fetch: ArtworkFetch,
        result: Result<Option<Bytes>, ratv::Error>,
    ) {
        let ArtworkFetch {
            mrp_gen,
            seq,
            id,
            item,
            item_key,
            keyed,
        } = fetch;
        if !self.is_current(seq, item)
            || self.artwork_state != (ArtworkFetchState::Fetching { mrp_gen })
        {
            return;
        }
        let closed = result.as_ref().is_err_and(ratv::Error::is_closed);
        if closed || self.mrp_gen != mrp_gen {
            let dirty = self.fetch_or_wait(ctx, closed.then_some(mrp_gen));
            self.emit(dirty);
            return;
        }
        self.artwork_state = ArtworkFetchState::Idle;
        match result {
            Ok(Some(data)) => {
                let load = ArtworkLoad {
                    seq,
                    item,
                    item_key,
                    keyed,
                };
                self.load_artwork(ctx, load, id, data);
            }
            // Some apps drop the image of the same item. Keep it until the item changes.
            Ok(None) if self.s.item_artwork().is_some() => {
                debug!(
                    "[{}] no artwork, keeping the image of this item",
                    self.cfg.name
                );
            }
            Ok(None) if self.s.keep_artwork() => {
                debug!(
                    "[{}] no artwork, keeping the image of the short item before {:?}",
                    self.cfg.name, self.s.prev_item_lasted
                );
                let dirty = self.s.keep_short_item_artwork();
                // An image seen before for this item stays remembered.
                if let Some(ShownArtwork::Image(image)) = self.s.shown_artwork()
                    && self.item_art.get(item_key).is_none()
                {
                    self.item_art.remember(item_key, image.clone());
                }
                self.emit(dirty);
            }
            Ok(None) => {
                if self.show_cached(keyed, item_key) {
                    debug!("[{}] no artwork, using the cached image", self.cfg.name);
                    return;
                }
                debug!(
                    "[{}] no artwork for this item, item before lasted {:?}",
                    self.cfg.name, self.s.prev_item_lasted
                );
                let dirty = self.s.clear_artwork();
                self.emit(dirty);
            }
            // The hold of the item stays: the shown image stays.
            Err(e) if no_player(&e) => debug!("[{}] no artwork: no app plays", self.cfg.name),
            Err(e) => {
                warn!("[{}] artwork failed: {e}", self.cfg.name);
                let dirty = self.show_cached_or_none(keyed, item_key);
                self.emit(dirty);
            }
        }
    }

    /// Load the image that Companion sent for the item. The image seen before for this item
    /// shows with its title. Else the shown image stays until the load ends.
    fn load_companion_artwork(
        &mut self,
        ctx: &mut Ctx<Self>,
        load: ArtworkLoad,
        id: Option<String>,
        data: Bytes,
    ) {
        let (keyed, item_key) = (load.keyed, load.item_key);
        self.load_artwork(ctx, load, id, data);
        self.show_cached(keyed, item_key);
    }

    /// The rule for an item that waits for its fetch (`ArtworkFetchState::WaitsForMrp`). Until
    /// the fetch, the item counts as an item without an image, in the order of a fetch that
    /// finds no image: an image of this item stays, else the image of a short item before
    /// (see `Snapshot::keep_artwork`) shows, else the image seen before for this item, else
    /// none. The image of the short item is not remembered for this item: the fetch can still
    /// find an image. `item_key` is the item key. Returns [`Dirty::ARTWORK`] for a change that
    /// the caller must send. An image seen before for the item is sent here.
    #[must_use]
    fn wait_for_mrp_artwork(&mut self, keyed: bool, item_key: u64) -> Dirty {
        if self.mrp_first {
            debug!(
                "[{}] artwork is fetched after the first MRP value",
                self.cfg.name
            );
        } else {
            let id = &self.s.artwork_id;
            debug!(
                "[{}] artwork {id:?} is fetched when MRP connects",
                self.cfg.name
            );
        }
        if !self.s.keep_artwork() && self.show_cached(keyed, item_key) {
            Dirty::NONE
        } else {
            self.s.keep_short_item_artwork()
        }
    }

    /// The rule after a failed fetch or load: show the image seen before for this item, else
    /// end the hold, so that no image of an older item shows. An image of this item stays.
    /// `item_key` is the item key. Returns [`Dirty::ARTWORK`] if the image was cleared here.
    #[must_use]
    fn show_cached_or_none(&mut self, keyed: bool, item_key: u64) -> Dirty {
        if self.show_cached(keyed, item_key) {
            Dirty::NONE
        } else {
            self.s.end_artwork_hold()
        }
    }

    /// Show the image seen before for this item, unless the item has an image already.
    /// Items without key get no image seen before for the item. Returns `true` if it was
    /// shown here.
    fn show_cached(&mut self, keyed: bool, item_key: u64) -> bool {
        if keyed
            && self.s.item_artwork().is_none()
            && let Some(image) = self.item_art.get(item_key).cloned()
        {
            debug!(
                "[{}] showing the image seen before for this item",
                self.cfg.name
            );
            self.show_image(image);
            return true;
        }
        false
    }

    /// Load the image into the artwork store of the device, which scales and keeps it. Then
    /// [`Self::artwork_loaded`] shows it. The artwork id names the image, so the same id gives
    /// the kept image and the same URL. Without an id, the library names the image by its data.
    fn load_artwork(
        &self,
        ctx: &mut Ctx<Self>,
        load: ArtworkLoad,
        id: Option<String>,
        data: Bytes,
    ) {
        let source = ArtworkSource::from(data);
        let source = match id {
            Some(id) => source.with_key(id),
            None => source,
        };
        let art = self.art.clone();
        ctx.spawn(
            async move { art.load(source).await }.into_span(self),
            move |result, act, _| act.artwork_loaded(load, result),
        );
    }

    /// Remember and show a loaded image. Not used if a newer artwork update came or the item
    /// changed after the start of the load: the image belongs to an older item. An image that
    /// the library cannot read (for example HEIC), or that is too large to send in the message
    /// when the cache cannot keep it, is not shown: the rule of [`Self::show_cached_or_none`]
    /// applies. A load that the removal of the device or the stop of the driver ended is no
    /// failure: the hold ends, and no image seen before is shown here.
    fn artwork_loaded(&mut self, load: ArtworkLoad, result: Result<Artwork, ArtworkError>) {
        let ArtworkLoad {
            seq,
            item,
            item_key,
            keyed,
        } = load;
        if !self.is_current(seq, item) {
            return;
        }
        match result {
            Ok(image) => {
                self.item_art.remember(item_key, image.clone());
                self.show_image(image);
            }
            Err(ArtworkError::Cleared) => {
                debug!(
                    "[{}] artwork load ended: the store was cleared",
                    self.cfg.name
                );
                let dirty = self.s.end_artwork_hold();
                self.emit(dirty);
            }
            Err(e) => {
                warn!("[{}] artwork failed: {e}", self.cfg.name);
                let dirty = self.show_cached_or_none(keyed, item_key);
                self.emit(dirty);
            }
        }
    }

    /// Show an image of the artwork store as the image of the current item. Nothing is sent
    /// if this image shows already.
    fn show_image(&mut self, image: Artwork) {
        debug!("[{}] artwork image: {image:?}", self.cfg.name);
        let dirty = self.s.show_artwork(ShownArtwork::Image(image));
        self.emit(dirty);
    }
}

/// `true` if the Apple TV answered that no app plays.
const fn no_player(e: &ratv::Error) -> bool {
    const NO_PLAYER: i32 = ErrorCodes::CouldNotFindNowPlayingClient as i32;
    matches!(e.mrp_device_code(), Some(NO_PLAYER))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::DeviceEvent;
    use crate::device::actor::connect::Link;
    use crate::device::actor::tests::{Run, RunCtx, idle_actor, idle_actor_with, local};
    use crate::device::state::{ArtworkHold, Cover, Power};
    use crate::test_support::{PNG, artwork, until_async};
    use ratv::mrp::PlaybackState;
    use std::time::Duration;
    use tokio::sync::mpsc;

    /// The fetch that starts now for the current item.
    fn fetch_now(act: &mut AppleTvActor, id: Option<&str>) -> ArtworkFetch {
        act.artwork_state = ArtworkFetchState::Fetching {
            mrp_gen: act.mrp_gen,
        };
        ArtworkFetch {
            mrp_gen: act.mrp_gen,
            seq: act.artwork_seq,
            id: id.map(Into::into),
            item: act.s.item_seq,
            item_key: act.s.item_key(),
            keyed: true,
        }
    }

    /// The load that starts now for the current item.
    fn load_now(act: &AppleTvActor) -> ArtworkLoad {
        ArtworkLoad {
            seq: act.artwork_seq,
            item: act.s.item_seq,
            item_key: act.s.item_key(),
            keyed: true,
        }
    }

    /// Item `item` with the title "Movie" plays.
    fn play(act: &mut AppleTvActor, item: u32) {
        act.s.state = Some(PlaybackState::Playing);
        act.s.title = Some("Movie".into());
        act.s.item_seq = item;
    }

    /// Item `item` plays and shows the image `image` of the item before, with the hold of a
    /// load that runs.
    fn play_with_older(act: &mut AppleTvActor, item: u32, image: impl Into<ShownArtwork>) {
        play(act, item);
        act.s.cover = Cover::of(image, item - 1).with_hold(item, ArtworkHold::Loading);
    }

    /// The image to send, when the actor has handled the messages before.
    async fn shown(actor: &crate::device::DeviceAddr) -> Option<ShownArtwork> {
        let read = Run(|act: &mut AppleTvActor| act.s.shown_artwork().cloned());
        actor.send(read).await.expect("send")
    }

    /// A new item: show an image of the artwork store.
    #[tokio::test]
    async fn alloc_show_artwork() {
        local(async {
            let actor = idle_actor("alloc-artwork");
            let image = artwork("art").await;
            let allocs = actor
                .send(Run(move |act: &mut AppleTvActor| {
                    act.s.power = Power::On;
                    play(act, 1);
                    let allocs = crate::util::alloc_count::measure(|| {
                        act.s.item_seq += 1;
                        act.show_image(image.clone());
                    })
                    .1;
                    assert_eq!(Some(&ShownArtwork::Image(image)), act.s.shown_artwork());
                    allocs
                }))
                .await
                .expect("send");
            // The attributes and the event of the image.
            assert!(allocs.blocks <= 6 && allocs.bytes <= 900, "{allocs:?}");
        })
        .await;
    }

    #[tokio::test]
    async fn cached_image_is_shown_until_mrp_connects() {
        local(async {
            let actor = idle_actor("art-wait");
            let image = artwork("art").await;
            let seen = image.clone();
            let shown = actor
                .send(Run(move |act: &mut AppleTvActor| {
                    play(act, 2);
                    let key = act.s.item_key();
                    act.item_art.remember(key, seen);
                    // The item before was long, so its image does not stay.
                    act.s.cover = Cover::of("http://old", 1);
                    act.s.prev_item_lasted = Some(Duration::from_millis(60_000));
                    assert!(!act.s.keep_artwork());
                    assert_eq!(Dirty::NONE, act.wait_for_mrp_artwork(true, key));
                    assert_eq!(None, act.s.artwork_hold());
                    (
                        act.s.item_artwork().cloned(),
                        act.s.shown_artwork().cloned(),
                    )
                }))
                .await
                .expect("send");
            let image = Some(ShownArtwork::Image(image));
            assert_eq!((image.clone(), image), shown, "cached image");

            let (no_key, not_kept, short, own) = actor
                .send(Run(|act: &mut AppleTvActor| {
                    let key = act.s.item_key();
                    let mut run = |keyed, item_key, cover: Cover, lasted| {
                        act.s.item_seq = 3;
                        act.s.cover = cover;
                        act.s.prev_item_lasted = Some(Duration::from_millis(lasted));
                        let dirty = act.wait_for_mrp_artwork(keyed, item_key);
                        (dirty, act.s.shown_artwork().cloned(), act.s.artwork_hold())
                    };
                    let held = || Cover::of("http://old", 2).with_hold(3, ArtworkHold::Loading);
                    (
                        // An item without key gets no image from the cache.
                        run(false, key, held(), 60_000),
                        // No image is kept for the item.
                        run(true, key ^ 1, held(), 60_000),
                        // The item before was short.
                        run(true, key ^ 1, held(), 500),
                        // The item has an image already.
                        run(true, key, Cover::of("http://this", 3), 60_000),
                    )
                }))
                .await
                .expect("send");
            assert_eq!((Dirty::ARTWORK, None, None), no_key);
            assert_eq!((Dirty::ARTWORK, None, None), not_kept);
            let old = Some("http://old".into());
            assert_eq!((Dirty::NONE, old, Some(ArtworkHold::ShortItem)), short);
            assert_eq!((Dirty::NONE, Some("http://this".into()), None), own);
        })
        .await;
    }

    /// An item after a short item, with an image seen before for this item: the image of the
    /// short item shows, while the item waits and after a fetch that finds no image. The image
    /// seen before stays remembered for this item.
    #[tokio::test]
    async fn short_item_comes_before_the_cached_image() {
        local(async {
            let actor = idle_actor("art-short-cached");
            let (image, logo) = (artwork("art").await, artwork("logo").await);
            let (seen, short) = (image.clone(), logo.clone());
            let (waits, fetched) = actor
                .send(RunCtx(move |act: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                    let mut run = |fetch: bool| {
                        play(act, 2);
                        let key = act.s.item_key();
                        act.item_art.remember(key, seen.clone());
                        act.s.cover = Cover::of(short.clone(), 1);
                        act.s.prev_item_lasted = Some(Duration::from_millis(500));
                        if fetch {
                            let running = fetch_now(act, None);
                            act.artwork_fetched(ctx, running, Ok(None));
                        } else {
                            assert_eq!(Dirty::ARTWORK, act.wait_for_mrp_artwork(true, key));
                        }
                        (
                            act.s.shown_artwork().cloned(),
                            act.s.artwork_hold(),
                            act.item_art.get(key).cloned(),
                        )
                    };
                    (run(false), run(true))
                }))
                .await
                .expect("send");
            let shown = Some(ShownArtwork::Image(logo));
            let hold = Some(ArtworkHold::ShortItem);
            assert_eq!((shown.clone(), hold, Some(image.clone())), waits);
            assert_eq!((shown, hold, Some(image)), fetched);
        })
        .await;
    }

    /// Companion joins during an artwork fetch: the new handle keeps MRP, so the image is used.
    /// After a new MRP connection the result of an older fetch is not used, and the image of
    /// the item before does not stay. The artwork is fetched when MRP connects.
    #[tokio::test]
    async fn artwork_fetch_goes_on_when_companion_joins() {
        local(async {
            let actor = idle_actor("art-join");
            let image = || Ok(Some(Bytes::from_static(PNG)));
            actor
                .send(RunCtx(move |act: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                    play(act, 2);
                    let running = fetch_now(act, Some("art"));
                    let generation = act.generation;
                    let link = Link::Missing {
                        added: "Companion",
                        keep_companion: false,
                        keep_mrp: true,
                    };
                    assert_eq!(generation + 1, act.count_handle(link, true));
                    act.artwork_fetched(ctx, running, image());
                }))
                .await
                .expect("send");
            let joined = until_async("the image", || shown(&actor), Option::is_some).await;
            assert!(matches!(joined, Some(ShownArtwork::Image(_))), "{joined:?}");

            actor
                .send(RunCtx(move |act: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                    play_with_older(act, 3, "http://old");
                    // No image was seen before for this item.
                    act.s.title = Some("Other".into());
                    let running = fetch_now(act, Some("art"));
                    let link = Link::New {
                        via: "test",
                        join: None,
                    };
                    act.count_handle(link, true);
                    // Starts no load.
                    act.artwork_fetched(ctx, running, image());
                    assert_eq!(None, act.s.artwork_hold());
                    let waits = ArtworkFetchState::WaitsForMrp { closed: None };
                    assert_eq!(waits, act.artwork_state);
                }))
                .await
                .expect("send");
            // A load of the same source that the actor started would be done after this one.
            let art = actor
                .send(Run(|act: &mut AppleTvActor| act.art.clone()))
                .await
                .expect("send");
            let source = ArtworkSource::from(Bytes::from_static(PNG)).with_key("art");
            art.load(source).await.expect("the image");
            // One more round trip: the actor has handled the result of such a load then.
            shown(&actor).await;
            assert_eq!(None, shown(&actor).await, "older MRP connection");
        })
        .await;
    }

    /// An image from Companion or a fetch is loaded into the artwork store and shown for its
    /// item. The same artwork id gives the same image again.
    #[tokio::test]
    async fn loaded_image_is_shown_and_remembered() {
        local(async {
            let actor = idle_actor("art-load");
            let load = |id: Option<&'static str>| {
                RunCtx(move |act: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                    let item = act.s.item_seq + 1;
                    play(act, item);
                    act.s.cover = Cover::default();
                    let load = load_now(act);
                    act.load_artwork(ctx, load, id.map(Into::into), Bytes::from_static(PNG));
                })
            };
            let remembered = || {
                let read =
                    Run(|act: &mut AppleTvActor| act.item_art.get(act.s.item_key()).cloned());
                actor.send(read)
            };
            let mut images = Vec::new();
            for id in [Some("art"), None, Some("art")] {
                actor.send(load(id)).await.expect("send");
                let image = until_async("the image", || shown(&actor), Option::is_some).await;
                let image = image.expect("image");
                if images.is_empty() {
                    let first = remembered().await.expect("send").expect("remembered");
                    assert_eq!(ShownArtwork::Image(first), image);
                }
                images.push(image);
            }
            assert_ne!(images[0], images[1], "named by the id, and by the data");
            assert_eq!(images[0], images[2], "the same id");
            let own = actor
                .send(Run(|act: &mut AppleTvActor| {
                    (act.s.item_seq, act.s.item_artwork().cloned())
                }))
                .await
                .expect("send");
            assert_eq!((3, Some(images[2].clone())), own);
            // One title with two images: not used.
            assert_eq!(None, remembered().await.expect("send"));
        })
        .await;
    }

    /// A new item with an image from Companion: the image of the item before stays until the
    /// load ends. An image seen before for the item is shown at once.
    #[tokio::test]
    async fn new_item_keeps_the_old_image_until_the_load_ends() {
        local(async {
            let actor = idle_actor("art-keep");
            let old: Option<ShownArtwork> = Some("http://old".into());
            let during = actor
                .send(RunCtx(move |act: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                    play_with_older(act, 2, "http://old");
                    // No image was seen before for this item.
                    let load = load_now(act);
                    act.load_companion_artwork(ctx, load, None, Bytes::from_static(PNG));
                    (act.s.shown_artwork().cloned(), act.s.artwork_hold())
                }))
                .await
                .expect("send");
            assert_eq!((old.clone(), Some(ArtworkHold::Loading)), during);
            let loaded = until_async("the image", || shown(&actor), |s| *s != old).await;
            assert!(matches!(loaded, Some(ShownArtwork::Image(_))), "{loaded:?}");

            let seen = actor
                .send(RunCtx(|act: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                    let key = act.s.item_key();
                    let image = act.item_art.get(key).cloned().expect("remembered");
                    assert_eq!(None, act.s.artwork_hold(), "ended by the image");
                    // The item comes again after another item: its image shows at once.
                    play_with_older(act, 4, "http://other");
                    let load = load_now(act);
                    act.load_companion_artwork(ctx, load, None, Bytes::from_static(PNG));
                    assert!(!act.show_cached(true, key), "shown already");
                    Some(&ShownArtwork::Image(image)) == act.s.item_artwork()
                }))
                .await
                .expect("send");
            assert!(seen);
        })
        .await;
    }

    /// The image of a load that started before a newer artwork update, or for an item before,
    /// is not shown.
    #[tokio::test]
    async fn image_of_an_older_item_is_not_shown() {
        local(async {
            let actor = idle_actor("art-late");
            let image = artwork("art").await;
            let (late_update, late_item, current) = actor
                .send(Run(move |act: &mut AppleTvActor| {
                    play(act, 2);
                    let key = act.s.item_key();
                    let state = |act: &AppleTvActor| {
                        (
                            act.s.shown_artwork().cloned(),
                            act.item_art.get(key).cloned(),
                        )
                    };
                    // A newer artwork update of the same item.
                    let older = load_now(act);
                    act.artwork_seq += 1;
                    act.artwork_loaded(older, Ok(image.clone()));
                    let late_update = state(act);
                    // The item changed with no artwork update, as with an empty title from
                    // Companion.
                    let older = load_now(act);
                    act.s.item_seq = 3;
                    act.artwork_loaded(older, Ok(image.clone()));
                    let late_item = state(act);
                    let current = load_now(act);
                    act.artwork_loaded(current, Ok(image));
                    let current = (act.s.item_seq, act.s.item_artwork().cloned());
                    (late_update, late_item, current)
                }))
                .await
                .expect("send");
            assert_eq!((None, None), late_update);
            assert_eq!((None, None), late_item);
            assert!(matches!(current, (3, Some(ShownArtwork::Image(_)))));
        })
        .await;
    }

    /// The moves of [`ArtworkFetchState`] that need no connection.
    #[tokio::test]
    async fn fetch_state_moves() {
        use ArtworkFetchState::{Fetching, Idle, WaitsForMrp};
        local(async {
            let actor = idle_actor("art-state");
            actor
                .send(RunCtx(|act: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                    play(act, 2);
                    act.s.artwork_fetch = true;
                    let mrp_gen = act.mrp_gen;
                    let waits = WaitsForMrp { closed: None };

                    // MRP closes, or the whole connection.
                    for state in [Idle, waits, Fetching { mrp_gen }] {
                        let after = if state == Idle { Idle } else { waits };
                        act.artwork_state = state;
                        act.clear_protocol_state(Protocol::Mrp);
                        assert_eq!(after, act.artwork_state, "{state:?}, MRP closes");
                        act.artwork_state = state;
                        act.close(ctx);
                        assert_eq!(after, act.artwork_state, "{state:?}, close");
                    }

                    // An artwork update that needs no fetch.
                    play(act, 2);
                    act.artwork_state = waits;
                    act.s.artwork_fetch = false;
                    act.update_artwork(ctx);
                    assert_eq!(Idle, act.artwork_state);
                    act.s.artwork_fetch = true;

                    // An error of the request: no new fetch.
                    let seq = act.artwork_seq;
                    let fetch = fetch_now(act, None);
                    act.artwork_fetched(ctx, fetch, Err(device_error(6)));
                    assert_eq!(Idle, act.artwork_state);
                    assert_eq!(FetchStep::None, act.artwork_fetch_step(true));

                    // The result says that the connection closed, before the actor sees that
                    // MRP closed: no fetch over this connection.
                    let mrp_gen = act.mrp_gen;
                    for closed in [ratv::Error::Closed, ratv::Error::Disconnected] {
                        act.s.cover = Cover::of("http://this", 2);
                        let fetch = fetch_now(act, None);
                        act.artwork_fetched(ctx, fetch, Err(closed));
                        let state = WaitsForMrp {
                            closed: Some(mrp_gen),
                        };
                        assert_eq!(state, act.artwork_state);
                        assert_eq!(FetchStep::Wait, act.artwork_fetch_step(true));
                        // No artwork failure: the image of the item stays.
                        assert_eq!(Some("http://this".into()), act.s.shown_artwork().cloned());
                    }
                    act.clear_protocol_state(Protocol::Mrp);
                    assert_eq!(FetchStep::Wait, act.artwork_fetch_step(false));
                    assert_eq!(FetchStep::Start, act.artwork_fetch_step(true));

                    // A newer MRP connection is open when the result comes.
                    let fetch = fetch_now(act, None);
                    act.mrp_gen += 1;
                    assert_eq!(FetchStep::Start, act.artwork_fetch_step(true));
                    act.artwork_fetched(ctx, fetch, Ok(Some(Bytes::from_static(PNG))));
                    assert_eq!(waits, act.artwork_state);

                    // A result that the state does not name is not used.
                    let fetch = fetch_now(act, None);
                    act.artwork_state = waits;
                    act.artwork_fetched(ctx, fetch, Err(device_error(6)));
                    assert_eq!(waits, act.artwork_state);
                    assert_eq!(seq, act.artwork_seq, "no artwork update");
                }))
                .await
                .expect("send");
        })
        .await;
    }

    /// MRP is not connected while a fetch runs or the item waits: the image of the item before
    /// does not stay, and the image seen before for the item shows. The close of the whole
    /// connection keeps the shown image until the next connect step.
    #[tokio::test]
    async fn mrp_loss_applies_the_waiting_rule() {
        local(async {
            let (tx, mut events) = mpsc::unbounded_channel();
            let actor = idle_actor_with("art-mrp-loss", tx);
            let image = artwork("art").await;
            let seen = image.clone();
            let waits = ArtworkFetchState::WaitsForMrp { closed: None };
            let start = |act: &mut AppleTvActor| {
                play_with_older(act, 2, "http://old");
                act.s.artwork_fetch = true;
                act.artwork_state = ArtworkFetchState::Fetching {
                    mrp_gen: act.mrp_gen,
                };
            };
            let state = move |act: &AppleTvActor| {
                assert_eq!(waits, act.artwork_state);
                (act.s.shown_artwork().cloned(), act.s.artwork_hold())
            };
            let (lost, closed, connected) = actor
                .send(RunCtx(move |act: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                    start(act);
                    let dirty = act.clear_protocol_state(Protocol::Mrp);
                    assert!(dirty.any(Dirty::ARTWORK));
                    let lost = state(act);
                    // A second call changes nothing.
                    assert!(!act.clear_protocol_state(Protocol::Mrp).any(Dirty::ARTWORK));
                    assert_eq!(lost, state(act));

                    // The whole connection closes, then a connect without MRP.
                    start(act);
                    act.close(ctx);
                    let closed = state(act);
                    let dirty = act.clear_protocol_state(Protocol::Mrp);
                    assert!(dirty.any(Dirty::ARTWORK));
                    (lost, closed, state(act))
                }))
                .await
                .expect("send");
            assert_eq!((None, None), lost);
            let old = Some("http://old".into());
            assert_eq!((old, Some(ArtworkHold::Loading)), closed);
            assert_eq!((None, None), connected);

            let changes = |events: &mut mpsc::UnboundedReceiver<DeviceEvent>| {
                std::iter::from_fn(|| events.try_recv().ok())
                    .filter(|e| matches!(e, DeviceEvent::Change(_)))
                    .count()
            };
            // The changes from before do not count.
            changes(&mut events);
            let lost_seen = actor
                .send(Run(move |act: &mut AppleTvActor| {
                    start(act);
                    act.s.power = Power::On;
                    act.item_art.remember(act.s.item_key(), seen);
                    // The image is sent inside the call. The returned value has no artwork
                    // flag.
                    assert!(!act.clear_protocol_state(Protocol::Mrp).any(Dirty::ARTWORK));
                    assert!(!act.clear_protocol_state(Protocol::Mrp).any(Dirty::ARTWORK));
                    state(act)
                }))
                .await
                .expect("send");
            assert_eq!((Some(ShownArtwork::Image(image)), None), lost_seen);
            assert_eq!(1, changes(&mut events), "one artwork change");
        })
        .await;
    }

    /// One event of [`no_waiting_item_keeps_the_hold_of_a_fetch`].
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Event {
        /// An artwork update for a new item whose fetch starts at once.
        NewItemFetching,
        /// An artwork update for a new item whose fetch cannot start.
        NewItemWaits,
        /// An artwork update for a new item that needs no fetch.
        NewItemNoFetch,
        /// The fetch of a waiting item starts.
        FetchStart,
        /// The results of the fetch that runs.
        Image,
        NoImage,
        RequestError,
        ClosedError,
        /// A result when a newer MRP connection is open.
        OlderConnection,
        /// MRP is lost, or a connect without MRP.
        NoMrp,
        /// The connect step, here without a handle.
        Connected,
        /// The whole connection closes.
        Close,
    }

    impl Event {
        const ALL: [Self; 12] = [
            Self::NewItemFetching,
            Self::NewItemWaits,
            Self::NewItemNoFetch,
            Self::FetchStart,
            Self::Image,
            Self::NoImage,
            Self::RequestError,
            Self::ClosedError,
            Self::OlderConnection,
            Self::NoMrp,
            Self::Connected,
            Self::Close,
        ];

        /// Run the event. `running` is the fetch that runs. The actor has no handle, so the
        /// test sets what a start with a handle sets: the state `Fetching`.
        fn run(
            self,
            act: &mut AppleTvActor,
            ctx: &mut Ctx<AppleTvActor>,
            running: &mut Option<ArtworkFetch>,
        ) {
            // The snapshot at a new item: the image of the item before shows with a hold.
            // Each item has its own title. The item before an odd item was short.
            let new_item = |act: &mut AppleTvActor, fetch: bool| {
                let item = act.s.item_seq + 1;
                play(act, item);
                act.s.title = Some(item_title(item));
                let lasted = if item % 2 == 1 { 500 } else { 60_000 };
                act.s.prev_item_lasted = Some(Duration::from_millis(lasted));
                let before = ShownArtwork::Url(format!("item {}", item - 1));
                act.s.cover = Cover::of(before, item - 1).with_hold(item, ArtworkHold::Loading);
                act.s.artwork_fetch = fetch;
            };
            let result = |act: &mut AppleTvActor,
                          ctx: &mut Ctx<AppleTvActor>,
                          fetch: Option<ArtworkFetch>,
                          result: Result<Option<Bytes>, ratv::Error>| {
                if let Some(fetch) = fetch {
                    act.artwork_fetched(ctx, fetch, result);
                }
            };
            let dirty = match self {
                Self::NewItemFetching => {
                    new_item(act, true);
                    act.artwork_seq += 1;
                    *running = Some(fetch_now(act, None));
                    Dirty::NONE
                }
                Self::NewItemWaits => {
                    new_item(act, true);
                    // The end of `update_artwork`, which needs a handle to get there.
                    act.artwork_seq += 1;
                    act.fetch_or_wait(ctx, None)
                }
                Self::NewItemNoFetch => {
                    new_item(act, false);
                    act.update_artwork(ctx)
                }
                Self::FetchStart => {
                    if act.artwork_fetch_step(true) == FetchStep::Start {
                        *running = Some(fetch_now(act, None));
                    }
                    Dirty::NONE
                }
                Self::Image => {
                    let image = Ok(Some(Bytes::from_static(PNG)));
                    result(act, ctx, running.take(), image);
                    Dirty::NONE
                }
                Self::NoImage => {
                    result(act, ctx, running.take(), Ok(None));
                    Dirty::NONE
                }
                Self::RequestError => {
                    result(act, ctx, running.take(), Err(device_error(6)));
                    Dirty::NONE
                }
                Self::ClosedError => {
                    result(act, ctx, running.take(), Err(ratv::Error::Closed));
                    Dirty::NONE
                }
                Self::OlderConnection => {
                    act.mrp_gen += 1;
                    result(act, ctx, running.take(), Ok(None));
                    Dirty::NONE
                }
                Self::NoMrp => act.clear_protocol_state(Protocol::Mrp),
                Self::Connected => act.artwork_connected(ctx),
                Self::Close => {
                    act.close(ctx);
                    Dirty::NONE
                }
            };
            act.emit(dirty);
        }
    }

    /// The title of the item with the sequence `item` in
    /// [`no_waiting_item_keeps_the_hold_of_a_fetch`].
    fn item_title(item: u32) -> String {
        format!("Item {item}")
    }

    /// Every order of 4 events (12 events, 20736 orders): while the device is connected, a
    /// waiting item has no `Loading` hold, and the image of another item shows only with a
    /// hold. After a close, the checks start again at the next connect step. An image was
    /// seen before for the items 2 and 5, and the items before 3 and 5 are short.
    #[tokio::test]
    async fn no_waiting_item_keeps_the_hold_of_a_fetch() {
        const LEN: usize = 4;
        local(async {
            let actor = idle_actor("art-orders");
            let seen = [(2, artwork("two").await), (5, artwork("five").await)];
            actor
                .send(RunCtx(move |act: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                    for (item, image) in seen {
                        act.s.title = Some(item_title(item));
                        act.item_art.remember(act.s.item_key(), image);
                    }
                    let count = Event::ALL.len();
                    let orders = (0..LEN).fold(1, |n, _| n * count);
                    for order in 0..orders {
                        // A new start: item 1 plays with its own image, and nothing runs.
                        play(act, 1);
                        act.s.title = Some(item_title(1));
                        act.s.cover = Cover::of(ShownArtwork::Url("item 1".into()), 1);
                        act.s.artwork_fetch = false;
                        act.s.prev_item_lasted = None;
                        act.artwork_seq += 1;
                        act.artwork_state = ArtworkFetchState::Idle;
                        let mut running = None;
                        let mut connected = true;
                        let mut events = Vec::with_capacity(LEN);
                        let mut rest = order;
                        for _ in 0..LEN {
                            let event = Event::ALL[rest % count];
                            rest /= count;
                            events.push(event);
                            event.run(act, ctx, &mut running);
                            connected = match event {
                                Event::Close => false,
                                Event::NoMrp | Event::Connected => true,
                                _ => connected,
                            };
                            if !connected {
                                continue;
                            }
                            let hold = act.s.artwork_hold();
                            let waits =
                                matches!(act.artwork_state, ArtworkFetchState::WaitsForMrp { .. });
                            assert!(
                                !(waits && hold == Some(ArtworkHold::Loading)),
                                "{events:?}: a waiting item with the hold of a fetch"
                            );
                            // The image of the item, or the image seen before for it.
                            let own = ShownArtwork::Url(format!("item {}", act.s.item_seq));
                            let seen = act.item_art.get(act.s.item_key());
                            let of_item = match act.s.shown_artwork() {
                                None => true,
                                Some(ShownArtwork::Image(image)) => Some(image) == seen,
                                Some(url) => *url == own,
                            };
                            assert!(
                                of_item || hold.is_some(),
                                "{events:?}: {:?} for item {}",
                                act.s.shown_artwork(),
                                act.s.item_seq
                            );
                        }
                    }
                }))
                .await
                .expect("send");
        })
        .await;
    }

    /// A fetch over an MRP connection from before that cannot start again, and the connect
    /// step after a close: the image of the item before does not stay, and the caller gets
    /// the change to send.
    #[tokio::test]
    async fn late_wait_returns_the_artwork_change() {
        local(async {
            let actor = idle_actor("art-late-wait");
            actor
                .send(RunCtx(|act: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                    let waits = ArtworkFetchState::WaitsForMrp { closed: None };
                    let start = |act: &mut AppleTvActor| {
                        play_with_older(act, 2, "http://old");
                        act.s.artwork_fetch = true;
                        act.artwork_state = ArtworkFetchState::Fetching {
                            mrp_gen: act.mrp_gen,
                        };
                    };
                    let ended = |act: &AppleTvActor, dirty: Dirty| {
                        assert!(dirty.any(Dirty::ARTWORK));
                        assert_eq!(waits, act.artwork_state);
                        assert_eq!((None, None), (act.s.shown_artwork(), act.s.artwork_hold()));
                    };
                    // A newer MRP connection, and no handle to start over it.
                    start(act);
                    act.mrp_gen += 1;
                    let dirty = act.fetch_artwork_if_wanted(ctx);
                    ended(act, dirty);

                    start(act);
                    act.close(ctx);
                    assert_eq!(Some(ArtworkHold::Loading), act.s.artwork_hold());
                    let dirty = act.artwork_connected(ctx);
                    ended(act, dirty);

                    // The connect step finds a fetch over an MRP connection from before.
                    start(act);
                    act.mrp_gen += 1;
                    let dirty = act.artwork_connected(ctx);
                    ended(act, dirty);
                }))
                .await
                .expect("send");
        })
        .await;
    }

    /// A fetch starts only for an item that waits for it, with MRP open and after the first
    /// MRP now playing value. Without a connection no fetch starts.
    #[tokio::test]
    async fn fetch_starts_only_when_wanted() {
        use ArtworkFetchState::{Fetching, Idle, WaitsForMrp};
        local(async {
            let actor = idle_actor("art-start");
            actor
                .send(RunCtx(|act: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                    play(act, 2);
                    act.s.artwork_fetch = true;
                    let mrp_gen = act.mrp_gen;
                    let waits = WaitsForMrp { closed: None };
                    act.artwork_state = waits;
                    assert_eq!(FetchStep::Start, act.artwork_fetch_step(true));
                    assert_eq!(FetchStep::Wait, act.artwork_fetch_step(false));
                    // No handle: the item goes on waiting.
                    assert_eq!(Dirty::NONE, act.fetch_artwork_if_wanted(ctx));
                    assert_eq!(waits, act.artwork_state);

                    act.mrp_first = true;
                    assert_eq!(FetchStep::Wait, act.artwork_fetch_step(true));
                    act.mrp_first = false;

                    // The item needs no fetch.
                    act.s.artwork_data = Some(Bytes::from_static(PNG));
                    assert_eq!(FetchStep::None, act.artwork_fetch_step(true));
                    act.s.artwork_data = None;
                    act.s.state = None;
                    assert_eq!(FetchStep::None, act.artwork_fetch_step(true));
                    act.s.state = Some(PlaybackState::Playing);
                    act.s.artwork_fetch = false;
                    assert_eq!(FetchStep::None, act.artwork_fetch_step(true));
                    act.s.artwork_fetch = true;
                    act.s.title = None;
                    assert_eq!(FetchStep::None, act.artwork_fetch_step(true));
                    act.s.title = Some("Movie".into());

                    // No second fetch over the same MRP connection.
                    act.artwork_state = Idle;
                    assert_eq!(FetchStep::None, act.artwork_fetch_step(true));
                    act.artwork_state = Fetching { mrp_gen };
                    assert_eq!(FetchStep::None, act.artwork_fetch_step(true));
                    act.artwork_state = WaitsForMrp {
                        closed: Some(mrp_gen),
                    };
                    assert_eq!(FetchStep::Wait, act.artwork_fetch_step(true));

                    // A fetch over an MRP connection from before waits again.
                    act.artwork_state = Fetching { mrp_gen };
                    act.mrp_gen += 1;
                    assert_eq!(FetchStep::Start, act.artwork_fetch_step(true));
                    assert_eq!(Dirty::NONE, act.fetch_artwork_if_wanted(ctx));
                    assert_eq!(waits, act.artwork_state);
                }))
                .await
                .expect("send");
        })
        .await;
    }

    /// An artwork update without a connection ends the hold of the item: no fetch and no load
    /// starts.
    #[tokio::test]
    async fn update_without_connection_ends_the_hold() {
        local(async {
            let actor = idle_actor("art-no-tv");
            actor
                .send(RunCtx(|act: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                    for fetch in [true, false] {
                        play_with_older(act, 2, "http://old");
                        act.s.artwork_fetch = fetch;
                        assert_eq!(Dirty::ARTWORK, act.update_artwork(ctx), "{fetch}");
                        assert_eq!(None, act.s.shown_artwork());
                        assert_eq!(None, act.s.artwork_hold());
                    }
                }))
                .await
                .expect("send");
        })
        .await;
    }

    /// The result of a fetch for an item before is not used: the hold of the current item
    /// stays, and no image is cleared.
    #[tokio::test]
    async fn fetch_of_an_older_item_is_not_used() {
        local(async {
            let actor = idle_actor("art-late-fetch");
            let state = actor
                .send(RunCtx(|act: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                    play(act, 2);
                    let older = fetch_now(act, None);
                    play_with_older(act, 3, "http://old");
                    act.artwork_fetched(ctx, older, Ok(None));
                    (act.s.shown_artwork().cloned(), act.s.artwork_hold())
                }))
                .await
                .expect("send");
            assert_eq!(
                (Some("http://old".into()), Some(ArtworkHold::Loading)),
                state
            );
        })
        .await;
    }

    /// Data that the library cannot read gives no image: the image of the item before does not
    /// stay, also if that item was short. The image seen before for this item is shown.
    #[tokio::test]
    async fn image_that_cannot_be_read_is_not_shown() {
        local(async {
            let actor = idle_actor("art-format");
            let load = |remember: Option<Artwork>| {
                RunCtx(move |act: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                    play_with_older(act, 2, "http://old");
                    // The short item rule is for an item without an image only.
                    act.s.prev_item_lasted = Some(Duration::from_millis(500));
                    assert!(act.s.keep_artwork());
                    if let Some(image) = remember {
                        act.item_art.remember(act.s.item_key(), image);
                    }
                    let load = load_now(act);
                    act.load_artwork(ctx, load, None, Bytes::from_static(b"not an image"));
                })
            };
            let old = Some("http://old".into());
            actor.send(load(None)).await.expect("send");
            let cleared = until_async("no image", || shown(&actor), |s| *s != old).await;
            assert_eq!(None, cleared);
            let hold = Run(|act: &mut AppleTvActor| act.s.artwork_hold());
            assert_eq!(None, actor.send(hold).await.expect("send"));

            let image = artwork("art").await;
            actor.send(load(Some(image.clone()))).await.expect("send");
            let cached = until_async("the image", || shown(&actor), |s| *s != old).await;
            assert_eq!(Some(ShownArtwork::Image(image)), cached);
        })
        .await;
    }

    /// A load that a clear of the store ended shows no image, also not the image seen before
    /// for the item: the store does not have it.
    #[tokio::test]
    async fn cleared_load_shows_no_image() {
        local(async {
            let actor = idle_actor("art-cleared");
            let image = artwork("art").await;
            let state = actor
                .send(Run(move |act: &mut AppleTvActor| {
                    play_with_older(act, 2, "http://old");
                    act.item_art.remember(act.s.item_key(), image);
                    let load = load_now(act);
                    act.artwork_loaded(load, Err(ArtworkError::Cleared));
                    (act.s.shown_artwork().cloned(), act.s.artwork_hold())
                }))
                .await
                .expect("send");
            assert_eq!((None, None), state);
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

    /// The answer that no app plays keeps the shown image, also where an answer without image
    /// clears it.
    #[tokio::test]
    async fn no_player_answer_keeps_the_image() {
        local(async {
            let actor = idle_actor("art-no-player");
            let image = artwork("art").await;
            let shown = Some(ShownArtwork::Image(image.clone()));
            let (kept, cleared, own) = actor
                .send(RunCtx(move |act: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                    let mut run = |result| {
                        // The image belongs to the item before, and its fetch runs. The item
                        // before was not short.
                        play_with_older(act, 2, image.clone());
                        assert_eq!(None, act.s.prev_item_lasted);
                        let fetch = fetch_now(act, None);
                        assert_eq!(None, act.item_art.get(fetch.item_key));
                        act.artwork_fetched(ctx, fetch, result);
                        act.s.shown_artwork().cloned()
                    };
                    let (kept, cleared) = (run(Err(device_error(35))), run(Ok(None)));
                    // An answer without image keeps the image of this item.
                    act.s.cover = Cover::of("http://this", 2);
                    let fetch = fetch_now(act, None);
                    act.artwork_fetched(ctx, fetch, Ok(None));
                    (kept, cleared, act.s.shown_artwork().cloned())
                }))
                .await
                .expect("send");
            assert_eq!(shown, kept);
            assert_eq!(None, cleared);
            assert_eq!(Some("http://this".into()), own);
        })
        .await;
    }

    /// A fetch without an image for an item after a short item keeps the image of that item
    /// and remembers it for this item, which has no image seen before.
    #[tokio::test]
    async fn no_image_after_a_short_item_keeps_its_image() {
        local(async {
            let actor = idle_actor("art-short");
            let image = artwork("art").await;
            let logo = image.clone();
            let state = actor
                .send(RunCtx(move |act: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                    play_with_older(act, 2, logo);
                    act.s.prev_item_lasted = Some(Duration::from_millis(500));
                    let fetch = fetch_now(act, None);
                    let key = fetch.item_key;
                    act.artwork_fetched(ctx, fetch, Ok(None));
                    (
                        act.s.shown_artwork().cloned(),
                        act.s.artwork_hold(),
                        act.item_art.get(key).cloned(),
                    )
                }))
                .await
                .expect("send");
            let shown = Some(ShownArtwork::Image(image.clone()));
            assert_eq!((shown, Some(ArtworkHold::ShortItem), Some(image)), state);
        })
        .await;
    }

    /// A failed fetch shows the image seen before for this item.
    #[tokio::test]
    async fn fetch_error_shows_the_cached_image() {
        local(async {
            let actor = idle_actor("art-error-cache");
            let image = artwork("art").await;
            let seen = image.clone();
            let shown = actor
                .send(RunCtx(move |act: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                    play_with_older(act, 2, "http://old");
                    act.item_art.remember(act.s.item_key(), seen);
                    let fetch = fetch_now(act, None);
                    act.artwork_fetched(ctx, fetch, Err(device_error(6)));
                    act.s.shown_artwork().cloned()
                }))
                .await
                .expect("send");
            assert_eq!(Some(ShownArtwork::Image(image)), shown);
        })
        .await;
    }

    /// A failed fetch without an image seen before does not keep the image of the item before,
    /// also if that item was short. It keeps the image of this item.
    #[tokio::test]
    async fn fetch_error_clears_the_older_image() {
        local(async {
            let actor = idle_actor("art-error");
            let (older, same) = actor
                .send(RunCtx(|act: &mut AppleTvActor, ctx: &mut Ctx<_>| {
                    let mut run = |own: bool| {
                        play_with_older(act, 2, "http://shown");
                        if own {
                            act.s.cover = Cover::of("http://shown", 2);
                        }
                        act.s.prev_item_lasted = Some(Duration::from_millis(500));
                        let fetch = fetch_now(act, None);
                        assert_eq!(None, act.item_art.get(fetch.item_key));
                        act.artwork_fetched(ctx, fetch, Err(device_error(6)));
                        act.s.shown_artwork().cloned()
                    };
                    (run(false), run(true))
                }))
                .await
                .expect("send");
            assert_eq!(None, older);
            assert_eq!(Some("http://shown".into()), same);
        })
        .await;
    }
}
