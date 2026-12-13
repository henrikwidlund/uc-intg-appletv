// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! The link of one Apple TV: connects the device actor to the device in `ucr-integration`.
//!
//! - A Remote starts to use the device ([`Wanted::woken`]): the actor gets [`Connect`], if the
//!   device is wanted at that moment. It connects, or reads the state again when connected.
//! - The device is not wanted after a [`Connect`] of the link ([`Wanted::wait_for`] `false`):
//!   the actor gets [`Disconnect`]. The link waits for the value, not for a change, so a short
//!   wake that ends while the link handles an event is not missed.
//! - [`DeviceEvent::Changes`]: the attributes go through the position pre-filter (media player)
//!   and the converters to [`EntityHandle::update`].
//! - [`DeviceEvent::Status`]: [`DeviceHandle::set_connection`], see [`connection`]. A new
//!   connection is shown after the next changes of the device, see [`CONNECTED_HOLD`].

#![cfg_attr(not(test), allow(dead_code))]

use crate::device::{Connect, DeviceAddr, DeviceEvent, DeviceStatus, Disconnect};
use crate::driver::position::PositionFilter;
use crate::entities::{
    EntityKind, SelectKind, SensorKind, media_player, remote, select, sensor, voice,
};
use futures::FutureExt;
use serde_json::{Map, Value};
use std::time::Duration;
use strum::VariantArray;
use tokio::sync::mpsc;
use tokio::time::Instant;
use ucr_integration::entity::{
    EntityHandle, EntityKind as LibKind, MediaPlayer, Remote, Select, Sensor, VoiceAssistant,
};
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
/// [`DeviceStatus::Connecting`] keeps the last connection: the library would show the entities
/// as unavailable for each short connect. A connection that was lost or could not be made, or a
/// reconnect for a new configuration, is `Disconnected` with `wanted`, and shows the entities as
/// unavailable. A disconnect that was asked for keeps their state. The link shows `Connected`
/// after the next changes of the device, see [`CONNECTED_HOLD`].
pub const fn connection(status: DeviceStatus, wanted: bool) -> Option<DeviceConnection> {
    match status {
        DeviceStatus::Connected => Some(DeviceConnection::Connected),
        DeviceStatus::Connecting => None,
        DeviceStatus::Disconnected if wanted => Some(DeviceConnection::Unreachable),
        DeviceStatus::Disconnected => Some(DeviceConnection::Disconnected),
        DeviceStatus::AuthError => Some(DeviceConnection::Unreachable),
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
}

impl DeviceLink {
    /// A link for `device`. Take `wanted` with [`DeviceHandle::wanted`] right after the device was
    /// added, before its entities: a Remote can start to use the device as soon as it has an
    /// entity.
    pub fn new(
        device: DeviceHandle,
        wanted: Wanted,
        entities: Entities,
        actor: DeviceAddr,
        events: mpsc::UnboundedReceiver<DeviceEvent>,
    ) -> Self {
        Self {
            device,
            wanted,
            entities,
            actor,
            events,
            position: PositionFilter::default(),
        }
    }

    /// Runs the link until the device is removed, the driver stops, or the actor drops its
    /// sender of the events. At the start, the actor gets [`Connect`] if the device is wanted.
    pub async fn run(mut self) {
        // One clone for each wait: each keeps what it has seen.
        let mut woken = self.wanted.clone();
        let mut unwanted = self.wanted.clone();
        // A wake before the start is handled by the start.
        let _ = woken.woken().now_or_never();
        // The link sent `Connect`, and no `Disconnect` after it.
        let mut asked = self.wake(&woken);
        let hold = tokio::time::sleep(Duration::ZERO);
        tokio::pin!(hold);
        let mut holding = Hold::Off;
        loop {
            let result = tokio::select! {
                biased;
                event = self.events.recv() => match event {
                    Some(event) => self.handle_queued(event, &mut holding, hold.as_mut()).await,
                    None => break,
                },
                () = &mut hold, if holding == Hold::Waiting => {
                    holding = Hold::Off;
                    self.device.set_connection(DeviceConnection::Connected).await
                }
                woke = woken.woken() => woke.map(|()| asked |= self.wake(&woken)),
                gone = unwanted.wait_for(false), if asked => gone.map(|()| {
                    asked = false;
                    self.actor.do_send(Disconnect);
                }),
            };
            // The device was removed, or the driver stopped.
            if result.is_err() {
                break;
            }
        }
    }

    /// Send [`Connect`] if the device is wanted. Returns whether it was sent.
    fn wake(&self, wanted: &Wanted) -> bool {
        let connect = wanted.get();
        if connect {
            self.actor.do_send(Connect);
        }
        connect
    }

    /// Handle `first` and the events that are queued after it. Then show a held
    /// [`DeviceConnection::Connected`] if changes came.
    async fn handle_queued(
        &mut self,
        first: DeviceEvent,
        holding: &mut Hold,
        mut hold: std::pin::Pin<&mut tokio::time::Sleep>,
    ) -> Result<(), Error> {
        self.event(first, holding, hold.as_mut()).await?;
        while let Ok(event) = self.events.try_recv() {
            self.event(event, holding, hold.as_mut()).await?;
        }
        if *holding == Hold::Changed {
            *holding = Hold::Off;
            self.device
                .set_connection(DeviceConnection::Connected)
                .await?;
        }
        Ok(())
    }

    /// Handle an event of the actor. A [`DeviceStatus::Connected`] is held until changes come,
    /// at most until `hold` ends.
    async fn event(
        &mut self,
        event: DeviceEvent,
        holding: &mut Hold,
        hold: std::pin::Pin<&mut tokio::time::Sleep>,
    ) -> Result<(), Error> {
        match event {
            DeviceEvent::Changes { changes, .. } => {
                for (kind, attrs) in changes {
                    self.update(kind, attrs).await?;
                }
                if *holding == Hold::Waiting {
                    *holding = Hold::Changed;
                }
            }
            DeviceEvent::Status { status, wanted, .. } => {
                *holding = Hold::Off;
                if status == DeviceStatus::Connected {
                    *holding = Hold::Waiting;
                    hold.reset(Instant::now() + CONNECTED_HOLD);
                } else if let Some(connection) = connection(status, wanted) {
                    self.device.set_connection(connection).await?;
                }
            }
            // The link does not use them: the configuration and `Settled` are handled outside
            // the link.
            DeviceEvent::Config { .. } | DeviceEvent::Settled { .. } => {}
        }
        Ok(())
    }

    /// Report the attributes of one entity to the library.
    async fn update(
        &mut self,
        kind: EntityKind,
        mut attrs: Map<String, Value>,
    ) -> Result<(), Error> {
        let e = &self.entities;
        match kind {
            EntityKind::MediaPlayer => {
                self.position.apply(&mut attrs);
                report(&e.media_player, media_player::update(attrs)).await
            }
            EntityKind::Remote => report(&e.remote, remote::update(attrs)).await,
            EntityKind::VoiceAssistant => report(&e.voice, voice::update(attrs)).await,
            EntityKind::Select(k) => report(&e.selects[k as usize], select::update(attrs)).await,
            EntityKind::Sensor(k) => report(&e.sensors[k as usize], sensor::update(attrs)).await,
        }
    }
}

/// Report `update` of an entity, if there is one.
async fn report<K: LibKind>(
    entity: &EntityHandle<K>,
    update: Option<K::Update>,
) -> Result<(), Error> {
    match update {
        Some(update) => entity.update(update).await,
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config_store::DeviceConfig;
    use crate::device::DeviceMsg;
    use crate::test_support::{TestDriver, WAIT_LIMIT, until};
    use serde_json::json;
    use std::sync::Arc;
    use ucr_integration::entity::{CommandError, NoCommands};
    use ucr_integration::voice::{VoiceError, VoiceSession};
    use ucr_integration_testing::RemoteSimulator;

    /// Time for a message of the link that must not come.
    const QUIET: Duration = Duration::from_millis(300);

    /// A handler that accepts each command.
    async fn accept<K: LibKind>(_: EntityHandle<K>, _: K::Command) -> Result<(), CommandError> {
        Ok(())
    }

    /// Adds the entities of `cfg` to `device`, with handlers that accept each command.
    async fn add_entities(device: &DeviceHandle, cfg: &DeviceConfig) -> Entities {
        let media_player = device
            .add_entity(media_player::entity(cfg), accept::<MediaPlayer>)
            .await
            .expect("media player");
        let remote = device
            .add_entity(remote::entity(cfg), accept::<Remote>)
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

    /// Plays the device actor: reads the messages that the link sends.
    struct FakeActor(mpsc::UnboundedReceiver<DeviceMsg>);

    impl FakeActor {
        /// The name of the next message.
        async fn next(&mut self) -> &'static str {
            let msg = tokio::time::timeout(WAIT_LIMIT, self.0.recv())
                .await
                .expect("a message for the actor in time")
                .expect("the link keeps the address");
            match msg {
                DeviceMsg::Connect => "Connect",
                DeviceMsg::Disconnect => "Disconnect",
                _ => "another message",
            }
        }

        /// No message waits.
        fn idle(&mut self) -> bool {
            self.0.try_recv().is_err()
        }
    }

    /// A running link.
    struct Link {
        actor: FakeActor,
        events: mpsc::UnboundedSender<DeviceEvent>,
        key: Arc<str>,
        run: tokio::task::JoinHandle<()>,
    }

    impl Link {
        fn start(device: DeviceHandle, wanted: Wanted, entities: Entities) -> Self {
            let key: Arc<str> = device.id().into();
            let (tx, rx) = mpsc::unbounded_channel();
            let (events, events_rx) = mpsc::unbounded_channel();
            let link = DeviceLink::new(device, wanted, entities, DeviceAddr::new(tx), events_rx);
            let run = tokio::spawn(link.run());
            Self {
                actor: FakeActor(rx),
                events,
                key,
                run,
            }
        }

        fn send(&self, event: DeviceEvent) {
            self.events.send(event).expect("the link runs");
        }

        fn status(&self, status: DeviceStatus, wanted: bool) {
            let key = self.key.clone();
            self.send(DeviceEvent::Status {
                key,
                status,
                wanted,
            });
        }

        /// Changes of the media player.
        fn player(&self, attrs: Value) {
            self.changes(EntityKind::MediaPlayer, attrs);
        }

        /// Changes of the entity `kind`.
        fn changes(&self, kind: EntityKind, attrs: Value) {
            let attrs = attrs.as_object().cloned().expect("object");
            let key = self.key.clone();
            let changes = vec![(kind, attrs)];
            self.send(DeviceEvent::Changes { key, changes });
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
        let driver = TestDriver::start(|builder| builder).await;
        let (device, wanted, entities) = add_device(&driver, cfg).await;
        let link = Link::start(device, wanted, entities);
        (driver, link)
    }

    async fn subscribe(remote: &mut RemoteSimulator, ids: &[&str]) {
        let answer = remote
            .request("subscribe_events", Some(json!({ "entity_ids": ids })))
            .await
            .expect("an answer");
        assert_eq!(200, answer["code"], "{answer}");
    }

    async fn event(remote: &mut RemoteSimulator, msg: &str) {
        remote.send_event(msg, None).await.expect("send the event");
    }

    /// The attributes of the next `entity_change` of entity `id`.
    async fn change(remote: &mut RemoteSimulator, id: &str) -> Value {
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
    async fn state(remote: &mut RemoteSimulator, id: &str) -> Value {
        loop {
            let attributes = change(remote, id).await;
            if let Some(state) = attributes.get("state") {
                return state.clone();
            }
        }
    }

    async fn stop(driver: TestDriver, remotes: impl IntoIterator<Item = RemoteSimulator>) {
        for remote in remotes {
            remote.close().await;
        }
        driver.stop().await.expect("a clean stop");
    }

    fn device() -> DeviceConfig {
        crate::config_store::tests::device()
    }

    #[test]
    fn connection_follows_the_status_and_is_never_connecting() {
        use DeviceConnection as C;
        use DeviceStatus as S;
        let cases = [
            (S::Connected, false, Some(C::Connected)),
            (S::Connected, true, Some(C::Connected)),
            (S::Connecting, false, None),
            (S::Connecting, true, None),
            (S::Disconnected, false, Some(C::Disconnected)),
            (S::Disconnected, true, Some(C::Unreachable)),
            (S::AuthError, false, Some(C::Unreachable)),
            (S::AuthError, true, Some(C::Unreachable)),
        ];
        for (status, wanted, expected) in cases {
            let shown = connection(status, wanted);
            assert_eq!(expected, shown, "{status:?} {wanted}");
            assert_ne!(Some(C::Connecting), shown, "{status:?} {wanted}");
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

    /// A wake connects, standby disconnects, and the wake after the standby connects again.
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
        // Time for a second message that must not come.
        tokio::time::sleep(QUIET).await;
        assert!(link.actor.idle());
        stop(driver, [remote]).await;
    }

    /// A second Remote that starts to use a wanted device connects again: the actor reads the
    /// state again.
    #[tokio::test]
    async fn a_second_remote_wakes_a_wanted_device() {
        let cfg = device();
        let (driver, mut link) = linked(&cfg).await;
        let player = EntityKind::MediaPlayer.entity_id(&cfg.key);
        let mut first = driver.remote().await;
        subscribe(&mut first, &[&player]).await;
        assert_eq!("Connect", link.actor.next().await);
        let mut second = driver.remote().await;
        subscribe(&mut second, &[&player]).await;
        assert_eq!("Connect", link.actor.next().await);
        // Time for a disconnect that must not come.
        tokio::time::sleep(QUIET).await;
        assert!(link.actor.idle());
        stop(driver, [first, second]).await;
    }

    /// A pairing error makes the entities unavailable. The next wake connects, which tries the
    /// pairing again.
    #[tokio::test]
    async fn auth_error_hides_the_entities_and_a_wake_connects() {
        let cfg = device();
        let (driver, mut link) = linked(&cfg).await;
        let mut remote = driver.remote().await;
        let player = EntityKind::MediaPlayer.entity_id(&cfg.key);
        subscribe(&mut remote, &[&player]).await;
        assert_eq!("Connect", link.actor.next().await);
        link.player(json!({ "state": "PLAYING" }));
        assert_eq!("PLAYING", state(&mut remote, &player).await);
        link.status(DeviceStatus::AuthError, true);
        assert_eq!("UNAVAILABLE", state(&mut remote, &player).await);
        event(&mut remote, "enter_standby").await;
        assert_eq!("Disconnect", link.actor.next().await);
        event(&mut remote, "exit_standby").await;
        assert_eq!("Connect", link.actor.next().await);
        stop(driver, [remote]).await;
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
        link.player(json!({ "state": "PLAYING" }));
        assert_eq!("PLAYING", state(&mut remote, &player).await);
        link.status(DeviceStatus::Connecting, true);
        link.status(DeviceStatus::Disconnected, false);
        // The next change of the player is this title: no state came before it.
        link.player(json!({ "media_title": "Song" }));
        assert_eq!(
            json!({ "media_title": "Song" }),
            change(&mut remote, &player).await
        );
        let states = remote
            .request("get_entity_states", None)
            .await
            .expect("an answer");
        let player_state = states["msg_data"]
            .as_array()
            .expect("states")
            .iter()
            .find(|entity| entity["entity_id"] == player.as_str())
            .map(|entity| entity["attributes"]["state"].clone());
        assert_eq!(Some(json!("PLAYING")), player_state, "{states}");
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
        link.player(json!({ "state": "PAUSED" }));
        assert_eq!("PAUSED", state(&mut remote, &player).await);
        link.status(DeviceStatus::Disconnected, true);
        assert_eq!("UNAVAILABLE", state(&mut remote, &player).await);

        link.status(DeviceStatus::Connected, true);
        link.player(json!({ "state": "PLAYING" }));
        assert_eq!("PLAYING", state(&mut remote, &player).await);
        // The next change of the player is this title: the state came once.
        link.player(json!({ "media_title": "Song" }));
        assert_eq!(
            json!({ "media_title": "Song" }),
            change(&mut remote, &player).await
        );

        // Changes that are queued together are all applied before the connection is shown: the
        // actor can send a power change just before the changes of the connection.
        // The test sends them before the link runs: the test runtime has one thread.
        link.player(json!({ "state": "PAUSED" }));
        assert_eq!("PAUSED", state(&mut remote, &player).await);
        link.status(DeviceStatus::Disconnected, true);
        assert_eq!("UNAVAILABLE", state(&mut remote, &player).await);
        link.status(DeviceStatus::Connected, true);
        link.player(json!({ "media_artist": "Band" }));
        link.player(json!({ "state": "PLAYING" }));
        assert_eq!("PLAYING", state(&mut remote, &player).await);
        // The next change of the player is this title: the state came once.
        link.player(json!({ "media_title": "Other song" }));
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
        link.player(json!({ "media_title": "Other" }));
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
        let driver = TestDriver::start(|builder| builder).await;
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

    /// A device that is added while a Remote uses it, for example by the setup, gets connected
    /// at the start of its link.
    #[tokio::test]
    async fn a_device_added_while_a_remote_is_connected_gets_connected() {
        let cfg = device();
        let driver = TestDriver::start(|builder| builder).await;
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
        stop(driver, [remote]).await;
    }

    /// A device that is wanted at the start of its link and goes to standby later is
    /// disconnected.
    #[tokio::test]
    async fn a_standby_after_the_start_disconnects() {
        let cfg = device();
        let driver = TestDriver::start(|builder| builder).await;
        let (device, wanted, entities) = add_device(&driver, &cfg).await;
        let probe = wanted.clone();
        let mut remote = driver.remote().await;
        let player = EntityKind::MediaPlayer.entity_id(&cfg.key);
        subscribe(&mut remote, &[&player]).await;
        until("the device is wanted", || probe.get()).await;
        let mut link = Link::start(device, wanted, entities);
        assert_eq!("Connect", link.actor.next().await);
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
        link.player(json!({
            "state": "PLAYING",
            "media_position": 10,
            "media_duration": 300,
            "media_position_updated_at": null,
        }));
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
        link.player(json!({
            "media_position": 11,
            "media_position_updated_at": media_player::position_text(later),
        }));
        // The next change of the player is this title: the pair with the same start was taken
        // out.
        link.player(json!({ "media_title": "Song" }));
        assert_eq!(
            json!({ "media_title": "Song" }),
            change(&mut remote, &player).await
        );
        stop(driver, [remote]).await;
    }

    /// Changes of each entity kind reach that entity. `Config` and `Settled` change nothing.
    #[tokio::test]
    async fn changes_reach_their_entity() {
        let cfg = device();
        let (driver, mut link) = linked(&cfg).await;
        let mut remote = driver.remote().await;
        let kind = EntityKind::Sensor(SensorKind::Genre);
        let sensor = kind.entity_id(&cfg.key);
        let select = EntityKind::Select(SelectKind::Repeat).entity_id(&cfg.key);
        let remote_id = EntityKind::Remote.entity_id(&cfg.key);
        let voice_id = EntityKind::VoiceAssistant.entity_id(&cfg.key);
        subscribe(&mut remote, &[&sensor, &select, &remote_id, &voice_id]).await;
        assert_eq!("Connect", link.actor.next().await);
        let key = link.key.clone();
        link.send(DeviceEvent::Config {
            key: key.clone(),
            cfg: cfg.clone(),
            version: 1,
        });
        link.send(DeviceEvent::Settled { key });
        link.changes(kind, json!({ "value": "Jazz" }));
        assert_eq!("Jazz", change(&mut remote, &sensor).await["value"]);
        let select_kind = EntityKind::Select(SelectKind::Repeat);
        link.changes(select_kind, json!({ "current_option": "All" }));
        assert_eq!("All", change(&mut remote, &select).await["current_option"]);
        link.changes(EntityKind::Remote, json!({ "state": "ON" }));
        assert_eq!("ON", state(&mut remote, &remote_id).await);
        link.changes(EntityKind::VoiceAssistant, json!({ "state": "OFF" }));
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

        let driver = TestDriver::start(|builder| builder).await;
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
