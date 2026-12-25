// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! The link of one Apple TV: connects the device actor to the device in `ucr-integration`.
//!
//! - A Remote starts to use the device ([`Wanted::woken`]): the actor gets [`DeviceMsg::Connect`],
//!   if the device is wanted at that moment. It connects, or reads the state again when connected.
//! - The device stops being wanted after a [`DeviceMsg::Connect`] of the link
//!   ([`Wanted::released`]): the actor gets [`DeviceMsg::Disconnect`]. A release counts also when
//!   the device is already wanted again, so a standby that ends while the link handles an event, or
//!   while the driver is suspended with the Remote, is not missed. A release with its wake, after
//!   which the device is wanted, sends only [`DeviceMsg::StandbyEnded`]: the press that woke the
//!   Remote can wait in the actor, and a `Disconnect` would stop it.
//! - [`DeviceEvent::Change`]: the update goes to [`EntityHandle::update`], the one of the media
//!   player through the position pre-filter. Each wake and each [`DeviceStatus::Connected`] make
//!   the filter send the next position pair, see [`PositionFilter::forget_pair`].
//! - [`DeviceEvent::Status`]: [`DeviceHandle::set_connection`], see [`connection`]. A new
//!   connection is shown after the next changes of the device, see [`CONNECTED_HOLD`]. The
//!   [`PairingMark`] of the device is set while the device rejects the credentials (`rejected`),
//!   for the setup flow.

use crate::device::{DeviceAddr, DeviceEvent, DeviceMsg, DeviceStatus};
use crate::driver::lost_pairing::PairingMark;
use crate::driver::position::PositionFilter;
use crate::entities::{Change, SelectKind, SensorKind};
use futures::FutureExt;
use log::debug;
use std::pin::Pin;
use std::time::Duration;
use strum::VariantArray;
use tokio::sync::mpsc;
use tokio::time::{Instant, Sleep};
use ucr_integration::entity::{EntityHandle, MediaPlayer, Remote, Select, Sensor, VoiceAssistant};
use ucr_integration::{DeviceConnection, DeviceHandle, Error, Wanted};

/// Longest wait after [`DeviceStatus::Connected`] for the next changes of the device. The
/// changes, and all events that are queued with them, are applied first, so that the entities
/// are shown again with the new state and not with the state from before the connection. The
/// actor can send a power change just before the changes of the connection.
pub const CONNECTED_HOLD: Duration = Duration::from_millis(500);

/// Number of select entities of an Apple TV.
const SELECTS: usize = SelectKind::VARIANTS.len();

/// Number of sensor entities of an Apple TV.
const SENSORS: usize = SensorKind::VARIANTS.len();

/// The entities of one Apple TV in `ucr-integration`.
#[derive(Clone)]
pub struct Entities {
    pub media_player: EntityHandle<MediaPlayer>,
    pub remote: EntityHandle<Remote>,
    pub voice: EntityHandle<VoiceAssistant>,
    /// In the order of [`SelectKind::VARIANTS`].
    pub selects: [EntityHandle<Select>; SELECTS],
    /// In the order of [`SensorKind::VARIANTS`].
    pub sensors: [EntityHandle<Sensor>; SENSORS],
}

/// The connection that the library shows for a status of the actor. `None`: keep the last one.
///
/// [`DeviceStatus::Connecting`] keeps the last connection: the library's `Connecting` would not
/// change the entities either. A connection that was lost before it was stable, or a connect that
/// failed, is `Disconnected` with `wanted`, and shows the entities as unavailable. A connect at
/// once after a stable connection, timeouts or a new configuration is `Connecting`, so the
/// entities keep their state until it fails. A disconnect that was asked for keeps their state.
/// [`DeviceStatus::AuthError`] is `Unauthorized`, and shows the entities as unavailable.
/// The link shows `Connected` after the next changes of the device, see [`CONNECTED_HOLD`].
pub const fn connection(status: DeviceStatus, wanted: bool) -> Option<DeviceConnection> {
    match status {
        DeviceStatus::Connected => Some(DeviceConnection::Connected),
        DeviceStatus::Connecting => None,
        DeviceStatus::Disconnected if wanted => Some(DeviceConnection::Unreachable),
        DeviceStatus::Disconnected => Some(DeviceConnection::Disconnected),
        DeviceStatus::AuthError => Some(DeviceConnection::Unauthorized),
    }
}

/// A held [`DeviceStatus::Connected`], see [`CONNECTED_HOLD`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hold {
    /// Nothing is held.
    Off,
    /// No changes came yet.
    Waiting,
    /// Changes came. The connection is shown when no more events are queued.
    Changed,
}

/// The link of one Apple TV, see the module docs. [`Self::run`] runs it.
pub struct DeviceLink {
    device: DeviceHandle,
    /// Taken right after the device was added, so that no wake is missed.
    wanted: Wanted,
    entities: Entities,
    actor: DeviceAddr,
    /// The events of the actor.
    events: mpsc::UnboundedReceiver<DeviceEvent>,
    position: PositionFilter,
    /// Set while the last status of the actor has `rejected`: the device rejected the
    /// credentials.
    pairing: PairingMark,
    /// The held [`DeviceStatus::Connected`], see [`Hold`].
    holding: Hold,
    /// Ends a [`Hold::Waiting`].
    hold: Pin<Box<Sleep>>,
}

impl DeviceLink {
    /// A link for `device`. Take `wanted` with [`DeviceHandle::wanted`] right after the device was
    /// added, before its entities: a Remote can start to use the device as soon as it has an
    /// entity. For a new link of a device that has its entities, take it before the link starts.
    /// `pairing` is the mark of the device for rejected credentials.
    /// Needs a Tokio runtime with time.
    pub fn new(
        device: DeviceHandle,
        wanted: Wanted,
        entities: Entities,
        actor: DeviceAddr,
        events: mpsc::UnboundedReceiver<DeviceEvent>,
        pairing: PairingMark,
    ) -> Self {
        Self {
            device,
            wanted,
            entities,
            actor,
            events,
            position: PositionFilter::default(),
            pairing,
            holding: Hold::Off,
            hold: Box::pin(tokio::time::sleep(Duration::ZERO)),
        }
    }

