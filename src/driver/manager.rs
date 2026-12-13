// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! The device manager: the configured Apple TVs, their device actors and their devices in
//! `ucr-integration`.
//!
//! The manager runs as a local task, see [`Manager::run`]. The setup flow reads and changes the
//! devices and settings through [`ManagerHost`]. The manager also saves the configuration that a
//! device actor finds on the network ([`ConfigChanged`]).
//!
//! Each device has one actor at a time. A restore gives a device a new actor with an empty
//! cache; its library device, entities and subscriptions stay. The command and voice handlers
//! find the current actor through an [`ActorAddr`]. Each actor has its own [`DeviceLink`].

use crate::config_store::{DeviceConfig, DriverSettings, SaveWait};
use crate::device::{
    AppleTvActor, ConfigChanged, DeviceAddr, DeviceCache, DeviceContext, DeviceEvent, DeviceMsg,
    SiriModeChanged, Stop, UpdateConfig,
};
use crate::driver::handlers::{ActorAddr, MediaPlayerHandler, RemoteHandler, SelectHandler};
use crate::driver::link::{DeviceLink, Entities};
use crate::driver::voice::SiriVoice;
use crate::entities::{
    EntityKind, SelectKind, SensorKind, media_player, remote, select, sensor, voice,
};
use crate::logging;
use crate::setup::{DeviceChange, HostState, SaveError};
use log::{info, warn};
use std::collections::HashMap;
use std::io;
use std::sync::Arc;
use strum::VariantArray;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::AbortHandle;
use ucr_integration::entity::NoCommands;
use ucr_integration::{DeviceConnection, DeviceHandle, Error, IntegrationHandle, Wanted};

/// What a new device actor gets.
pub struct ActorStart {
    pub key: Arc<str>,
    pub cfg: DeviceConfig,
    pub cache: DeviceCache,
    pub ctx: Arc<DeviceContext>,
    /// To the link of the device.
    pub events: mpsc::UnboundedSender<DeviceEvent>,
    /// To the manager.
    pub configs: mpsc::UnboundedSender<ConfigChanged>,
}

/// Starts a device actor and returns its address.
pub type StartActor = Box<dyn Fn(ActorStart) -> DeviceAddr>;

/// Starts an [`AppleTvActor`].
pub fn start_apple_tv(start: ActorStart) -> DeviceAddr {
    let ActorStart {
        key,
        cfg,
        cache,
        ctx,
        events,
        configs,
    } = start;
    AppleTvActor::new(key, cfg, cache, ctx, events, configs).start()
}

/// One configured Apple TV.
struct Device {
    /// The key that the current actor got: a [`ConfigChanged`] of an old actor has another key
    /// instance.
    key: Arc<str>,
    cfg: DeviceConfig,
    /// Number of [`UpdateConfig`] messages sent to the current actor.
    cfg_version: u64,
    /// The address of the current actor, for the handlers.
    actor: watch::Sender<DeviceAddr>,
    handle: DeviceHandle,
    entities: Entities,
    /// The link of the current actor.
    link: AbortHandle,
}

impl Device {
    /// Send `msg` to the current actor.
    fn send(&self, msg: impl Into<DeviceMsg>) {
        self.actor.borrow().do_send(msg);
    }

    /// Use `cfg` and send it to the actor.
    fn update_config(&mut self, cfg: DeviceConfig) {
        self.cfg = cfg;
        self.cfg_version += 1;
        self.send(UpdateConfig(self.cfg.clone()));
    }

    /// Stop the link and the actor.
    fn stop(&self, remove_cache: bool) {
        self.link.abort();
        self.send(Stop { remove_cache });
    }
}

/// A request of the setup flow, see [`ManagerHost`].
enum HostRequest {
    State(oneshot::Sender<HostState>),
    ChangeSettings(DriverSettings, oneshot::Sender<()>),
    /// Start the write of the list of the change. Answers the change and the wait for the write.
    Save(
        DeviceChange,
        oneshot::Sender<Result<(DeviceChange, SaveWait), SaveError>>,
    ),
    /// Change the devices in memory after the write. Answers `false` when the library stopped
    /// before the change was done.
    Apply(DeviceChange, oneshot::Sender<bool>),
}

/// The handle of the setup flow to the [`Manager`], which keeps the devices and the settings. The
/// setup flow reads and changes them only through it.
#[derive(Clone)]
pub struct ManagerHost {
    requests: mpsc::UnboundedSender<HostRequest>,
}

/// The requests of a [`ManagerHost`], for [`Manager::run`].
pub struct HostRequests(mpsc::UnboundedReceiver<HostRequest>);

/// A [`ManagerHost`] and the receiver of its requests.
pub fn host() -> (ManagerHost, HostRequests) {
    let (requests, rx) = mpsc::unbounded_channel();
    (ManagerHost { requests }, HostRequests(rx))
}

impl ManagerHost {
    /// Send a request and wait for its answer. `None` if the manager has stopped.
    async fn ask<T>(&self, request: impl FnOnce(oneshot::Sender<T>) -> HostRequest) -> Option<T> {
        let (reply, answer) = oneshot::channel();
        self.requests.send(request(reply)).ok()?;
        answer.await.ok()
    }

    /// The configured devices and the settings. No devices and the default settings when the
    /// manager has stopped.
    pub async fn state(&self) -> HostState {
        self.ask(HostRequest::State).await.unwrap_or_default()
    }

    /// Use the new settings and save them. Only a changed value has an effect: a new debug log
    /// setting changes the log filter, a new Siri mode goes to the devices. A failed save is only
    /// logged.
    pub async fn change_settings(&self, settings: DriverSettings) {
        let _ = self
            .ask(|reply| HostRequest::ChangeSettings(settings, reply))
            .await;
    }

    /// Write the list that [`DeviceChange::saved_list`] gives for the devices in memory, then
    /// change the devices in memory to match it, and queue one more save of them: a device can
    /// have queued an older list during the write. On an error nothing changes. A library
    /// error after the write is only logged, and the devices in memory are then saved as they
    /// are. When the driver stops, the written list stays for the next start, unless a device
    /// queued an older list during the write.
    ///
    /// The setup flow calls it on a task of its own: it runs to its end also when the setup is
    /// aborted or the flow is dropped during the write, so that memory and disk stay the same.
    /// So two calls can run at the same time: the task of an aborted setup can still run when
    /// the next setup saves. The devices in memory change here, not in the flow: the flow can
    /// end with the abort before the write ends.
    ///
    /// # Errors
    ///
    /// [`SaveError::UnknownDevice`] for a change of a device that is not configured, and
    /// [`SaveError::Write`] for a failed write, or when the driver stopped before the write
    /// started.
    pub async fn save_then_apply(&self, change: DeviceChange) -> Result<(), SaveError> {
        let (change, wait) = self
            .ask(|reply| HostRequest::Save(change, reply))
            .await
            .ok_or_else(|| SaveError::Write(io::Error::other("the driver is stopping")))??;
        wait.wait().await.map_err(SaveError::Write)?;
        // The file is written: the change is not lost when the driver stops now.
        let applied = self.ask(|reply| HostRequest::Apply(change, reply)).await;
        if applied != Some(true) {
            info!("the configuration is saved, it applies at the next start");
        }
        Ok(())
    }
}