    /// Runs the link until the device is removed, the driver stops, the actor drops its sender
    /// of the events, or the device manager stops it. At the start, the actor gets
    /// [`DeviceMsg::Connect`] if the device is wanted.
    pub async fn run(mut self) {
        // One clone for each wait: each keeps what it has seen.
        let mut woken = self.wanted.clone();
        let mut unwanted = self.wanted.clone();
        // A wake before the start is handled by the start.
        let _ = woken.woken().now_or_never();
        // The link sent `Connect`, and no `Disconnect` after it. A `StandbyEnded` keeps it set.
        let mut asked = self.wake(&woken, &mut unwanted, false);
        loop {
            let result = tokio::select! {
                biased;
                event = self.events.recv() => match event {
                    Some(event) => self.handle_queued(event).await,
                    None => break,
                },
                () = self.hold.as_mut(), if self.holding == Hold::Waiting => {
                    self.holding = Hold::Off;
                    self.device.set_connection(DeviceConnection::Connected).await
                }
                // Before the wake: a release and a wake that come together give
                // `StandbyEnded`, see `Self::release`.
                gone = unwanted.released(), if asked => gone.map(|()| {
                    asked = self.release(&mut woken, &mut unwanted);
                }),
                woke = woken.woken() => woke.map(|()| {
                    self.position.forget_pair();
                    asked = self.wake(&woken, &mut unwanted, asked);
                }),
            };
            // The device was removed, or the driver stopped.
            if result.is_err() {
                break;
            }
        }
    }

    /// Handle a release that `unwanted` returned. Returns the new `asked`.
    ///
    /// With a wake that came with it, after which the device is wanted, send only
    /// [`DeviceMsg::StandbyEnded`]: the actor then ends only the runs that send, keeps the
    /// commands that wait, and reads the state again. The `Connect` of the link stays open, so the
    /// next standby sends `Disconnect`. The wake is taken first and the releases so far after
    /// it: a release that comes after the wake is then counted, and the next turn of the loop
    /// sends `Disconnect` for it. Otherwise send [`DeviceMsg::Disconnect`].
    fn release(&mut self, woken: &mut Wanted, unwanted: &mut Wanted) -> bool {
        let woke = matches!(woken.woken().now_or_never(), Some(Ok(())));
        if woke {
            let _ = unwanted.released().now_or_never();
            if woken.get() {
                debug!(
                    "[{}] standby ended before it was seen, ending the runs that send",
                    self.device.id()
                );
                self.position.forget_pair();
                self.actor.do_send(DeviceMsg::StandbyEnded);
                return true;
            }
        }
        debug!(
            "[{}] not used by an awake Remote, disconnecting",
            self.device.id()
        );
        self.actor.do_send(DeviceMsg::Disconnect);
        // No wake, a wake that is not wanted anymore, or the device was removed: the loop ends
        // at the next wait, or the next wake sends `Connect`.
        false
    }

    /// Send [`DeviceMsg::Connect`] if the device is wanted. `asked`: the link sent
    /// `Connect`, and no `Disconnect` after it. Returns the new `asked`.
    ///
    /// Without `asked`, the releases so far are taken as seen in `unwanted` first: they came
    /// before this `Connect`, and must not disconnect it.
    fn wake(&self, woken: &Wanted, unwanted: &mut Wanted, asked: bool) -> bool {
        if !asked {
            let _ = unwanted.released().now_or_never();
        }
        let connect = woken.get();
        if connect {
            self.actor.do_send(DeviceMsg::Connect);
        }
        asked || connect
    }

    /// Handle `first` and the events that are queued after it. Then show a held
    /// [`DeviceConnection::Connected`] if changes came.
    async fn handle_queued(&mut self, first: DeviceEvent) -> Result<(), Error> {
        self.event(first).await?;
        while let Ok(event) = self.events.try_recv() {
            self.event(event).await?;
        }
        if self.holding == Hold::Changed {
            self.holding = Hold::Off;
            self.device
                .set_connection(DeviceConnection::Connected)
                .await?;
        }
        Ok(())
    }

    /// Handle an event of the actor. A [`DeviceStatus::Connected`] is held until changes come,
    /// at most until [`Self::hold`] ends.
    async fn event(&mut self, event: DeviceEvent) -> Result<(), Error> {
        match event {
            DeviceEvent::Change(change) => {
                self.update(change).await?;
                if self.holding == Hold::Waiting {
                    self.holding = Hold::Changed;
                }
            }
            DeviceEvent::Status {
                status,
                wanted,
                rejected,
            } => {
                self.pairing.set(rejected);
                self.holding = Hold::Off;
                if status == DeviceStatus::Connected {
                    self.position.forget_pair();
                    self.holding = Hold::Waiting;
                    self.hold.as_mut().reset(Instant::now() + CONNECTED_HOLD);
                } else if let Some(connection) = connection(status, wanted) {
                    self.device.set_connection(connection).await?;
                }
            }
            #[cfg(test)]
            DeviceEvent::Panic => panic!("test panic of the link"),
        }
        Ok(())
    }