/// The configured devices, see the module docs.
pub struct Manager {
    integration: IntegrationHandle,
    ctx: Arc<DeviceContext>,
    settings: DriverSettings,
    devices: HashMap<Arc<str>, Device>,
    start_actor: StartActor,
    configs: mpsc::UnboundedSender<ConfigChanged>,
    configs_rx: mpsc::UnboundedReceiver<ConfigChanged>,
}

// The manager runs as a local task: `StartActor` is not `Send`.
#[allow(clippy::future_not_send)]
impl Manager {
    /// A manager with the devices of `config.json`, each with its saved cache. `start_actor`
    /// starts each device actor, see [`start_apple_tv`].
    ///
    /// # Errors
    ///
    /// An error of the library, see [`Self::add`].
    pub async fn new(
        integration: IntegrationHandle,
        ctx: Arc<DeviceContext>,
        settings: DriverSettings,
        start_actor: StartActor,
    ) -> Result<Self, Error> {
        let (configs, configs_rx) = mpsc::unbounded_channel();
        let devices = ctx.store.load_devices();
        info!("{} configured Apple TV devices", devices.len());
        let mut manager = Self {
            integration,
            ctx,
            settings,
            devices: HashMap::with_capacity(devices.len()),
            start_actor,
            configs,
            configs_rx,
        };
        for cfg in devices {
            let cache = manager.ctx.store.load_cache(&cfg.key).unwrap_or_default();
            manager.add(cfg, cache).await?;
        }
        Ok(manager)
    }

    /// Handle the requests of the setup flow and the configurations of the actors. Ends when
    /// the driver stops.
    pub async fn run(mut self, mut requests: HostRequests) {
        loop {
            let result = tokio::select! {
                // The configurations that the actors found come before a later request.
                biased;
                Some(changed) = self.configs_rx.recv() => self.config_changed(changed).await,
                request = requests.0.recv() => match request {
                    Some(request) => self.request(request).await,
                    // The setup flow is gone: the driver stops.
                    None => break,
                },
            };
            match result {
                Ok(()) => {}
                Err(Error::Stopped) => {
                    info!("device manager stopped: the driver stops");
                    break;
                }
                // The devices in memory are saved as they are, see `apply`.
                Err(e) => warn!("changing the devices failed: {e}"),
            }
        }
    }

    async fn request(&mut self, request: HostRequest) -> Result<(), Error> {
        match request {
            HostRequest::State(reply) => {
                let _ = reply.send(self.state());
            }
            HostRequest::ChangeSettings(settings, reply) => {
                self.change_settings(settings);
                let _ = reply.send(());
            }
            HostRequest::Save(change, reply) => {
                let _ = reply.send(self.save(change));
            }
            HostRequest::Apply(change, reply) => {
                let result = self.apply(change).await;
                // The setup flow gets the answer also when the library stopped.
                let _ = reply.send(!matches!(result, Err(Error::Stopped)));
                result?;
            }
        }
        Ok(())
    }

    fn state(&self) -> HostState {
        let mut devices: Vec<DeviceConfig> = self.devices.values().map(|d| d.cfg.clone()).collect();
        devices.sort_unstable_by(DeviceConfig::cmp_list_order);
        HostState {
            devices,
            settings: self.settings,
        }
    }

    /// Use the new settings and save them, see [`ManagerHost::change_settings`].
    fn change_settings(&mut self, settings: DriverSettings) {
        if settings == self.settings {
            return;
        }
        let old = std::mem::replace(&mut self.settings, settings);
        if old.debug_log != settings.debug_log {
            let on = settings.debug_log;
            logging::set_debug(on);
            if logging::rust_log_sets_filter() {
                let saved = if on { "saved" } else { "off" };
                info!("debug log {saved}, RUST_LOG is used instead");
            } else {
                info!("debug log {}", if on { "on" } else { "off" });
            }
        }
        if old.siri_mode != settings.siri_mode {
            self.ctx.set_siri_mode(settings.siri_mode);
            for device in self.devices.values() {
                device.send(SiriModeChanged);
            }
            info!("Siri mode: {}", settings.siri_mode.label());
        }
        if let Err(e) = self.ctx.store.save_settings(settings) {
            warn!("Saving the settings failed: {e}");
        }
    }

    /// Start the write of the list of `change`, see [`DeviceChange::saved_list`].
    fn save(&self, change: DeviceChange) -> Result<(DeviceChange, SaveWait), SaveError> {
        let Some(mut list) = change.saved_list(self.devices.values().map(|d| &d.cfg)) else {
            return Err(SaveError::UnknownDevice);
        };
        let wait = self
            .ctx
            .store
            .save_devices(&mut list)
            .map_err(SaveError::Write)?;
        Ok((change, wait))
    }

    /// Change the devices in memory to match the written list of `change`, then queue one more
    /// save, unless the driver stops. See [`ManagerHost::save_then_apply`] for why.
    async fn apply(&mut self, change: DeviceChange) -> Result<(), Error> {
        let result = self.change_devices(change).await;
        if !matches!(result, Err(Error::Stopped)) {
            self.queue_devices();
        }
        result
    }

    /// Change the devices in memory to match the written list of `change`.
    async fn change_devices(&mut self, change: DeviceChange) -> Result<(), Error> {
        match change {
            // The setup flow logs the removal.
            DeviceChange::Remove { key } => {
                self.remove(&key).await?;
            }
            DeviceChange::Restore(list) => {
                self.remove_where(|key| !list.iter().any(|c| c.key == key))
                    .await?;
                // Removed devices delete their cache files. A kept device gets a new actor with
                // an empty cache.
                for cfg in list {
                    match self.devices.remove(cfg.key.as_str()) {
                        Some(device) => self.replace(device, cfg).await?,
                        None => self.add(cfg, DeviceCache::default()).await?,
                    }
                }
            }
            DeviceChange::Paired { cfg, replace_all } => {
                if replace_all {
                    self.remove_where(|key| key != cfg.key).await?;
                }
                if let Some(device) = self.devices.get_mut(cfg.key.as_str()) {
                    let renamed = device.cfg.name != cfg.name;
                    device.update_config(cfg);
                    if renamed {
                        redefine(&device.entities, &device.cfg).await?;
                    }
                } else {
                    // A new device starts with empty lists.
                    self.add(cfg, DeviceCache::default()).await?;
                }
            }
            DeviceChange::Configure { ref cfg, .. } => {
                // The options page never changes the name: no redefine.
                if let Some(device) = self.devices.get_mut(cfg.key.as_str()) {
                    let mut new = device.cfg.clone();
                    change.configure_again(&mut new);
                    device.update_config(new);
                }
            }
        }
        Ok(())
    }