    /// Report the change of one entity to the library.
    async fn update(&mut self, change: Change) -> Result<(), Error> {
        let e = &self.entities;
        match change {
            Change::MediaPlayer(change) => match self.position.apply(change) {
                Some(update) => e.media_player.update(update).await,
                None => Ok(()),
            },
            Change::Remote(update) => e.remote.update(update).await,
            Change::VoiceAssistant(update) => e.voice.update(update).await,
            Change::Select(k, update) => e.selects[k as usize].update(update).await,
            Change::Sensor(k, update) => e.sensors[k as usize].update(update).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config_store::DeviceConfig;
    use crate::device::{EventSink, local};
    use crate::driver::lost_pairing::LostPairings;
    use crate::entities::media_player::{PlayerChange, Position};
    use crate::entities::{EntityKind, media_player, remote, select, sensor, voice};
    use crate::panics::{PanicReport, Part};
    use crate::test_support::{TestDriver, WAIT_LIMIT, accept, subscribe, until};
    use serde_json::{Value, json};
    use std::sync::Arc;
    use ucr_integration::entity::{
        MediaPlayerState as S, MediaPlayerUpdate, NoCommands, RemoteState, SelectUpdate,
        SensorUpdate, VoiceAssistantState,
    };
    use ucr_integration::voice::{VoiceError, VoiceSession};
    use ucr_integration_testing::TestRemote;

    /// Time for a message of the link that must not come.
    const QUIET: Duration = Duration::from_millis(300);

    /// Adds the entities of `cfg` to `device`, with handlers that accept each command.
    async fn add_entities(device: &DeviceHandle, cfg: &DeviceConfig) -> Entities {
        let media_player = device
            .add_entity(media_player::entity(cfg, false), accept::<MediaPlayer>)
            .await
            .expect("media player");
        let remote = device
            .add_entity(remote::entity(cfg, false), accept::<Remote>)
            .await
            .expect("remote");
        let voice = device
            .add_voice_assistant(voice::entity(cfg), |_: VoiceSession| async {
                Ok::<(), VoiceError>(())
            })
            .await
            .expect("voice assistant");
        let mut selects = Vec::with_capacity(SELECTS);
        for &kind in SelectKind::VARIANTS {
            let entity = select::entity(cfg, kind);
            selects.push(
                device
                    .add_entity(entity, accept::<Select>)
                    .await
                    .expect("select"),
            );
        }
        let mut sensors = Vec::with_capacity(SENSORS);
        for &kind in SensorKind::VARIANTS {
            let entity = sensor::entity(cfg, kind);
            sensors.push(device.add_entity(entity, NoCommands).await.expect("sensor"));
        }
        Entities {
            media_player,
            remote,
            voice,
            selects: selects.try_into().expect("all selects"),
            sensors: sensors.try_into().expect("all sensors"),
        }
    }

    /// Adds the device of `cfg` with its entities. The wanted value is taken right after the
    /// device was added.
    async fn add_device(
        driver: &TestDriver,
        cfg: &DeviceConfig,
    ) -> (DeviceHandle, Wanted, Entities) {
        let device = driver
            .handle()
            .add_device(cfg.key.clone())
            .await
            .expect("add the device");
        let wanted = device.wanted();
        let entities = add_entities(&device, cfg).await;
        (device, wanted, entities)
    }

    /// The sink of an actor and the receiver of its events, for a link. Configurations to save
    /// are dropped.
    fn sink() -> (EventSink, mpsc::UnboundedReceiver<DeviceEvent>) {
        EventSink::channel(mpsc::unbounded_channel().0)
    }

    /// Plays the device actor: reads the messages that the link sends.
    struct FakeActor(mpsc::UnboundedReceiver<DeviceMsg>);

    impl FakeActor {
        /// The name of `msg`.
        const fn name(msg: &DeviceMsg) -> &'static str {
            match msg {
                DeviceMsg::Connect => "Connect",
                DeviceMsg::Disconnect => "Disconnect",
                DeviceMsg::StandbyEnded => "StandbyEnded",
                _ => "another message",
            }
        }

        /// The name of the next message.
        async fn next(&mut self) -> &'static str {
            let msg = tokio::time::timeout(WAIT_LIMIT, self.0.recv())
                .await
                .expect("a message for the actor in time")
                .expect("the link keeps the address");
            Self::name(&msg)
        }

        /// The names of the messages that are queued now.
        fn queued(&mut self) -> Vec<&'static str> {
            std::iter::from_fn(|| self.0.try_recv().ok())
                .map(|msg| Self::name(&msg))
                .collect()
        }

        /// No message waits.
        fn idle(&mut self) -> bool {
            self.0.try_recv().is_err()
        }
    }

    /// A running link.
    struct Link {
        actor: FakeActor,
        /// Sends the events to the link, as the actor does.
        events: EventSink,
        /// Whether the link is suspended, see [`Self::suspend`].
        paused: tokio::sync::watch::Sender<bool>,
        /// Reads whether the device is wanted, without a wait of the link.
        wanted: Wanted,
        run: tokio::task::JoinHandle<()>,
    }

    impl Link {
        fn start(device: DeviceHandle, wanted: Wanted, entities: Entities) -> Self {
            let (tx, rx) = mpsc::unbounded_channel();
            let (events, events_rx) = sink();
            let pairing = LostPairings::default().mark(device.id().into());
            let actor = DeviceAddr::new(tx);
            let probe = wanted.clone();
            let link = DeviceLink::new(device, wanted, entities, actor, events_rx, pairing);
            let (paused, mut pause) = tokio::sync::watch::channel(false);
            let run = tokio::spawn(async move {
                let mut run = std::pin::pin!(link.run());
                loop {
                    tokio::select! {
                        // First, so that the link is not polled after a suspend.
                        biased;
                        changed = pause.changed() => {
                            if changed.is_err() {
                                run.await;
                                break;
                            }
                        }
                        () = &mut run, if !*pause.borrow() => break,
                    }
                }
            });
            Self {
                actor: FakeActor(rx),
                events,
                paused,
                wanted: probe,
                run,
            }
        }

        /// Stops the link until [`Self::resume`], as a driver that is suspended with the
        /// Remote: the link then finds what happened in between at once.
        fn suspend(&self) {
            self.paused.send_replace(true);
        }

        fn resume(&self) {
            self.paused.send_replace(false);
        }

        /// A standby and its end while the link is suspended.
        async fn suspended_standby(&self, remote: &mut TestRemote) {
            self.suspend();
            event(remote, "enter_standby").await;
            until("the device is not wanted", || !self.wanted.get()).await;
            event(remote, "exit_standby").await;
            until("the device is wanted again", || self.wanted.get()).await;
            self.resume();
        }

        fn send(&self, event: DeviceEvent) {
            assert!(!self.run.is_finished(), "the link runs");
            self.events.send_event(event);
        }

        fn status(&self, status: DeviceStatus, wanted: bool) {
            let rejected = false;
            self.send(DeviceEvent::Status {
                status,
                wanted,
                rejected,
            });
        }

        /// Changes of the media player.
        fn player(&self, change: PlayerChange) {
            self.change(Change::MediaPlayer(change));
        }

        /// A change of one entity.
        fn change(&self, change: Change) {
            self.send(DeviceEvent::Change(change));
        }

        /// Waits until the link has ended.
        async fn ended(self) {
            tokio::time::timeout(WAIT_LIMIT, self.run)
                .await
                .expect("the link ends in time")
                .expect("the link does not panic");
        }
    }

    /// A driver with the device of `cfg` and its running link.
    async fn linked(cfg: &DeviceConfig) -> (TestDriver, Link) {
        let driver = TestDriver::start().await;
        let (device, wanted, entities) = add_device(&driver, cfg).await;
        let link = Link::start(device, wanted, entities);
        (driver, link)
    }

    async fn event(remote: &mut TestRemote, msg: &str) {
        remote.send_event(msg, None).await.expect("send the event");
    }

    /// The attributes of the next `entity_change` of entity `id`.
    async fn change(remote: &mut TestRemote, id: &str) -> Value {
        loop {
            let event = remote
                .expect_event("entity_change")
                .await
                .expect("an event");
            if event["msg_data"]["entity_id"] == id {
                return event["msg_data"]["attributes"].clone();
            }
        }
    }

    /// The state of the next `entity_change` of entity `id` that has a state.
    async fn state(remote: &mut TestRemote, id: &str) -> Value {
        loop {
            let attributes = change(remote, id).await;
            if let Some(state) = attributes.get("state") {
                return state.clone();
            }
        }
    }

    async fn stop(driver: TestDriver, remotes: impl IntoIterator<Item = TestRemote>) {
        for remote in remotes {
            remote.close().await;
        }
        driver.stop().await.expect("a clean stop");
    }

    fn device() -> DeviceConfig {
        crate::config_store::tests::device()
    }

    /// A change of the media player state.
    fn with_state(state: S) -> PlayerChange {
        PlayerChange {
            state: Some(state),
            ..PlayerChange::default()
        }
    }

    /// A change of other attributes of the media player.
    fn with(update: MediaPlayerUpdate) -> PlayerChange {
        PlayerChange {
            update: Some(update),
            ..PlayerChange::default()
        }
    }

    /// A change of the media title.
    fn with_title(title: &str) -> PlayerChange {
        with(MediaPlayerUpdate::new().title(title))
    }

    #[test]
    fn connection_maps_each_status() {
        use DeviceConnection as C;
        use DeviceStatus as D;
        let cases = [
            (D::Connected, false, Some(C::Connected)),
            (D::Connected, true, Some(C::Connected)),
            (D::Connecting, false, None),
            (D::Connecting, true, None),
            (D::Disconnected, false, Some(C::Disconnected)),
            (D::Disconnected, true, Some(C::Unreachable)),
            (D::AuthError, false, Some(C::Unauthorized)),
            (D::AuthError, true, Some(C::Unauthorized)),
        ];
        for (status, wanted, expected) in cases {
            assert_eq!(
                connection(status, wanted),
                expected,
                "{status:?} wanted {wanted}"
            );
        }
    }

    #[test]
    fn select_and_sensor_kinds_index_their_entities() {
        for (i, &kind) in SelectKind::VARIANTS.iter().enumerate() {
            assert_eq!(i, kind as usize, "{kind:?}");
        }
        for (i, &kind) in SensorKind::VARIANTS.iter().enumerate() {
            assert_eq!(i, kind as usize, "{kind:?}");
        }
    }

    /// A wake connects, standby disconnects, and the wake after the standby connects again. A
    /// second Remote that starts to use a wanted device connects again: the actor reads the
    /// state again.
    #[tokio::test]
    async fn a_wake_connects_and_standby_disconnects() {
        let cfg = device();
        let (driver, mut link) = linked(&cfg).await;
        let mut remote = driver.remote().await;
        let player = EntityKind::MediaPlayer.entity_id(&cfg.key);
        subscribe(&mut remote, &[&player]).await;
        assert_eq!("Connect", link.actor.next().await);
        event(&mut remote, "enter_standby").await;
        assert_eq!("Disconnect", link.actor.next().await);
        event(&mut remote, "exit_standby").await;
        assert_eq!("Connect", link.actor.next().await);
        let mut second = driver.remote().await;
        subscribe(&mut second, &[&player]).await;
        assert_eq!("Connect", link.actor.next().await);
        // Time for a message that must not come.
        tokio::time::sleep(QUIET).await;
        assert!(link.actor.idle());
        stop(driver, [remote, second]).await;
    }

    /// A panic of the link ends its task and is reported with the key of the device.
    #[tokio::test]
    async fn a_panic_of_the_link_is_reported() {
        local(async {
            let cfg = device();
            let driver = TestDriver::start().await;
            let (device, wanted, entities) = add_device(&driver, &cfg).await;
            let (actor, _rx) = mpsc::unbounded_channel();
            let (events, events_rx) = sink();
            let pairing = LostPairings::default().mark(cfg.key.as_str().into());
            let link = DeviceLink::new(
                device,
                wanted,
                entities,
                DeviceAddr::new(actor),
                events_rx,
                pairing,
            );
            let key: Arc<str> = cfg.key.as_str().into();
            let (tx, mut panics) = mpsc::unbounded_channel();
            PanicReport::new(key.clone(), tx).spawn_local(Part::Link, link.run());
            events.send_event(DeviceEvent::Panic);
            let panicked = tokio::time::timeout(WAIT_LIMIT, panics.recv())
                .await
                .expect("a report in time")
                .expect("a report");
            assert!(Arc::ptr_eq(&key, &panicked.key));
            assert_eq!(Part::Link, panicked.part);
            stop(driver, []).await;
        })
        .await;
    }

    /// `Connecting` and a disconnect that was asked for keep the states. A lost connection makes
    /// the entities unavailable.
    #[tokio::test]
    async fn a_requested_disconnect_keeps_the_states() {
        let cfg = device();
        let (driver, link) = linked(&cfg).await;
        let mut remote = driver.remote().await;
        let player = EntityKind::MediaPlayer.entity_id(&cfg.key);
        subscribe(&mut remote, &[&player]).await;
        link.status(DeviceStatus::Connected, true);
        link.player(with_state(S::Playing));
        assert_eq!("PLAYING", state(&mut remote, &player).await);
        link.status(DeviceStatus::Connecting, true);
        link.status(DeviceStatus::Disconnected, false);
        // The next change of the player is this title: no state came before it.
        link.player(with_title("Song"));
        assert_eq!(
            json!({ "media_title": "Song" }),
            change(&mut remote, &player).await
        );
        // A connection that is lost while it is wanted.
        link.status(DeviceStatus::Disconnected, true);
        assert_eq!("UNAVAILABLE", state(&mut remote, &player).await);
        stop(driver, [remote]).await;
    }

    /// A new connection is shown after the next changes of the device, so that the Remote does
    /// not get the state from before the connection first. Without changes, it is shown after
    /// [`CONNECTED_HOLD`].
    #[tokio::test]
    async fn connected_waits_for_the_next_changes() {
        let cfg = device();
        let (driver, link) = linked(&cfg).await;
        let mut remote = driver.remote().await;
        let player = EntityKind::MediaPlayer.entity_id(&cfg.key);
        subscribe(&mut remote, &[&player]).await;
        link.player(with_state(S::Paused));
        assert_eq!("PAUSED", state(&mut remote, &player).await);
        link.status(DeviceStatus::Disconnected, true);
        assert_eq!("UNAVAILABLE", state(&mut remote, &player).await);

        link.status(DeviceStatus::Connected, true);
        link.player(with_state(S::Playing));
        assert_eq!("PLAYING", state(&mut remote, &player).await);
        // The next change of the player is this title: the state came once.
        link.player(with_title("Song"));
        assert_eq!(
            json!({ "media_title": "Song" }),
            change(&mut remote, &player).await
        );

        // Changes that are queued together are all applied before the connection is shown: the
        // actor can send a power change just before the changes of the connection.
        // The test sends them before the link runs: the test runtime has one thread.
        link.player(with_state(S::Paused));
        assert_eq!("PAUSED", state(&mut remote, &player).await);
        link.status(DeviceStatus::Disconnected, true);
        assert_eq!("UNAVAILABLE", state(&mut remote, &player).await);
        link.status(DeviceStatus::Connected, true);
        link.player(with(MediaPlayerUpdate::new().artist("Band")));
        link.player(with_state(S::Playing));
        assert_eq!("PLAYING", state(&mut remote, &player).await);
        // The next change of the player is this title: the state came once.
        link.player(with_title("Other song"));
        assert_eq!(
            json!({ "media_title": "Other song" }),
            change(&mut remote, &player).await
        );

        // A status before the next changes ends the hold.
        link.status(DeviceStatus::Disconnected, true);
        assert_eq!("UNAVAILABLE", state(&mut remote, &player).await);
        link.status(DeviceStatus::Connected, true);
        link.status(DeviceStatus::Disconnected, true);
        // Time for a connected state that must not come after the hold.
        tokio::time::sleep(CONNECTED_HOLD + QUIET).await;
        link.player(with_title("Other"));
        assert_eq!(
            json!({ "media_title": "Other" }),
            change(&mut remote, &player).await
        );

        let start = std::time::Instant::now();
        link.status(DeviceStatus::Connected, true);
        assert_eq!("PLAYING", state(&mut remote, &player).await);
        assert!(start.elapsed() >= CONNECTED_HOLD, "{:?}", start.elapsed());
        stop(driver, [remote]).await;
    }

    /// A wake and a standby before the link looks: the device is not wanted, so no connect.
    #[tokio::test]
    async fn a_fast_wake_and_standby_does_not_connect() {
        let cfg = device();
        let driver = TestDriver::start().await;
        let (device, wanted, entities) = add_device(&driver, &cfg).await;
        let probe = wanted.clone();
        let mut remote = driver.remote().await;
        let player = EntityKind::MediaPlayer.entity_id(&cfg.key);
        subscribe(&mut remote, &[&player]).await;
        until("the device is wanted", || probe.get()).await;
        event(&mut remote, "enter_standby").await;
        until("the device is not wanted", || !probe.get()).await;
        let mut link = Link::start(device, wanted, entities);
        // Time for a connect or disconnect that must not come.
        tokio::time::sleep(QUIET).await;
        assert!(link.actor.idle());
        stop(driver, [remote]).await;
    }

    /// A standby before the start of the link does not disconnect the `Connect` of the next
    /// wake.
    #[tokio::test]
    async fn a_standby_before_the_connect_does_not_disconnect() {
        let cfg = device();
        let driver = TestDriver::start().await;
        let (device, wanted, entities) = add_device(&driver, &cfg).await;
        let probe = wanted.clone();
        let mut remote = driver.remote().await;
        let player = EntityKind::MediaPlayer.entity_id(&cfg.key);
        subscribe(&mut remote, &[&player]).await;
        until("the device is wanted", || probe.get()).await;
        event(&mut remote, "enter_standby").await;
        until("the device is not wanted", || !probe.get()).await;
        let mut link = Link::start(device, wanted, entities);
        event(&mut remote, "exit_standby").await;
        assert_eq!("Connect", link.actor.next().await);
        // Time for a disconnect that must not come.
        tokio::time::sleep(QUIET).await;
        assert!(link.actor.idle());
        stop(driver, [remote]).await;
    }

    /// `enter_standby` and `exit_standby` that the link finds at once, as a driver that was
    /// suspended with the Remote does: the link sends only `StandbyEnded`. Its `Connect` stays
    /// open, so a later standby disconnects.
    #[tokio::test]
    async fn a_quick_standby_sends_standby_ended() {
        let cfg = device();
        let (driver, mut link) = linked(&cfg).await;
        let mut remote = driver.remote().await;
        let player = EntityKind::MediaPlayer.entity_id(&cfg.key);
        subscribe(&mut remote, &[&player]).await;
        assert_eq!("Connect", link.actor.next().await);
        link.suspended_standby(&mut remote).await;
        assert_eq!("StandbyEnded", link.actor.next().await);
        // Time for a message that must not come.
        tokio::time::sleep(QUIET).await;
        assert!(link.actor.idle());
        event(&mut remote, "enter_standby").await;
        assert_eq!("Disconnect", link.actor.next().await);
        stop(driver, [remote]).await;
    }

    /// A wake of a link that has no open `Connect` takes the releases so far as seen, also after
    /// the start of the link. A wake with an open `Connect` keeps them.
    #[tokio::test]
    async fn a_wake_without_a_connect_takes_the_releases_as_seen() {
        let cfg = device();
        let driver = TestDriver::start().await;
        let (device, wanted, entities) = add_device(&driver, &cfg).await;
        let (woken, mut unwanted) = (wanted.clone(), wanted.clone());
        let (tx, rx) = mpsc::unbounded_channel();
        let mut actor = FakeActor(rx);
        let pairing = LostPairings::default().mark(device.id().into());
        let (_events, events_rx) = sink();
        let link = DeviceLink::new(
            device,
            wanted,
            entities,
            DeviceAddr::new(tx),
            events_rx,
            pairing,
        );
        let mut remote = driver.remote().await;
        let player = EntityKind::MediaPlayer.entity_id(&cfg.key);
        subscribe(&mut remote, &[&player]).await;
        // A release, and the device is wanted again.
        let quick_standby = async |remote: &mut TestRemote| {
            until("the device is wanted", || woken.get()).await;
            event(remote, "enter_standby").await;
            until("the device is not wanted", || !woken.get()).await;
            event(remote, "exit_standby").await;
            until("the device is wanted again", || woken.get()).await;
        };
        quick_standby(&mut remote).await;
        assert!(link.wake(&woken, &mut unwanted, false), "Connect sent");
        assert_eq!("Connect", actor.next().await);
        assert!(
            unwanted.released().now_or_never().is_none(),
            "taken as seen"
        );
        quick_standby(&mut remote).await;
        assert!(link.wake(&woken, &mut unwanted, true));
        assert_eq!("Connect", actor.next().await);
        let kept = unwanted.released().now_or_never();
        assert!(matches!(kept, Some(Ok(()))), "the release is kept");
        stop(driver, [remote]).await;
    }

    /// A link that does not run, for calls of its methods, with the actor that it sends to.
    fn link_for_calls(
        device: DeviceHandle,
        wanted: Wanted,
        entities: Entities,
    ) -> (DeviceLink, FakeActor) {
        let (tx, rx) = mpsc::unbounded_channel();
        let pairing = LostPairings::default().mark(device.id().into());
        let (_events, events_rx) = sink();
        let actor = DeviceAddr::new(tx);
        let link = DeviceLink::new(device, wanted, entities, actor, events_rx, pairing);
        (link, FakeActor(rx))
    }

    /// A release with its wake, after which the device is wanted, sends only `StandbyEnded`, and
    /// the `Connect` of the link stays open. A release without a wake sends `Disconnect` only.
    #[tokio::test]
    async fn a_release_with_its_wake_sends_one_message() {
        let cfg = device();
        let driver = TestDriver::start().await;
        let (device, wanted, entities) = add_device(&driver, &cfg).await;
        let (probe, mut woken, mut unwanted) = (wanted.clone(), wanted.clone(), wanted.clone());
        let (mut link, mut actor) = link_for_calls(device, wanted, entities);
        let mut remote = driver.remote().await;
        let player = EntityKind::MediaPlayer.entity_id(&cfg.key);
        subscribe(&mut remote, &[&player]).await;
        until("the device is wanted", || probe.get()).await;
        // The wake of the subscription.
        assert!(matches!(woken.woken().now_or_never(), Some(Ok(()))));
        event(&mut remote, "enter_standby").await;
        until("the device is not wanted", || !probe.get()).await;
        event(&mut remote, "exit_standby").await;
        until("the device is wanted again", || probe.get()).await;
        assert!(matches!(unwanted.released().now_or_never(), Some(Ok(()))));
        assert!(
            link.release(&mut woken, &mut unwanted),
            "the Connect stays open"
        );
        assert_eq!(vec!["StandbyEnded"], actor.queued());
        event(&mut remote, "enter_standby").await;
        until("the device is not wanted", || !probe.get()).await;
        assert!(matches!(unwanted.released().now_or_never(), Some(Ok(()))));
        assert!(!link.release(&mut woken, &mut unwanted), "no Connect");
        assert_eq!(vec!["Disconnect"], actor.queued());
        stop(driver, [remote]).await;
    }

    /// A release with its wake takes the releases up to the wake as seen: a second standby and
    /// wake before the call count with the first, so the link does not find them again.
    #[tokio::test]
    async fn a_release_with_its_wake_takes_the_releases_as_seen() {
        let cfg = device();
        let driver = TestDriver::start().await;
        let (device, wanted, entities) = add_device(&driver, &cfg).await;
        let (probe, mut woken, mut unwanted) = (wanted.clone(), wanted.clone(), wanted.clone());
        let (mut link, mut actor) = link_for_calls(device, wanted, entities);
        let mut remote = driver.remote().await;
        let player = EntityKind::MediaPlayer.entity_id(&cfg.key);
        subscribe(&mut remote, &[&player]).await;
        until("the device is wanted", || probe.get()).await;
        // The wake of the subscription.
        assert!(matches!(woken.woken().now_or_never(), Some(Ok(()))));
        for second in [false, true] {
            event(&mut remote, "enter_standby").await;
            until("the device is not wanted", || !probe.get()).await;
            event(&mut remote, "exit_standby").await;
            until("the device is wanted again", || probe.get()).await;
            if !second {
                // As the loop of the link takes the release that it hands to `release`.
                assert!(matches!(unwanted.released().now_or_never(), Some(Ok(()))));
            }
        }
        assert!(
            link.release(&mut woken, &mut unwanted),
            "the Connect stays open"
        );
        assert_eq!(vec!["StandbyEnded"], actor.queued());
        assert!(
            unwanted.released().now_or_never().is_none(),
            "no release waits"
        );
        stop(driver, [remote]).await;
    }

    /// A release with a wake and a second release before the link looks: the device is not
    /// wanted, so the link sends `Disconnect`, and its `Connect` is not open anymore.
    #[tokio::test]
    async fn a_wake_that_is_not_wanted_anymore_disconnects() {
        let cfg = device();
        let driver = TestDriver::start().await;
        let (device, wanted, entities) = add_device(&driver, &cfg).await;
        let (probe, mut woken, mut unwanted) = (wanted.clone(), wanted.clone(), wanted.clone());
        let (mut link, mut actor) = link_for_calls(device, wanted, entities);
        let mut remote = driver.remote().await;
        let player = EntityKind::MediaPlayer.entity_id(&cfg.key);
        subscribe(&mut remote, &[&player]).await;
        until("the device is wanted", || probe.get()).await;
        // The wake of the subscription.
        assert!(matches!(woken.woken().now_or_never(), Some(Ok(()))));
        event(&mut remote, "enter_standby").await;
        until("the device is not wanted", || !probe.get()).await;
        event(&mut remote, "exit_standby").await;
        until("the device is wanted again", || probe.get()).await;
        event(&mut remote, "enter_standby").await;
        until("the device is not wanted again", || !probe.get()).await;
        assert!(matches!(unwanted.released().now_or_never(), Some(Ok(()))));
        assert!(!link.release(&mut woken, &mut unwanted), "no Connect");
        assert_eq!(vec!["Disconnect"], actor.queued());
        stop(driver, [remote]).await;
    }

    /// A device that is added while a Remote uses it, for example by the setup, gets connected
    /// at the start of its link. A standby after the start disconnects it.
    #[tokio::test]
    async fn a_device_added_while_a_remote_is_connected_gets_connected() {
        let cfg = device();
        let driver = TestDriver::start().await;
        let mut remote = driver.remote().await;
        let player = EntityKind::MediaPlayer.entity_id(&cfg.key);
        subscribe(&mut remote, &[&player]).await;
        let (device, wanted, entities) = add_device(&driver, &cfg).await;
        let probe = wanted.clone();
        until("the device is wanted", || probe.get()).await;
        let mut link = Link::start(device, wanted, entities);
        assert_eq!("Connect", link.actor.next().await);
        // Time for a second connect that must not come.
        tokio::time::sleep(QUIET).await;
        assert!(link.actor.idle());
        event(&mut remote, "enter_standby").await;
        assert_eq!("Disconnect", link.actor.next().await);
        stop(driver, [remote]).await;
    }

    /// The position of the media player goes through the pre-filter: a pair without a time gets
    /// the time of now, and a pair with the same start is not reported.
    #[tokio::test]
    async fn the_link_filters_the_position() {
        let cfg = device();
        let (driver, link) = linked(&cfg).await;
        let mut remote = driver.remote().await;
        let player = EntityKind::MediaPlayer.entity_id(&cfg.key);
        subscribe(&mut remote, &[&player]).await;
        link.player(PlayerChange {
            state: Some(S::Playing),
            duration: Some(300),
            position: Some(Position {
                seconds: 10,
                at: None,
            }),
            ..PlayerChange::default()
        });
        let first = change(&mut remote, &player).await;
        assert_eq!(json!(10), first["media_position"], "{first}");
        let time: jiff::Timestamp = first["media_position_updated_at"]
            .as_str()
            .expect("a time")
            .parse()
            .expect("a valid time");
        let later = time
            .checked_add(jiff::SignedDuration::from_secs(1))
            .expect("time");
        link.player(PlayerChange {
            position: Some(Position {
                seconds: 11,
                at: Some(later),
            }),
            ..PlayerChange::default()
        });
        // The next change of the player is this title: the pair with the same start was taken
        // out.
        link.player(with_title("Song"));
        assert_eq!(
            json!({ "media_title": "Song" }),
            change(&mut remote, &player).await
        );
        stop(driver, [remote]).await;
    }

    /// A clear of the media reaches the Remote as `null` values with the state. The next pair
    /// goes out, also with the same start as the pair before the clear.
    #[tokio::test]
    async fn the_link_clears_the_media() {
        let cfg = device();
        let (driver, link) = linked(&cfg).await;
        let mut remote = driver.remote().await;
        let player = EntityKind::MediaPlayer.entity_id(&cfg.key);
        subscribe(&mut remote, &[&player]).await;
        let at: jiff::Timestamp = "2026-12-11T10:00:00Z".parse().expect("time");
        let playing = || PlayerChange {
            update: Some(MediaPlayerUpdate::new().title("Song")),
            state: Some(S::Playing),
            duration: Some(300),
            position: Some(Position {
                seconds: 10,
                at: Some(at),
            }),
            ..PlayerChange::default()
        };
        link.player(playing());
        assert_eq!(
            json!(10),
            change(&mut remote, &player).await["media_position"]
        );
        link.player(PlayerChange {
            clear_media: true,
            ..with_state(S::Off)
        });
        let cleared = change(&mut remote, &player).await;
        assert_eq!(json!("OFF"), cleared["state"], "{cleared}");
        for key in [
            "media_title",
            "media_duration",
            "media_position",
            "media_position_updated_at",
        ] {
            assert_eq!(Value::Null, cleared[key], "{key}");
        }
        link.player(playing());
        let again = change(&mut remote, &player).await;
        assert_eq!(json!(10), again["media_position"], "{again}");
        assert_eq!(json!("Song"), again["media_title"], "{again}");
        stop(driver, [remote]).await;
    }

    /// A wake, a standby that the link finds with its end, and a new connection make the link
    /// send the next pair, also with the same start.
    #[tokio::test]
    async fn a_wake_and_a_connection_send_the_next_pair() {
        let cfg = device();
        let (driver, mut link) = linked(&cfg).await;
        let mut remote = driver.remote().await;
        let player = EntityKind::MediaPlayer.entity_id(&cfg.key);
        subscribe(&mut remote, &[&player]).await;
        assert_eq!("Connect", link.actor.next().await);
        let start: jiff::Timestamp = "2026-12-11T10:00:00Z".parse().expect("time");
        // A pair at `seconds` with the start of the first pair.
        let playing = |seconds: u32| PlayerChange {
            state: Some(S::Playing),
            duration: Some(300),
            position: Some(Position {
                seconds,
                at: Some(
                    start
                        .checked_add(jiff::SignedDuration::from_secs(i64::from(seconds)))
                        .expect("time"),
                ),
            }),
            ..PlayerChange::default()
        };
        // The pair at `seconds` is filtered: the next change of the player is the title.
        let filtered = async |link: &Link, remote: &mut TestRemote, seconds| {
            link.player(playing(seconds));
            link.player(with_title(&format!("Song {seconds}")));
            let left = change(remote, &player).await;
            assert_eq!(json!({ "media_title": format!("Song {seconds}") }), left);
        };
        link.player(playing(10));
        assert_eq!(
            json!(10),
            change(&mut remote, &player).await["media_position"]
        );
        filtered(&link, &mut remote, 11).await;

        // A standby that the link finds with its end.
        link.suspended_standby(&mut remote).await;
        assert_eq!("StandbyEnded", link.actor.next().await);
        link.player(playing(12));
        assert_eq!(
            json!(12),
            change(&mut remote, &player).await["media_position"]
        );
        filtered(&link, &mut remote, 13).await;

        event(&mut remote, "enter_standby").await;
        assert_eq!("Disconnect", link.actor.next().await);
        event(&mut remote, "exit_standby").await;
        assert_eq!("Connect", link.actor.next().await);
        link.player(playing(20));
        assert_eq!(
            json!(20),
            change(&mut remote, &player).await["media_position"]
        );
        filtered(&link, &mut remote, 21).await;

        link.status(DeviceStatus::Connected, true);
        link.player(playing(30));
        assert_eq!(
            json!(30),
            change(&mut remote, &player).await["media_position"]
        );
        filtered(&link, &mut remote, 31).await;
        stop(driver, [remote]).await;
    }

    /// Changes of each entity kind reach that entity.
    #[tokio::test]
    async fn changes_reach_their_entity() {
        let cfg = device();
        let (driver, mut link) = linked(&cfg).await;
        let mut remote = driver.remote().await;
        let sensor = EntityKind::Sensor(SensorKind::Genre).entity_id(&cfg.key);
        let select = EntityKind::Select(SelectKind::Repeat).entity_id(&cfg.key);
        let remote_id = EntityKind::Remote.entity_id(&cfg.key);
        let voice_id = EntityKind::VoiceAssistant.entity_id(&cfg.key);
        subscribe(&mut remote, &[&sensor, &select, &remote_id, &voice_id]).await;
        assert_eq!("Connect", link.actor.next().await);
        let genre = SensorUpdate::new().value("Jazz");
        link.change(Change::Sensor(SensorKind::Genre, genre));
        assert_eq!("Jazz", change(&mut remote, &sensor).await["value"]);
        let all = SelectUpdate::new().current_option("All");
        link.change(Change::Select(SelectKind::Repeat, all));
        assert_eq!("All", change(&mut remote, &select).await["current_option"]);
        link.change(Change::Remote(RemoteState::On.into()));
        assert_eq!("ON", state(&mut remote, &remote_id).await);
        link.change(Change::VoiceAssistant(VoiceAssistantState::Off.into()));
        assert_eq!("OFF", state(&mut remote, &voice_id).await);
        assert!(link.actor.idle());
        stop(driver, [remote]).await;
    }

    /// The link ends when the actor drops its sender of the events, when the device is removed,
    /// or when the driver stops.
    #[tokio::test]
    async fn the_link_ends_with_the_actor_or_the_driver() {
        let cfg = device();
        let (driver, link) = linked(&cfg).await;
        let Link { events, run, .. } = link;
        drop(events);
        tokio::time::timeout(WAIT_LIMIT, run)
            .await
            .expect("the link ends in time")
            .expect("the link does not panic");
        driver.stop().await.expect("a clean stop");

        let driver = TestDriver::start().await;
        let (device, wanted, entities) = add_device(&driver, &cfg).await;
        let link = Link::start(device.clone(), wanted, entities);
        device.remove().await.expect("remove the device");
        link.ended().await;
        driver.stop().await.expect("a clean stop");

        let (driver, link) = linked(&cfg).await;
        driver.stop().await.expect("a clean stop");
        link.ended().await;
    }
}