    /// Add a device with a new actor that starts with `cache`.
    ///
    /// # Errors
    ///
    /// An error of the library. Then the device is not added and its actor is stopped.
    async fn add(&mut self, cfg: DeviceConfig, cache: DeviceCache) -> Result<(), Error> {
        let handle = self.integration.add_device(cfg.key.as_str()).await?;
        // Right after the device was added, before its entities: a Remote can start to use the
        // device as soon as it has an entity.
        let wanted = handle.wanted();
        let key: Arc<str> = cfg.key.as_str().into();
        let (addr, events) = self.start(key.clone(), cfg.clone(), cache);
        let actor = watch::Sender::new(addr.clone());
        let entities = match add_entities(&handle, &cfg, &actor).await {
            Ok(entities) => entities,
            Err(e) => {
                addr.do_send(Stop {
                    remove_cache: false,
                });
                let _ = handle.remove().await;
                return Err(e);
            }
        };
        let link = spawn_link(&handle, wanted, &entities, addr, events);
        let device = Device {
            key: key.clone(),
            cfg,
            cfg_version: 0,
            actor,
            handle,
            entities,
            link,
        };
        self.devices.insert(key, device);
        Ok(())
    }

    /// Give `device`, which the caller took out of the map, a new actor for `cfg` with an empty
    /// cache, and put it back. The library device, its entities and their subscriptions stay.
    /// The old actor keeps the cache file: the new actor writes the same file.
    async fn replace(&mut self, mut device: Device, cfg: DeviceConfig) -> Result<(), Error> {
        device.stop(false);
        // Before the first wait, so that no command or voice session goes to the old actor.
        let key: Arc<str> = cfg.key.as_str().into();
        let (addr, events) = self.start(key.clone(), cfg.clone(), DeviceCache::default());
        device.actor.send_replace(addr.clone());
        // The old link is gone. A pairing error of the old actor must not stay.
        let disconnected = device
            .handle
            .set_connection(DeviceConnection::Disconnected)
            .await;
        let renamed = device.cfg.name != cfg.name;
        let wanted = device.handle.wanted();
        device.link = spawn_link(&device.handle, wanted, &device.entities, addr, events);
        device.key = key.clone();
        device.cfg = cfg;
        device.cfg_version = 0;
        let result = if renamed && disconnected.is_ok() {
            redefine(&device.entities, &device.cfg).await
        } else {
            Ok(())
        };
        self.devices.insert(key, device);
        disconnected.and(result)
    }

    /// Remove a device: stop its actor, which deletes its cache file, and remove it from the
    /// library. A key that is not configured changes nothing.
    async fn remove(&mut self, key: &str) -> Result<(), Error> {
        let Some(device) = self.devices.remove(key) else {
            return Ok(());
        };
        device.stop(true);
        device.handle.remove().await
    }

    /// [`Self::remove`] each device with a key that `remove` gives `true` for.
    async fn remove_where(&mut self, mut remove: impl FnMut(&str) -> bool) -> Result<(), Error> {
        let keys: Vec<Arc<str>> = self.devices.keys().filter(|k| remove(k)).cloned().collect();
        for key in keys {
            self.remove(&key).await?;
        }
        Ok(())
    }

    /// Start an actor that starts with `cache`. Returns its address and the receiver of its
    /// events, for [`spawn_link`].
    fn start(
        &self,
        key: Arc<str>,
        cfg: DeviceConfig,
        cache: DeviceCache,
    ) -> (DeviceAddr, mpsc::UnboundedReceiver<DeviceEvent>) {
        let (events, events_rx) = mpsc::unbounded_channel();
        let addr = (self.start_actor)(ActorStart {
            key,
            cfg,
            cache,
            ctx: self.ctx.clone(),
            events,
            configs: self.configs.clone(),
        });
        (addr, events_rx)
    }

    /// Take the values that the device found on the network, and save them.
    async fn config_changed(&mut self, changed: ConfigChanged) -> Result<(), Error> {
        let ConfigChanged { key, cfg, version } = changed;
        // From a removed or replaced actor, or from an actor that did not handle the last
        // `UpdateConfig` yet: it has old values.
        let Some(device) = self
            .devices
            .get_mut(&*key)
            .filter(|d| Arc::ptr_eq(&d.key, &key) && d.cfg_version == version)
        else {
            return Ok(());
        };
        let own = &mut device.cfg;
        let address = own.address != cfg.address;
        let renamed = own.name != cfg.name;
        if !renamed && own.known_ids == cfg.known_ids && !address {
            return Ok(());
        }
        info!("[{}] saving changed configuration", cfg.name);
        own.name = cfg.name;
        own.known_ids = cfg.known_ids;
        own.address = cfg.address;
        let result = if renamed {
            redefine(&device.entities, &device.cfg).await
        } else {
            Ok(())
        };
        self.queue_devices();
        result
    }

    /// Queue the save of the configuration of all devices. The device actors share this thread:
    /// the manager does not wait for the disk. A write error is only logged.
    fn queue_devices(&self) {
        let mut devices: Vec<&DeviceConfig> = self.devices.values().map(|d| &d.cfg).collect();
        if let Err(e) = self.ctx.store.queue_devices(&mut devices) {
            warn!("Saving the configuration failed: {e}");
        }
    }
}

/// Run the link of the actor at `addr` on a local task.
fn spawn_link(
    handle: &DeviceHandle,
    wanted: Wanted,
    entities: &Entities,
    addr: DeviceAddr,
    events: mpsc::UnboundedReceiver<DeviceEvent>,
) -> AbortHandle {
    let link = DeviceLink::new(handle.clone(), wanted, entities.clone(), addr, events);
    tokio::task::spawn_local(link.run()).abort_handle()
}

/// Add the 26 entities of the device of `cfg`, with handlers that send to `actor`.
async fn add_entities(
    device: &DeviceHandle,
    cfg: &DeviceConfig,
    actor: &watch::Sender<DeviceAddr>,
) -> Result<Entities, Error> {
    let addr = || ActorAddr::new(actor);
    let media_player = device
        .add_media_player(
            media_player::entity(cfg),
            MediaPlayerHandler {
                actor: addr(),
                entity_id: EntityKind::MediaPlayer.entity_id(&cfg.key),
            },
        )
        .await?;
    let remote = device
        .add_entity(remote::entity(cfg), RemoteHandler { actor: addr() })
        .await?;
    let voice = device
        .add_voice_assistant(voice::entity(cfg), SiriVoice::new(addr()))
        .await?;
    let mut selects = Vec::with_capacity(SelectKind::VARIANTS.len());
    for &kind in SelectKind::VARIANTS {
        let handler = SelectHandler {
            actor: addr(),
            kind,
        };
        selects.push(
            device
                .add_entity(select::entity(cfg, kind), handler)
                .await?,
        );
    }
    let mut sensors = Vec::with_capacity(SensorKind::VARIANTS.len());
    for &kind in SensorKind::VARIANTS {
        sensors.push(
            device
                .add_entity(sensor::entity(cfg, kind), NoCommands)
                .await?,
        );
    }
    // The lists have one entity of each kind.
    let count = || Error::InvalidEntity("the number of entity kinds changed".into());
    Ok(Entities {
        media_player,
        remote,
        voice,
        selects: selects.try_into().map_err(|_| count())?,
        sensors: sensors.try_into().map_err(|_| count())?,
    })
}

/// Give the entities the names of `cfg`. The library keeps their attributes and subscriptions.
async fn redefine(entities: &Entities, cfg: &DeviceConfig) -> Result<(), Error> {
    entities
        .media_player
        .redefine(media_player::entity(cfg))
        .await?;
    entities.remote.redefine(remote::entity(cfg)).await?;
    entities.voice.redefine(voice::entity(cfg)).await?;
    for (entity, &kind) in entities.selects.iter().zip(SelectKind::VARIANTS) {
        entity.redefine(select::entity(cfg, kind)).await?;
    }
    for (entity, &kind) in entities.sensors.iter().zip(SensorKind::VARIANTS) {
        entity.redefine(sensor::entity(cfg, kind)).await?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::artwork::ArtworkStore;
    use crate::config_store::device_key;
    use crate::config_store::tests::device;
    use crate::config_store::{ConfigStore, SiriMode, load_settings};
    use crate::device::{DeviceStatus, SaveCacheNow, local};
    use crate::entities::media_player::PlayerChange;
    use crate::entities::voice::VOICE_SAMPLE_RATE;
    use crate::entities::{Change, entity_name};
    use crate::errors::ServiceError;
    use crate::setup::{AppleTvSetup, DeviceOptions, Network, Ratv};
    use crate::test_support::{AT_ONCE, TestDriver, WAIT_LIMIT, until, until_async, until_with};
    use serde_json::{Value, json};
    use std::cell::RefCell;
    use std::path::PathBuf;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
    use std::time::Instant;
    use uc_api::intg::AssistantEvent;
    use ucr_integration_testing::RemoteSimulator;

    /// A fake actor that the manager started.
    pub(crate) struct Started {
        pub(crate) key: Arc<str>,
        /// The cache as JSON.
        cache: Value,
        rx: mpsc::UnboundedReceiver<DeviceMsg>,
        events: mpsc::UnboundedSender<DeviceEvent>,
        pub(crate) configs: mpsc::UnboundedSender<ConfigChanged>,
    }

    impl Started {
        /// The names of the queued messages.
        fn messages(&mut self) -> Vec<String> {
            std::iter::from_fn(|| self.rx.try_recv().ok())
                .map(|msg| match msg {
                    DeviceMsg::Connect => "Connect".into(),
                    DeviceMsg::Disconnect => "Disconnect".into(),
                    DeviceMsg::SiriModeChanged => "SiriModeChanged".into(),
                    DeviceMsg::Stop(Stop { remove_cache }) => format!("Stop({remove_cache})"),
                    DeviceMsg::UpdateConfig(UpdateConfig(cfg)) => {
                        format!("UpdateConfig({})", cfg.name)
                    }
                    DeviceMsg::Command(cmd, _) => format!("Command({})", cmd.name),
                    _ => "another message".into(),
                })
                .collect()
        }
    }

    pub(crate) type Actors = Rc<RefCell<Vec<Started>>>;

    /// Starts fake actors and keeps them in the returned list.
    pub(crate) fn fake_actors() -> (Actors, StartActor) {
        let actors = Actors::default();
        let list = actors.clone();
        let start: StartActor = Box::new(move |start: ActorStart| {
            let (tx, rx) = mpsc::unbounded_channel();
            list.borrow_mut().push(Started {
                key: start.key,
                cache: serde_json::to_value(&start.cache).expect("json"),
                rx,
                events: start.events,
                configs: start.configs,
            });
            DeviceAddr::new(tx)
        });
        (actors, start)
    }

    /// A second device.
    fn other() -> DeviceConfig {
        let id = "11:22:33:44:55:66";
        DeviceConfig {
            id: id.into(),
            key: device_key(id),
            name: "Den".into(),
            ..device()
        }
    }

    /// Counts the requests of the setup flow before the manager gets them, and can hold them, see
    /// [`forward`].
    #[derive(Default)]
    pub(crate) struct Probe {
        /// The number of [`HostRequest::Save`] requests.
        pub(crate) saves: AtomicUsize,
        /// While `true`, a [`HostRequest::State`] request waits, and each request after it waits
        /// too.
        pub(crate) hold_state: watch::Sender<bool>,
        /// The number of [`HostRequest::State`] requests that waited.
        pub(crate) state_waits: AtomicUsize,
    }

    /// Sends each request of `from` to the manager behind `to`, and updates `probe`. Ends when
    /// all senders of `from` are gone, so the manager ends too, or when the manager has stopped.
    async fn forward(mut from: HostRequests, to: ManagerHost, probe: Arc<Probe>) {
        while let Some(request) = from.0.recv().await {
            match request {
                HostRequest::State(_) if *probe.hold_state.borrow() => {
                    probe.state_waits.fetch_add(1, Ordering::Relaxed);
                    let mut hold = probe.hold_state.subscribe();
                    let _ = hold.wait_for(|on| !on).await;
                }
                HostRequest::Save(..) => {
                    probe.saves.fetch_add(1, Ordering::Relaxed);
                }
                _ => {}
            }
            if to.requests.send(request).is_err() {
                break;
            }
        }
    }

    /// A driver with a running manager and the setup flow.
    pub(crate) struct Running {
        pub(crate) driver: TestDriver,
        /// Sends to the manager through [`forward`].
        pub(crate) host: ManagerHost,
        pub(crate) probe: Arc<Probe>,
        pub(crate) dir: PathBuf,
        pub(crate) store: ConfigStore,
        ctx: Arc<DeviceContext>,
    }

    impl Running {
        /// Like [`Self::start_with`], with the setup flow on the network of ratv. The name gets
        /// the prefix `manager-`.
        #[allow(clippy::future_not_send)]
        async fn start(
            name: &str,
            devices: &[&DeviceConfig],
            files: &[(&str, &str)],
            start: StartActor,
        ) -> Self {
            let network = Ratv {
                client_name: "test".into(),
            };
            let name = format!("manager-{name}");
            Self::start_with(&name, devices, files, start, network).await
        }

        /// Writes `devices` to `config.json` in a new directory for `name`, then starts a
        /// driver with the setup flow on `network`, and a manager that loads the devices. Run
        /// it on a `LocalSet`.
        #[allow(clippy::future_not_send)]
        pub(crate) async fn start_with(
            name: &str,
            devices: &[&DeviceConfig],
            files: &[(&str, &str)],
            start: StartActor,
            network: impl Network,
        ) -> Self {
            let dir =
                std::env::temp_dir().join(format!("uc-intg-appletv-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("dir");
            for (file, text) in files {
                std::fs::write(dir.join(file), text).expect("file");
            }
            let store = ConfigStore::new(&dir);
            let mut list = devices.to_vec();
            store
                .save_devices(&mut list)
                .expect("save")
                .wait()
                .await
                .expect("write");
            let ctx = Arc::new(DeviceContext {
                client_name: "test".into(),
                artwork_listen: ([0, 0, 0, 0], 0).into(),
                store: store.clone(),
                artwork: ArtworkStore::new(dir.join("artwork")),
                siri_mode: AtomicU8::new(0),
            });
            let (host, requests) = host();
            let (to_manager, manager_requests) = super::host();
            let flow = AppleTvSetup::new(host.clone(), network);
            let driver = TestDriver::start_with(|builder| builder.setup(flow)).await;
            let settings = DriverSettings::default();
            let manager = Manager::new(driver.handle().clone(), ctx.clone(), settings, start)
                .await
                .expect("load the devices");
            tokio::task::spawn_local(manager.run(manager_requests));
            let probe = Arc::<Probe>::default();
            tokio::task::spawn_local(forward(requests, to_manager, probe.clone()));
            Self {
                driver,
                host,
                probe,
                dir,
                store,
                ctx,
            }
        }

        async fn stop(self, remotes: impl IntoIterator<Item = RemoteSimulator>) {
            for remote in remotes {
                remote.close().await;
            }
            self.driver.stop().await.expect("a clean stop");
            let _ = std::fs::remove_dir_all(&self.dir);
        }

        async fn name(&self, key: &str) -> Option<String> {
            let state = self.host.state().await;
            state
                .devices
                .into_iter()
                .find(|d| d.key == key)
                .map(|d| d.name)
        }
    }

    async fn request(remote: &mut RemoteSimulator, msg: &str, data: Option<Value>) -> Value {
        let answer = remote.request(msg, data).await.expect("an answer");
        assert_eq!(200, answer["code"], "{answer}");
        answer["msg_data"].clone()
    }

    async fn subscribe(remote: &mut RemoteSimulator, ids: &[&str]) {
        request(
            remote,
            "subscribe_events",
            Some(json!({ "entity_ids": ids })),
        )
        .await;
    }

    /// The entity ids and English names of the available entities.
    async fn available(remote: &mut RemoteSimulator) -> Vec<(String, String)> {
        let data = request(remote, "get_available_entities", None).await;
        data["available_entities"]
            .as_array()
            .expect("list")
            .iter()
            .map(|e| {
                let id = e["entity_id"].as_str().expect("id").to_owned();
                let name = e["name"]["en"].as_str().expect("name").to_owned();
                (id, name)
            })
            .collect()
    }

    /// The data of the next setup event that shows a page or ends the setup.
    async fn setup_event(remote: &mut RemoteSimulator) -> Value {
        loop {
            let event = remote
                .expect_event("driver_setup_change")
                .await
                .expect("a setup event");
            let data = &event["msg_data"];
            if data["state"] == "WAIT_USER_ACTION" || data["event_type"] == "STOP" {
                return data.clone();
            }
        }
    }

    /// The state of an entity, as `get_entity_states` gives it.
    async fn state(remote: &mut RemoteSimulator, entity_id: &str) -> Value {
        let states = request(remote, "get_entity_states", None).await;
        states
            .as_array()
            .expect("list")
            .iter()
            .find(|s| s["entity_id"] == entity_id)
            .map_or(Value::Null, |s| s["attributes"]["state"].clone())
    }

    /// Each device has its 26 entities. The Remote gets the entity states and its subscription
    /// is answered at once, without a wait for the devices.
    #[tokio::test]
    async fn each_device_has_its_entities() {
        local(async {
            let (actors, start) = fake_actors();
            let (a, b) = (device(), other());
            let running = Running::start("entities", &[&a, &b], &[], start).await;
            let mut remote = running.driver.remote().await;
            let entities = available(&mut remote).await;
            assert_eq!(2 * EntityKind::all().count(), entities.len());
            for cfg in [&a, &b] {
                for kind in EntityKind::all() {
                    let id = kind.entity_id(&cfg.key);
                    assert!(entities.iter().any(|(e, _)| *e == id), "{id}");
                }
            }
            let start = Instant::now();
            subscribe(&mut remote, &[&EntityKind::MediaPlayer.entity_id(&a.key)]).await;
            let states = request(&mut remote, "get_entity_states", None).await;
            assert!(start.elapsed() < AT_ONCE, "{:?}", start.elapsed());
            // The states of the subscribed entities.
            let states = states.as_array().expect("list");
            assert_eq!(1, states.len(), "{states:?}");
            assert_eq!(
                EntityKind::MediaPlayer.entity_id(&a.key),
                states[0]["entity_id"]
            );
            // Only the device of the subscribed entity is connected. The list is in name order.
            assert_eq!(*b.key, *actors.borrow()[0].key);
            until("the connect of the subscribed device", || {
                actors.borrow_mut()[1].messages() == ["Connect"]
            })
            .await;
            assert_eq!(Vec::<String>::new(), actors.borrow_mut()[0].messages());
            running.stop([remote]).await;
        })
        .await;
    }

    /// The cache of each device is loaded at the start. A restore gives a device a new actor
    /// with an empty cache: the old actor stops and keeps the cache file. The subscriptions stay,
    /// so the new actor is connected, and its changes reach the Remote. A new name in the backup
    /// changes the entity names.
    #[tokio::test]
    async fn startup_loads_the_cache_and_restore_starts_empty() {
        local(async {
            let (actors, start) = fake_actors();
            let cfg = device();
            let cache = format!("cache_{}.json", cfg.key);
            let text = r#"{"apps":[{"bundle_id":"com.example.app","name":"Cached App"}],"airplay_devices":[]}"#;
            let running = Running::start("restore", &[&cfg], &[(&cache, text)], start).await;
            assert_eq!("Cached App", actors.borrow()[0].cache["apps"][0]["name"]);
            let mut remote = running.driver.remote().await;
            let player = EntityKind::MediaPlayer.entity_id(&cfg.key);
            subscribe(&mut remote, &[&player]).await;
            until("the connect", || {
                actors.borrow_mut()[0].messages() == ["Connect"]
            })
            .await;

            let renamed = DeviceConfig {
                name: "Bedroom".into(),
                ..cfg.clone()
            };
            let restore = DeviceChange::Restore(vec![renamed]);
            running
                .host
                .save_then_apply(restore)
                .await
                .expect("restored");
            assert_eq!(2, actors.borrow().len());
            assert_eq!(json!([]), actors.borrow()[1].cache["apps"]);
            let entities = available(&mut remote).await;
            let name = entities.iter().find(|(id, _)| *id == player).map(|e| &e.1);
            assert_eq!(Some(&"Bedroom".to_owned()), name);
            assert_eq!(vec!["Stop(false)"], actors.borrow_mut()[0].messages());
            // The link of the old actor has ended.
            until("the end of the old link", || {
                actors.borrow()[0].events.is_closed()
            })
            .await;
            until("the connect of the new actor", || {
                actors.borrow_mut()[1].messages() == ["Connect"]
            })
            .await;
            let changes = vec![Change::MediaPlayer(PlayerChange {
                update: Some(ucr_integration::entity::MediaPlayerUpdate::new().title("Song")),
                ..PlayerChange::default()
            })];
            let events = actors.borrow()[1].events.clone();
            events
                .send(DeviceEvent::Changes { changes })
                .expect("the link runs");
            let event = remote.expect_event("entity_change").await.expect("event");
            assert_eq!(player, event["msg_data"]["entity_id"]);
            assert_eq!("Song", event["msg_data"]["attributes"]["media_title"]);
            assert_eq!(1, running.store.load_devices().len());
            running.stop([remote]).await;
        })
        .await;
    }

    /// A device with a pairing error is shown as unavailable. A restore gives it a new actor:
    /// it is not unavailable any more, and its commands and voice sessions go to the new actor.
    #[tokio::test]
    async fn restored_device_ends_the_error_and_gets_the_commands() {
        local(async {
            let (actors, start) = fake_actors();
            let cfg = device();
            let running = Running::start("replace", &[&cfg], &[], start).await;
            let mut remote = running.driver.remote().await;
            let player = EntityKind::MediaPlayer.entity_id(&cfg.key);
            subscribe(&mut remote, &[&player]).await;
            let status = DeviceEvent::Status {
                status: DeviceStatus::AuthError,
                wanted: true,
            };
            actors.borrow()[0]
                .events
                .send(status)
                .expect("the link runs");
            until_async(
                "the unavailable state",
                async || state(&mut remote, &player).await,
                |s| *s == "UNAVAILABLE",
            )
            .await;

            let restore = DeviceChange::Restore(vec![cfg.clone()]);
            running
                .host
                .save_then_apply(restore)
                .await
                .expect("restored");
            assert_ne!("UNAVAILABLE", state(&mut remote, &player).await);
            let data = json!({ "entity_id": player, "cmd_id": "play_pause" });
            let (_, mut rx) = mpsc::unbounded_channel();
            std::mem::swap(&mut rx, &mut actors.borrow_mut()[1].rx);
            let (answer, ()) = tokio::join!(remote.request("entity_command", Some(data)), async {
                // The new actor is connected first: the Remote uses the device.
                let msg = tokio::time::timeout(WAIT_LIMIT, rx.recv());
                assert!(matches!(msg.await, Ok(Some(DeviceMsg::Connect))));
                let msg = tokio::time::timeout(WAIT_LIMIT, rx.recv());
                let Ok(Some(DeviceMsg::Command(_, Some(reply)))) = msg.await else {
                    panic!("the command reaches the new actor");
                };
                let _ = reply.send(Ok(()));
            });
            assert_eq!(200, answer.expect("an answer")["code"]);
            let voice = json!({
                "entity_type": "voice_assistant",
                "entity_id": EntityKind::VoiceAssistant.entity_id(&cfg.key),
                "cmd_id": "voice_start",
                "params": { "session_id": 1 },
            });
            remote
                .send_request("entity_command", Some(voice))
                .await
                .expect("sent");
            let msg = tokio::time::timeout(WAIT_LIMIT, rx.recv()).await;
            let Ok(Some(DeviceMsg::VoiceStart(_, reply))) = msg else {
                panic!("the voice session reaches the new actor");
            };
            let _ = reply.send(Err(ServiceError::NotConnected));
            assert_eq!(
                vec!["Connect", "Stop(false)"],
                actors.borrow_mut()[0].messages()
            );
            running.stop([remote]).await;
        })
        .await;
    }

    /// A removed device leaves the library, and its actor deletes the cache file after a save
    /// that it had queued.
    #[tokio::test]
    async fn removed_device_has_no_cache_after_a_late_save() {
        local(async {
            let started = Rc::new(RefCell::new(Vec::new()));
            let list = started.clone();
            let start: StartActor = Box::new(move |start: ActorStart| {
                let addr = start_apple_tv(start);
                list.borrow_mut().push(addr.clone());
                addr
            });
            let cfg = device();
            let running = Running::start("remove", &[&cfg], &[], start).await;
            let actor = started.borrow()[0].clone();
            actor.do_send(SaveCacheNow);
            let remove = DeviceChange::Remove {
                key: cfg.key.clone(),
            };
            running.host.save_then_apply(remove).await.expect("removed");
            let cache = running.dir.join(format!("cache_{}.json", cfg.key));
            until_with(
                "the stop of the actor",
                || !actor.connected(),
                || format!("cache file there: {}", cache.exists()),
            )
            .await;
            running.store.flush();
            assert!(!cache.exists());
            assert_eq!(0, running.store.load_devices().len());
            let mut client = running.driver.remote().await;
            assert_eq!(Vec::<(String, String)>::new(), available(&mut client).await);
            running.stop([client]).await;
        })
        .await;
    }

    /// A restored device keeps its cache file after a save that its old actor had queued: the
    /// new actor writes the same file.
    #[tokio::test]
    async fn restored_device_keeps_the_cache_after_a_late_save() {
        local(async {
            let started = Rc::new(RefCell::new(Vec::new()));
            let list = started.clone();
            let start: StartActor = Box::new(move |start: ActorStart| {
                let addr = start_apple_tv(start);
                list.borrow_mut().push(addr.clone());
                addr
            });
            let cfg = device();
            let running = Running::start("restore-cache", &[&cfg], &[], start).await;
            let actor = started.borrow()[0].clone();
            actor.do_send(SaveCacheNow);
            let restore = DeviceChange::Restore(vec![cfg.clone()]);
            running
                .host
                .save_then_apply(restore)
                .await
                .expect("restored");
            until("the stop of the old actor", || !actor.connected()).await;
            running.store.flush();
            let cache = running.dir.join(format!("cache_{}.json", cfg.key));
            assert!(cache.exists());
            running.stop([]).await;
        })
        .await;
    }

    /// A configuration that the actor found before it handled the last `UpdateConfig`, or that
    /// an old actor of the device found, is dropped. A new name changes the entity names.
    #[tokio::test]
    async fn config_of_an_old_version_is_dropped() {
        local(async {
            let (actors, start) = fake_actors();
            let cfg = device();
            let running = Running::start("config-version", &[&cfg], &[], start).await;
            let key = actors.borrow()[0].key.clone();
            let mut paired = cfg.clone();
            paired.name = "Kitchen".into();
            let change = DeviceChange::Paired {
                cfg: paired.clone(),
                replace_all: false,
            };
            running.host.save_then_apply(change).await.expect("paired");
            assert_eq!(
                vec!["UpdateConfig(Kitchen)"],
                actors.borrow_mut()[0].messages()
            );
            let mut remote = running.driver.remote().await;
            let player = EntityKind::MediaPlayer.entity_id(&cfg.key);
            let name = |entities: &[(String, String)]| {
                entities
                    .iter()
                    .find(|(id, _)| *id == player)
                    .map(|(_, name)| name.clone())
            };
            assert_eq!(Some("Kitchen".into()), name(&available(&mut remote).await));

            let found = |name: &str, ids: &[&str]| {
                let mut found = paired.clone();
                found.name = name.into();
                found.known_ids = ids.iter().map(|&id| id.to_owned()).collect();
                found
            };
            let configs = actors.borrow()[0].configs.clone();
            let send = |key: &Arc<str>, cfg, version| {
                let changed = ConfigChanged {
                    key: key.clone(),
                    cfg,
                    version,
                };
                configs.send(changed).expect("the manager runs");
            };
            // The values of the current actor are taken, before the next request.
            send(&key, found("Kitchen", &["marker"]), 1);
            let state = running.host.state().await;
            assert_eq!(["marker"], state.devices[0].known_ids.as_slice());
            // Before the actor handled `UpdateConfig`, and from another actor.
            send(&key, found("Old", &["stale"]), 0);
            send(&cfg.key.as_str().into(), found("Other", &["stale"]), 1);
            // The manager runs on this thread: it reads the queued configurations now.
            tokio::task::yield_now().await;
            let state = running.host.state().await;
            assert_eq!(["marker"], state.devices[0].known_ids.as_slice());
            assert_eq!("Kitchen", state.devices[0].name);

            send(&key, found("New", &["marker"]), 1);
            until_async(
                "the found name",
                async || running.name(&cfg.key).await,
                |name| name.as_deref() == Some("New"),
            )
            .await;
            let entities = available(&mut remote).await;
            assert_eq!(EntityKind::all().count(), entities.len());
            for kind in EntityKind::all() {
                let id = kind.entity_id(&cfg.key);
                let name = entities.iter().find(|(e, _)| *e == id).map(|(_, n)| n);
                assert_eq!(Some(&entity_name("New", kind)), name, "{id}");
            }

            // Only a new address.
            let address = Some("192.0.2.7".parse().expect("ip"));
            let moved = DeviceConfig {
                address,
                ..found("New", &["marker"])
            };
            send(&key, moved, 1);
            until_async(
                "the found address",
                async || running.host.state().await.devices[0].address,
                |found| *found == address,
            )
            .await;
            running.store.flush();
            let saved = &running.store.load_devices()[0];
            assert_eq!(("New", address), (saved.name.as_str(), saved.address));
            running.stop([remote]).await;
        })
        .await;
    }

    /// A first pairing of a new device while a Remote uses all entities adds the device, which
    /// is connected at once. With `replace_all`, the other devices are removed.
    #[tokio::test]
    async fn a_paired_device_is_added_and_connected() {
        local(async {
            let (actors, start) = fake_actors();
            let cfg = device();
            let running = Running::start("paired", &[&cfg], &[], start).await;
            let mut remote = running.driver.remote().await;
            request(&mut remote, "subscribe_events", Some(json!({}))).await;
            until("the connect", || {
                actors.borrow_mut()[0].messages() == ["Connect"]
            })
            .await;
            let change = DeviceChange::Paired {
                cfg: other(),
                replace_all: true,
            };
            running.host.save_then_apply(change).await.expect("paired");
            assert_eq!(2, actors.borrow().len());
            until("the connect of the new device", || {
                actors.borrow_mut()[1].messages() == ["Connect"]
            })
            .await;
            assert_eq!(vec!["Stop(true)"], actors.borrow_mut()[0].messages());
            let keys: Vec<String> = running
                .host
                .state()
                .await
                .devices
                .into_iter()
                .map(|d| d.key)
                .collect();
            assert_eq!(vec![other().key], keys);

            // `replace_all` keeps the paired device.
            let study = DeviceConfig {
                name: "Study".into(),
                ..other()
            };
            let change = DeviceChange::Paired {
                cfg: study,
                replace_all: true,
            };
            running.host.save_then_apply(change).await.expect("paired");
            assert_eq!(2, actors.borrow().len());
            assert_eq!(
                vec!["UpdateConfig(Study)"],
                actors.borrow_mut()[1].messages()
            );
            assert_eq!(Some("Study".into()), running.name(&other().key).await);
            running.stop([remote]).await;
        })
        .await;
    }

    /// A restore without a device removes it: its actor stops and deletes its cache file. A new
    /// device of the backup is added with an empty cache, also when a cache file of it is there.
    /// A removal of a device that is not configured changes nothing, and so does a configuration
    /// from the actor of a removed device.
    #[tokio::test]
    async fn restore_removes_the_devices_that_it_does_not_have() {
        local(async {
            let (actors, start) = fake_actors();
            let (a, b) = (device(), other());
            let id = "22:33:44:55:66:77";
            let c = DeviceConfig {
                id: id.into(),
                key: device_key(id),
                name: "Attic".into(),
                ..device()
            };
            let cache = format!("cache_{}.json", c.key);
            let text = r#"{"apps":[{"bundle_id":"com.example.app","name":"Old App"}],"airplay_devices":[]}"#;
            let files = [(cache.as_str(), text)];
            let running = Running::start("restore-less", &[&a, &b], &files, start).await;
            // The list is in name order.
            assert_eq!(*a.key, *actors.borrow()[1].key);
            let restore = DeviceChange::Restore(vec![b.clone(), c.clone()]);
            running
                .host
                .save_then_apply(restore)
                .await
                .expect("restored");
            assert_eq!(vec!["Stop(true)"], actors.borrow_mut()[1].messages());
            assert_eq!(vec!["Stop(false)"], actors.borrow_mut()[0].messages());
            // The new actor of the kept device, then the new device.
            assert_eq!(*b.key, *actors.borrow()[2].key);
            assert_eq!(*c.key, *actors.borrow()[3].key);
            assert_eq!(json!([]), actors.borrow()[3].cache["apps"]);
            let mut remote = running.driver.remote().await;
            let entities = available(&mut remote).await;
            assert_eq!(2 * EntityKind::all().count(), entities.len());
            assert!(
                entities
                    .iter()
                    .all(|(id, _)| id.contains(&*b.key) || id.contains(&*c.key)),
                "{entities:?}"
            );

            let gone = DeviceChange::Remove { key: a.key.clone() };
            let result = running.host.save_then_apply(gone).await;
            assert!(
                matches!(result, Err(SaveError::UnknownDevice)),
                "{result:?}"
            );
            let changed = ConfigChanged {
                key: actors.borrow()[1].key.clone(),
                cfg: a.clone(),
                version: 0,
            };
            actors.borrow()[1]
                .configs
                .send(changed)
                .expect("the manager runs");
            let names: Vec<String> = running
                .host
                .state()
                .await
                .devices
                .into_iter()
                .map(|d| d.name)
                .collect();
            assert_eq!(vec!["Attic", "Den"], names);
            running.stop([remote]).await;
        })
        .await;
    }

    /// A voice session that runs during a restore stays on the actor that it started on: its
    /// audio goes to the old actor, not to the new one.
    #[tokio::test]
    async fn a_voice_session_stays_on_its_actor_during_a_restore() {
        local(async {
            let (actors, start) = fake_actors();
            let cfg = device();
            let running = Running::start("voice-restore", &[&cfg], &[], start).await;
            let mut remote = running.driver.remote().await;
            let (_, mut rx) = mpsc::unbounded_channel();
            std::mem::swap(&mut rx, &mut actors.borrow_mut()[0].rx);
            let voice = json!({
                "entity_type": "voice_assistant",
                "entity_id": EntityKind::VoiceAssistant.entity_id(&cfg.key),
                "cmd_id": "voice_start",
                "params": { "session_id": 3 },
            });
            remote
                .send_request("entity_command", Some(voice))
                .await
                .expect("sent");
            let msg = tokio::time::timeout(WAIT_LIMIT, rx.recv()).await;
            let Ok(Some(DeviceMsg::VoiceStart(session, reply))) = msg else {
                panic!("the voice session reaches the actor");
            };
            let _ = reply.send(Ok(()));
            let ready = AssistantEvent::Ready {
                entity_id: EntityKind::VoiceAssistant.entity_id(&cfg.key),
                session_id: 3,
            };
            session.events().send(ready).expect("the session runs");
            let event = remote.expect_event("assistant_event").await.expect("ready");
            assert_eq!("ready", event["msg_data"]["type"], "{event}");

            let restore = DeviceChange::Restore(vec![cfg.clone()]);
            running
                .host
                .save_then_apply(restore)
                .await
                .expect("restored");
            remote
                .voice_begin(3, 1, VOICE_SAMPLE_RATE, "I16")
                .await
                .expect("begin");
            remote.voice_data(3, &[1, 0]).await.expect("data");
            let chunk = loop {
                match tokio::time::timeout(WAIT_LIMIT, rx.recv()).await {
                    Ok(Some(DeviceMsg::AudioChunk(chunk))) => break chunk,
                    Ok(Some(DeviceMsg::Stop(_))) => {}
                    _ => panic!("the audio reaches the old actor"),
                }
            };
            assert_eq!(session.token(), chunk.token);
            assert_eq!(&[1, 0][..], &chunk.data[..]);
            assert_eq!(Vec::<String>::new(), actors.borrow_mut()[1].messages());
            running.stop([remote]).await;
        })
        .await;
    }

    /// A library call after the stop of the driver ends the manager. A write that was done is
    /// answered OK and stays: the devices in memory are not saved over it. Then the setup gets an
    /// empty state, and a save fails.
    #[tokio::test]
    async fn the_manager_ends_when_the_driver_stops() {
        local(async {
            let (_actors, start) = fake_actors();
            let (a, b) = (device(), other());
            let Running {
                driver,
                host,
                dir,
                store,
                ..
            } = Running::start("stopped", &[&a, &b], &[], start).await;
            driver.stop().await.expect("a clean stop");
            // The removal of `b` from the library fails: the manager ends before it adds `c`.
            let id = "22:33:44:55:66:77";
            let c = DeviceConfig {
                id: id.into(),
                key: device_key(id),
                name: "Attic".into(),
                ..device()
            };
            let restore = DeviceChange::Restore(vec![a.clone(), c.clone()]);
            host.save_then_apply(restore).await.expect("written");
            let state = host.state().await;
            assert_eq!(0, state.devices.len());
            assert_eq!(DriverSettings::default(), state.settings);
            let paired = DeviceChange::Paired {
                cfg: b.clone(),
                replace_all: false,
            };
            let result = host.save_then_apply(paired).await;
            assert!(matches!(result, Err(SaveError::Write(_))), "{result:?}");
            store.flush();
            let keys: Vec<String> = store.load_devices().into_iter().map(|d| d.key).collect();
            assert_eq!(vec![c.key, a.key], keys);
            let _ = std::fs::remove_dir_all(&dir);
        })
        .await;
    }

    /// The options page changes the configuration of the device and its actor. The name stays.
    #[tokio::test]
    async fn configure_changes_the_device() {
        local(async {
            let (actors, start) = fake_actors();
            let cfg = device();
            let running = Running::start("configure", &[&cfg], &[], start).await;
            let address = Some("192.0.2.9".parse().expect("ip"));
            let options = DeviceOptions {
                device: String::new(),
                address,
                global_volume: Some(false),
            };
            let change = DeviceChange::Configure {
                cfg: cfg.clone(),
                found: Vec::new(),
                options,
            };
            running
                .host
                .save_then_apply(change)
                .await
                .expect("configured");
            assert_eq!(
                vec![format!("UpdateConfig({})", cfg.name)],
                actors.borrow_mut()[0].messages()
            );
            let state = running.host.state().await;
            let own = &state.devices[0];
            assert_eq!(
                (address, true, false, cfg.name.as_str()),
                (
                    own.address,
                    own.manual_address,
                    own.global_volume,
                    own.name.as_str()
                )
            );
            running.store.flush();
            let saved = &running.store.load_devices()[0];
            assert_eq!(
                (address, true, false),
                (saved.address, saved.manual_address, saved.global_volume)
            );
            running.stop([]).await;
        })
        .await;
    }

    /// The setup flow of the Remote removes a device through the manager: the actor stops and
    /// deletes its cache file, the entities are gone, and the file has no device.
    #[tokio::test]
    async fn a_device_is_removed_over_the_setup_pages() {
        local(async {
            let (actors, start) = fake_actors();
            let cfg = device();
            let running = Running::start("setup-remove", &[&cfg], &[], start).await;
            let mut remote = running.driver.remote().await;
            let data = json!({ "reconfigure": true, "setup_data": {} });
            request(&mut remote, "setup_driver", Some(data)).await;
            let page = setup_event(&mut remote).await;
            assert_eq!("WAIT_USER_ACTION", page["state"], "{page}");
            let values = json!({ "input_values": { "action": "remove", "choice": cfg.key } });
            request(&mut remote, "set_driver_user_data", Some(values)).await;
            let end = setup_event(&mut remote).await;
            assert_eq!(
                ("STOP", "OK"),
                (
                    end["event_type"].as_str().expect("type"),
                    end["state"].as_str().expect("state")
                ),
                "{end}"
            );
            assert_eq!(vec!["Stop(true)"], actors.borrow_mut()[0].messages());
            assert_eq!(Vec::<(String, String)>::new(), available(&mut remote).await);
            running.store.flush();
            assert_eq!(0, running.store.load_devices().len());
            running.stop([remote]).await;
        })
        .await;
    }

    /// A failed write changes no device.
    #[tokio::test]
    async fn a_failed_write_changes_nothing() {
        local(async {
            let (actors, start) = fake_actors();
            let cfg = device();
            let running = Running::start("write-error", &[&cfg], &[], start).await;
            let file = running.dir.join("config.json");
            std::fs::remove_file(&file).expect("remove");
            std::fs::create_dir(&file).expect("dir");
            let change = DeviceChange::Paired {
                cfg: other(),
                replace_all: true,
            };
            let result = running.host.save_then_apply(change).await;
            assert!(matches!(result, Err(SaveError::Write(_))), "{result:?}");
            assert_eq!(1, actors.borrow().len());
            assert_eq!(Vec::<String>::new(), actors.borrow_mut()[0].messages());
            let keys: Vec<String> = running
                .host
                .state()
                .await
                .devices
                .into_iter()
                .map(|d| d.key)
                .collect();
            assert_eq!(vec![cfg.key], keys);
            running.stop([]).await;
        })
        .await;
    }

    /// A new Siri mode goes to each actor and is saved. Unchanged settings change nothing. A new
    /// debug log setting is saved and goes to no actor.
    #[tokio::test]
    async fn settings_go_to_the_actors_and_are_saved() {
        local(async {
            let (actors, start) = fake_actors();
            let running = Running::start("settings", &[&device(), &other()], &[], start).await;
            let settings = DriverSettings {
                siri_mode: SiriMode::Mrp,
                ..DriverSettings::default()
            };
            running.host.change_settings(settings).await;
            running.host.change_settings(settings).await;
            for actor in actors.borrow_mut().iter_mut() {
                assert_eq!(vec!["SiriModeChanged"], actor.messages());
            }
            assert_eq!(SiriMode::Mrp, running.ctx.siri_mode());
            assert_eq!(settings, running.host.state().await.settings);
            running.store.flush();
            assert_eq!(settings, load_settings(&running.dir).expect("saved"));

            // The tests do not set up the log filter: the change is only saved.
            let debug = DriverSettings {
                debug_log: true,
                ..settings
            };
            running.host.change_settings(debug).await;
            for actor in actors.borrow_mut().iter_mut() {
                assert_eq!(Vec::<String>::new(), actor.messages());
            }
            running.store.flush();
            assert_eq!(debug, load_settings(&running.dir).expect("saved"));
            running.stop([]).await;
        })
        .await;
    }
}
