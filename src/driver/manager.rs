// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! The device manager: the configured Apple TVs, their device actors and their devices in
//! `ucr-integration`.
//!
//! The manager runs as a local task, see [`Manager::spawn`]. It follows the [`DeviceStore`]: the
//! setup flow changes the stored devices, and the manager adds, changes and removes the devices
//! of the driver to match. It stores the values that a device actor finds on the network
//! ([`ConfigChanged`]) and waits for the write, so the store has them before the manager reads
//! the next change.
//!
//! A device has at most one running actor and one [`DeviceLink`] at a time, from when it is added
//! until it is removed. After a panic of the link, the old actor can still be stopping, see
//! [`crate::panics`]. A changed device keeps its actor, if it has one: the actor gets the new
//! configuration. The link marks the device in the [`LostPairings`] of the setup flow while the
//! device rejects the credentials, in the [`PasswordMarks`] while the Apple TV refuses
//! the AirPlay password of the device, and in the [`AccessMarks`] while the Apple TV allows only
//! people of its home; the manager removes the three marks of a removed device.
//!
//! For a panic of the actor, the link or the manager, see [`crate::panics`]. A device that
//! panics too often has no actor. The setup flow asks the manager to start it again
//! ([`HostRequest::StartAgain`]), and a changed configuration from the store starts it too, see
//! `Manager::start_again`.
//!
//! A stored device that equals the one in memory sends nothing to its actor. So the setup flow
//! tells the manager when the user entered the stored AirPlay password of a device again
//! ([`HostRequest::PasswordStored`]), and the manager sends [`DeviceMsg::PasswordStored`] to the
//! actor, see `Manager::password_stored`.
//!
//! A setup write that has the stored values from before keeps the found values in memory, for
//! example after a failed write: the manager stores them again. A setup keeps the values that
//! the running driver found and stored while the setup ran, where the setup did not change them
//! (`DeviceSetup::merge`, see `merged` in `setup/mod.rs` for the rules); a restore does not
//! merge. After a failed write, a found value is stored again only with the next setup write or
//! at the next start.
//!
//! With a manual address, the store keeps the address that the user entered. An address that
//! the actor finds for such a device is kept only in memory. It stays there until a setup
//! changes the address or the manual address setting, or until the driver stops. A setup that
//! ends the manual address and keeps the address stores the found address.
//!
//! At the driver stop, [`ManagerTask::stop`] ends the manager. The manager then sends
//! [`DeviceMsg::Stop`] to each device actor, which keeps its cache file, and the driver waits up
//! to [`STOP_WAIT`] for the actors to stop. Without this, the runtime drops the actors and
//! `stopped` of the actor does not run: a fast forward, rewind or held key that the release of
//! the library ended can then keep running on the Apple TV, see `AppleTvActor::end_hold`.

use crate::config_store::DeviceConfig;
use crate::device::{
    ActorStart, AppleTvActor, ConfigChanged, DeviceAddr, DeviceCache, DeviceContext, DeviceMsg,
    DeviceStatus, EventSink,
};
use crate::driver::handlers::{MediaPlayerHandler, RemoteHandler, SelectHandler};
use crate::driver::host::{HostRequest, HostRequests};
use crate::driver::link::{DeviceLink, Entities, connection};
use crate::driver::lost_pairing::{AccessMarks, LostPairings, PasswordMarks};
use crate::driver::release_gate::ReleaseGate;
use crate::driver::voice::SiriVoice;
use crate::entities::media_player::MediaFeatures;
use crate::entities::{
    EntityKind, SelectKind, SensorKind, media_player, remote, select, sensor, voice,
};
use crate::panics::{
    PanicReport, Panicked, Part, RESTART_WINDOW, RESTARTS, Restarts, abort_on_panic,
};
use futures::future::LocalBoxFuture;
use futures::{FutureExt, Stream, StreamExt};
use log::{error, info, warn};
use std::cell::Cell;
use std::collections::HashMap;
use std::convert::Infallible;
use std::net::IpAddr;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;
use strum::VariantArray;
use tokio::sync::{mpsc, oneshot};
use tokio::task::{AbortHandle, JoinHandle};
use ucr_integration::config::{DeviceChange, DeviceChanges, DeviceStore};
use ucr_integration::entity::NoCommands;
use ucr_integration::{DeviceConnection, DeviceHandle, Error, IntegrationHandle, Wanted};

/// The longest wait at the driver stop for the device actors to stop, see
/// [`ManagerTask::stop`]. Long enough for the lost ends that the actors send at their stop on a
/// live connection; a dead connection is not waited for until the timeout of ratv. It adds to
/// the wait of the library for the Remote connections.
pub const STOP_WAIT: Duration = Duration::from_secs(1);

/// Makes a device actor that reads its messages from the receiver. Returns the future of its
/// loop, which the manager runs with [`PanicReport::spawn_local`].
pub type MakeActor =
    Box<dyn Fn(ActorStart, mpsc::UnboundedReceiver<DeviceMsg>) -> LocalBoxFuture<'static, ()>>;

/// Makes an [`AppleTvActor`].
pub fn make_apple_tv(
    start: ActorStart,
    rx: mpsc::UnboundedReceiver<DeviceMsg>,
) -> LocalBoxFuture<'static, ()> {
    Box::pin(AppleTvActor::new(start).into_task(rx))
}

/// The values of a device that its actor finds on the network.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Learned {
    name: String,
    known_ids: Vec<String>,
    address: Option<IpAddr>,
}

impl Learned {
    fn of_owned(cfg: DeviceConfig) -> Self {
        Self {
            name: cfg.name,
            known_ids: cfg.known_ids,
            address: cfg.address,
        }
    }

    fn of(cfg: &DeviceConfig) -> Self {
        Self {
            name: cfg.name.clone(),
            known_ids: cfg.known_ids.clone(),
            address: cfg.address,
        }
    }

    /// Put the values into `cfg`.
    fn apply(self, cfg: &mut DeviceConfig) {
        cfg.name = self.name;
        cfg.known_ids = self.known_ids;
        cfg.address = self.address;
    }

    /// Put each value into `cfg`, the stored device, that still has its value of `before`: a
    /// change that another writer stored meanwhile stays. With a manual address, the address of
    /// `cfg` stays: the store keeps the address that the user entered.
    fn apply_over(self, before: &Self, cfg: &mut DeviceConfig) {
        if cfg.name == before.name {
            cfg.name = self.name;
        }
        if cfg.known_ids == before.known_ids {
            cfg.known_ids = self.known_ids;
        }
        if stores_address(cfg) && cfg.address == before.address {
            cfg.address = self.address;
        }
    }
}

/// Returns `true` if an address that the actor finds for `cfg` goes to the store. With a manual
/// address, the store keeps the address that the user entered, see [`Learned::apply_over`].
const fn stores_address(cfg: &DeviceConfig) -> bool {
    !cfg.manual_address
}

/// Keep the learned values of `memory` in `new` that a setup did not change: those that are
/// the same in `new` and in `old`, the stored device before the setup. With a manual address
/// in `new`, the address is kept only if `old` also has a manual address: a setup that turns
/// the manual address on wins.
///
/// Returns `true` if a kept value must be stored. A kept address of a device with a manual
/// address is not stored, see [`stores_address`].
fn keep_learned(new: &mut DeviceConfig, old: &DeviceConfig, memory: &DeviceConfig) -> bool {
    let name = new.name == old.name && new.name != memory.name;
    if name {
        new.name.clone_from(&memory.name);
    }
    let ids = new.known_ids == old.known_ids && new.known_ids != memory.known_ids;
    if ids {
        new.known_ids.clone_from(&memory.known_ids);
    }
    let address = new.address == old.address
        && (!new.manual_address || old.manual_address)
        && new.address != memory.address;
    if address {
        new.address = memory.address;
    }
    name || ids || (address && stores_address(new))
}

/// Returns `true` if `a` and `b` have the same learned values.
fn same_learned(a: &DeviceConfig, b: &DeviceConfig) -> bool {
    a.name == b.name && a.known_ids == b.known_ids && a.address == b.address
}

/// Returns `true` if `found` has a learned value that differs from `cfg` and that is stored:
/// the name, the known ids, or the address when [`stores_address`] is `true` for `cfg`.
fn stored_differs(cfg: &DeviceConfig, found: &DeviceConfig) -> bool {
    cfg.name != found.name
        || cfg.known_ids != found.known_ids
        || (stores_address(cfg) && cfg.address != found.address)
}

/// Store the learned values in the device with `key`, if it has the pairing id. A value is
/// stored only where the device still has its value of `before`. Errors are logged.
async fn store_learned(
    store: &DeviceStore<DeviceConfig>,
    key: &str,
    pairing_id: &str,
    before: &Learned,
    values: Learned,
) {
    let update = |cfg: &mut DeviceConfig| {
        if cfg.pairing_id == pairing_id {
            values.apply_over(before, cfg);
        }
    };
    if let Err(e) = store.update(key, update).await {
        warn!("Saving the configuration failed: {e}");
    }
}

/// The actor and the link of a device, made by [`Manager::run_device`].
struct Run {
    /// The key instance that the actor and the link got: a [`ConfigChanged`] or a [`Panicked`]
    /// from the actor or link of a removed or restarted device with the same key has another
    /// key instance.
    key: Arc<str>,
    /// Number of [`DeviceMsg::UpdateConfig`] messages sent to the actor.
    cfg_version: u64,
    link: AbortHandle,
}

/// One configured Apple TV.
struct Device {
    cfg: DeviceConfig,
    /// The address of the actor. The handlers of the entities have clones of it.
    actor: DeviceAddr,
    handle: DeviceHandle,
    entities: Entities,
    /// The features of the media player, for each new actor. Only the actors read and write it.
    features: Rc<Cell<MediaFeatures>>,
    /// `None` after the device was given up, see [`crate::panics`]. Also `None` during a
    /// restart.
    run: Option<Run>,
    /// The restarts after a panic, see [`Manager::panicked`].
    restarts: Restarts,
}

impl Device {
    /// Send `msg` to the actor.
    fn send(&self, msg: DeviceMsg) {
        self.actor.do_send(msg);
    }

    /// Use `cfg` and send it to the actor.
    fn update_config(&mut self, cfg: DeviceConfig) {
        self.cfg = cfg;
        if let Some(run) = &mut self.run {
            run.cfg_version += 1;
        }
        self.send(DeviceMsg::UpdateConfig(self.cfg.clone()));
    }

    /// Stop the link and the actor of [`Self::run`], which then is `None`. The cache file
    /// stays.
    fn end_run(&mut self) {
        if let Some(run) = self.run.take() {
            run.link.abort();
        }
        self.send(DeviceMsg::Stop {
            remove_cache: false,
            done: None,
        });
    }

    /// Stop the link and the actor, which deletes its cache file.
    fn stop(&self) {
        self.abort_link();
        self.send(DeviceMsg::Stop {
            remove_cache: true,
            done: None,
        });
    }

    /// Stop the link and the actor at the driver stop. The cache file stays. The returned
    /// receiver ends when the actor has stopped and has sent its lost ends, see
    /// [`DeviceMsg::Stop`].
    fn stop_kept(&self) -> oneshot::Receiver<Infallible> {
        let (done, stopped) = oneshot::channel();
        self.abort_link();
        self.send(DeviceMsg::Stop {
            remove_cache: false,
            done: Some(done),
        });
        stopped
    }

    fn abort_link(&self) {
        if let Some(run) = &self.run {
            run.link.abort();
        }
    }
}

/// The receivers of [`Device::stop_kept`] of each device, at the end of the manager.
type Stopping = Vec<oneshot::Receiver<Infallible>>;

/// Wait until each actor of `stopping` has stopped.
async fn all_stopped(stopping: Stopping) {
    // An error is the end: nothing is sent on the channels.
    futures::future::join_all(stopping).await;
}

/// The task of a running [`Manager`], see [`Manager::spawn`].
pub struct ManagerTask {
    task: JoinHandle<Stopping>,
    shutdown: oneshot::Sender<()>,
}

impl ManagerTask {
    /// End the manager at the driver stop: it stops each device actor, see the module docs.
    /// Waits until the actors have stopped, for at most [`STOP_WAIT`] in all. The manager may
    /// have ended already, after a library call failed at the stop of the driver: it has then
    /// stopped the actors.
    pub async fn stop(self) {
        // An error: the manager has ended.
        let _ = self.shutdown.send(());
        wait_stopped(self.task).await;
    }
}

/// Wait until the manager of `task` has ended and its actors have stopped, for at most
/// [`STOP_WAIT`] in all.
async fn wait_stopped(task: JoinHandle<Stopping>) {
    let ended = async {
        // An error: the task of the manager was canceled, and it stopped no actor. A panic of
        // the manager ends the driver.
        if let Ok(stopping) = task.await {
            all_stopped(stopping).await;
        }
    };
    if tokio::time::timeout(STOP_WAIT, ended).await.is_err() {
        warn!(
            "the devices did not stop within {} ms",
            STOP_WAIT.as_millis()
        );
    }
}

/// A read of the [`Manager`] between two changes. Only tests send one.
type Inspect = Box<dyn FnOnce(&Manager) + Send>;

/// The handle of a test to the [`Manager`].
#[cfg(test)]
#[derive(Clone)]
pub struct Reader {
    requests: mpsc::UnboundedSender<Inspect>,
}

/// The reads of a [`Reader`], for [`Manager::spawn_with`].
#[cfg(test)]
pub struct Reads {
    rx: mpsc::UnboundedReceiver<Inspect>,
}

/// A [`Reader`] and the receiver of its reads.
#[cfg(test)]
pub fn reader() -> (Reader, Reads) {
    let (requests, rx) = mpsc::unbounded_channel();
    (Reader { requests }, Reads { rx })
}

#[cfg(test)]
impl Reader {
    /// The devices in memory, by key. Empty when the manager has stopped.
    pub(crate) async fn devices(&self) -> Vec<DeviceConfig> {
        let (reply, answer) = oneshot::channel();
        let read: Inspect = Box::new(move |manager| {
            let mut devices: Vec<DeviceConfig> =
                manager.devices.values().map(|d| d.cfg.clone()).collect();
            devices.sort_unstable_by(|a, b| a.key.cmp(&b.key));
            let _ = reply.send(devices);
        });
        if self.requests.send(read).is_err() {
            return Vec::new();
        }
        answer.await.unwrap_or_default()
    }

    /// The value of `read` for the manager between two changes. A test can also queue messages
    /// for the manager in it. `None` when the manager has stopped.
    pub(crate) async fn read<T: Send + 'static>(
        &self,
        read: impl FnOnce(&Manager) -> T + Send + 'static,
    ) -> Option<T> {
        let (reply, answer) = oneshot::channel();
        let inspect: Inspect = Box::new(move |manager| {
            let _ = reply.send(read(manager));
        });
        self.requests.send(inspect).ok()?;
        answer.await.ok()
    }

    /// The address of the actor of the device with `key`, as its handlers have it.
    pub(crate) async fn actor(&self, key: &str) -> Option<DeviceAddr> {
        let (reply, answer) = oneshot::channel();
        let key = key.to_owned();
        let read: Inspect = Box::new(move |manager| {
            let _ = reply.send(manager.devices.get(key.as_str()).map(|d| d.actor.clone()));
        });
        self.requests.send(read).ok()?;
        answer.await.ok().flatten()
    }
}

/// The configured devices, see the module docs.
pub struct Manager {
    integration: IntegrationHandle,
    ctx: Arc<DeviceContext>,
    devices: HashMap<Arc<str>, Device>,
    changes: DeviceChanges<DeviceConfig>,
    make_actor: MakeActor,
    configs: mpsc::UnboundedSender<ConfigChanged>,
    configs_rx: mpsc::UnboundedReceiver<ConfigChanged>,
    /// The panics of the actors and links.
    panics: mpsc::UnboundedSender<Panicked>,
    panics_rx: mpsc::UnboundedReceiver<Panicked>,
    store: DeviceStore<DeviceConfig>,
    /// The devices that rejected the credentials, shared with the setup flow.
    lost: LostPairings,
    /// The devices whose Apple TV refused the AirPlay password of the device, or the lack of
    /// one.
    passwords: PasswordMarks,
    /// The devices whose Apple TV allows only people of its home.
    access: AccessMarks,
}

#[allow(
    clippy::future_not_send,
    reason = "the manager runs as a local task: `MakeActor` is not `Send`"
)]
impl Manager {
    /// A manager with the devices of `store`, each with its saved cache. `make_actor` makes
    /// each device actor, see [`make_apple_tv`]. The links mark the devices that rejected the
    /// credentials in `lost`, the devices that need an AirPlay password in `passwords`, and the
    /// devices whose Apple TV allows only people of its home in `access`.
    ///
    /// # Errors
    ///
    /// An error of the library, see [`Self::add`].
    pub async fn new(
        integration: IntegrationHandle,
        ctx: Arc<DeviceContext>,
        store: DeviceStore<DeviceConfig>,
        make_actor: MakeActor,
        lost: LostPairings,
        passwords: PasswordMarks,
        access: AccessMarks,
    ) -> Result<Self, Error> {
        let (configs, configs_rx) = mpsc::unbounded_channel();
        let (panics, panics_rx) = mpsc::unbounded_channel();
        // The first changes are the stored devices. Later changes, also those while the
        // devices are added below, come as changes of this list.
        let mut changes = store.changes();
        let mut devices = Vec::new();
        while let Some(Some(DeviceChange::Added(cfg))) = changes.next().now_or_never() {
            devices.push(cfg);
        }
        info!("{} configured Apple TV devices", devices.len());
        let mut manager = Self {
            integration,
            ctx,
            devices: HashMap::with_capacity(devices.len()),
            changes,
            make_actor,
            configs,
            configs_rx,
            panics,
            panics_rx,
            store,
            lost,
            passwords,
            access,
        };
        for cfg in devices {
            let cache = manager
                .ctx
                .store
                .load_cache(&cfg.key)
                .await
                .unwrap_or_default();
            manager.add(cfg, cache).await?;
        }
        Ok(manager)
    }

    /// Run the manager as a local task: follow the stored devices, handle the configurations and
    /// panics of the actors, and serve the `requests` of the setup flow, until
    /// [`ManagerTask::stop`] or until a library call fails after the stop of the driver. A panic
    /// of the manager ends the driver: all devices need it.
    pub fn spawn(self, requests: HostRequests) -> ManagerTask {
        self.spawn_reading(requests, futures::stream::pending())
    }

    /// As [`Self::spawn`], and answer the reads of a test. Ends also when the test drops its
    /// [`Reader`].
    #[cfg(test)]
    pub fn spawn_with(self, requests: HostRequests, reads: Reads) -> ManagerTask {
        let reads = tokio_stream::wrappers::UnboundedReceiverStream::new(reads.rx);
        self.spawn_reading(requests, reads)
    }

    /// [`Self::spawn`] with the reads of [`Self::serve`].
    fn spawn_reading(
        self,
        requests: HostRequests,
        reads: impl Stream<Item = Inspect> + Unpin + 'static,
    ) -> ManagerTask {
        let (shutdown, shutdown_rx) = oneshot::channel();
        let ended = async move {
            // A dropped sender does not end the manager.
            if shutdown_rx.await.is_err() {
                std::future::pending::<()>().await;
            }
        };
        let serve = self.serve(requests, reads, ended);
        let task = tokio::task::spawn_local(abort_on_panic("device manager", serve));
        ManagerTask { task, shutdown }
    }

    /// The loop of [`Self::spawn`]. Each item of `reads` reads the manager between two changes.
    /// Ends when `shutdown` ends, and then stops each actor, see [`Device::stop_kept`].
    async fn serve(
        mut self,
        mut requests: HostRequests,
        mut reads: impl Stream<Item = Inspect> + Unpin,
        shutdown: impl Future<Output = ()>,
    ) -> Stopping {
        let mut shutdown = std::pin::pin!(shutdown);
        // The setup flow has a sender of the requests.
        let mut setup = true;
        loop {
            let result = tokio::select! {
                // The stop of the driver comes first: it waits only a short time. A panic
                // comes before the configurations: the values that a panicked actor found are
                // then dropped, as its run has ended. The configurations that the actors found
                // come before a later change. A request of the setup comes before a read.
                biased;
                () = &mut shutdown => break,
                Some(panicked) = self.panics_rx.recv() => self.panicked(panicked).await,
                Some(changed) = self.configs_rx.recv() => self.config_changed(changed).await,
                Some(change) = self.changes.next() => self.store_changed(change).await,
                request = requests.next(), if setup => match request {
                    Some(HostRequest::StartAgain(key)) => self.start_again(&key).await,
                    Some(HostRequest::PasswordStored(key)) => {
                        self.password_stored(&key);
                        Ok(())
                    }
                    None => {
                        setup = false;
                        Ok(())
                    }
                },
                read = reads.next() => match read {
                    Some(read) => {
                        read(&self);
                        Ok(())
                    }
                    // The test is done.
                    None => break,
                },
            };
            match result {
                Ok(()) => {}
                Err(Error::Stopped) => {
                    info!("device manager stopped: the driver stops");
                    break;
                }
                Err(e) => warn!("changing the devices failed: {e}"),
            }
        }
        self.devices.values().map(Device::stop_kept).collect()
    }

    /// Change the devices of the driver to match a change of the store.
    async fn store_changed(&mut self, change: DeviceChange<DeviceConfig>) -> Result<(), Error> {
        match change {
            DeviceChange::Added(cfg) => {
                info!("[{}] added", cfg.name);
                self.add(cfg, DeviceCache::default()).await
            }
            DeviceChange::Updated { old, new } => self.updated(&old, new).await,
            DeviceChange::Removed(cfg) => {
                info!("[{}] removed", cfg.name);
                self.remove(&cfg.key).await
            }
            // The library may add other kinds of change.
            _ => Ok(()),
        }
    }

    /// A stored device changed from `old` to `new`: by the manager itself, a setup or a
    /// restore. The actor gets the new configuration, with the learned values that the change
    /// did not change, see the module docs. An actor that has these values already gets no
    /// message. A device without an actor starts again with the new configuration, see
    /// [`Self::start_again`].
    async fn updated(&mut self, old: &DeviceConfig, new: DeviceConfig) -> Result<(), Error> {
        let key = new.key.clone();
        let Some(device) = self.devices.get_mut(key.as_str()) else {
            // An earlier add failed.
            return self.add(new, DeviceCache::default()).await;
        };
        if new == device.cfg {
            return Ok(());
        }
        let stored = Learned::of(&new);
        let mut cfg = new;
        let store = keep_learned(&mut cfg, old, &device.cfg);
        let renamed = device.cfg.name != cfg.name;
        // No message when only kept values differ from the stored device, for example a found
        // address of a device with a manual address after the manager stored a found name: the
        // actor has them.
        let mut result = Ok(());
        if cfg != device.cfg {
            info!("[{}] configuration changed", cfg.name);
            if device.run.is_some() {
                device.update_config(cfg);
            } else {
                // The device has no actor: a new one starts with the new configuration.
                device.cfg = cfg;
                result = self.start_again(&key).await;
            }
        }
        if store {
            self.store_learned(&key, &stored).await;
        }
        if renamed && let Some(device) = self.devices.get(key.as_str()) {
            // The actor names the media player: the one it has, or the one `start_again` made.
            debug_assert!(device.run.is_some(), "the device has an actor");
            let renamed = redefine(&device.entities, &device.cfg, self.ctx.press_and_hold).await;
            // The first error.
            result = result.and(renamed);
        }
        result
    }

    /// Start the device with `key` again for a setup, if it has no actor (see
    /// [`crate::panics`]): with the configuration in memory and new restarts. A device with an
    /// actor or a key that is not configured changes nothing. So a setup that comes both as a
    /// [`HostRequest::StartAgain`] and as a store change starts the device once, in either
    /// order: the one that comes second finds an actor, and a changed configuration then goes to
    /// that actor.
    async fn start_again(&mut self, key: &str) -> Result<(), Error> {
        let Some(device) = self.devices.get_mut(key).filter(|d| d.run.is_none()) else {
            return Ok(());
        };
        device.restarts = Restarts::default();
        info!("[{}] starting the device again", device.cfg.name);
        self.restart(key).await
    }

    /// The setup stored the AirPlay password that the device with `key` has, entered again:
    /// tell its actor, which then tries MRP with the password. A device without an actor gets
    /// no message: a new actor tries MRP at its first connect. A key that is not configured
    /// changes nothing.
    fn password_stored(&self, key: &str) {
        if let Some(device) = self.devices.get(key).filter(|d| d.run.is_some()) {
            device.send(DeviceMsg::PasswordStored);
        }
    }

    /// Add a device with a new actor that starts with `cache`.
    ///
    /// # Errors
    ///
    /// An error of the library. Then the device is not added, and no actor runs.
    async fn add(&mut self, cfg: DeviceConfig, cache: DeviceCache) -> Result<(), Error> {
        let handle = self.integration.add_device(cfg.key.as_str()).await?;
        // Right after the device was added, before its entities: a Remote can start to use the
        // device as soon as it has an entity.
        let wanted = handle.wanted();
        // Commands wait in the queue until the actor runs.
        let (tx, rx) = mpsc::unbounded_channel();
        let actor = DeviceAddr::new(tx);
        let (entities, features) = match add_entities(
            &handle,
            &cfg,
            &actor,
            self.ctx.press_and_hold,
            self.ctx.search(),
        )
        .await
        {
            Ok(added) => added,
            Err(e) => {
                let _ = handle.remove().await;
                return Err(e);
            }
        };
        let mut device = Device {
            cfg,
            actor,
            handle,
            entities,
            features,
            run: None,
            restarts: Restarts::default(),
        };
        device.run = Some(self.run_device(&device, wanted, rx, cache));
        self.devices.insert(device.cfg.key.as_str().into(), device);
        Ok(())
    }

    /// Remove a device: remove it from the library, then stop its link and its actor, which
    /// deletes its cache file. So a command handler rarely meets a stopped actor. The actor
    /// stops also when the library call fails. Then remove the marks of the device in the
    /// [`LostPairings`], the [`PasswordMarks`] and the [`AccessMarks`], and its images from the
    /// artwork store. The
    /// manager deletes the cache file of a device without an actor. A key that is not configured
    /// changes nothing.
    async fn remove(&mut self, key: &str) -> Result<(), Error> {
        let Some((key_instance, device)) = self.devices.remove_entry(key) else {
            return Ok(());
        };
        let removed = device.handle.remove().await;
        device.stop();
        if device.run.is_none() {
            self.ctx.store.remove_cache(key_instance);
        }
        // The stopped link does not run again, so it cannot set a mark after this.
        self.lost.remove(key);
        self.passwords.remove(key);
        self.access.remove(key);
        // After the entities are removed: no entity reports an image that is removed here.
        if let Err(e) = self.ctx.artwork.scoped(key).clear().await {
            warn!("[{}] cannot remove the artwork: {e}", device.cfg.name);
        }
        removed
    }

    /// Start an actor and a link for `device`, with a new key instance. The actor reads `rx`,
    /// the receiver of [`Device::actor`], and starts with `cache`. Take `wanted` as
    /// [`DeviceLink::new`] says. A panic of the actor or the link goes to [`Self::panicked`].
    fn run_device(
        &self,
        device: &Device,
        wanted: Wanted,
        rx: mpsc::UnboundedReceiver<DeviceMsg>,
        cache: DeviceCache,
    ) -> Run {
        let key: Arc<str> = device.cfg.key.as_str().into();
        let (sink, events_rx) = EventSink::channel(self.configs.clone());
        let start = ActorStart {
            key: key.clone(),
            cfg: device.cfg.clone(),
            cache,
            ctx: self.ctx.clone(),
            sink,
            features: device.features.clone(),
        };
        let actor = (self.make_actor)(start, rx);
        self.panic_report(&key).spawn_local(Part::Actor, actor);
        let link = DeviceLink::new(
            device.handle.clone(),
            wanted,
            device.entities.clone(),
            device.actor.clone(),
            events_rx,
            self.lost.mark(key.clone()),
            self.passwords.mark(key.clone()),
            self.access.mark(key.clone()),
        );
        let link = self.panic_report(&key).spawn_local(Part::Link, link.run());
        Run {
            key,
            cfg_version: 0,
            link,
        }
    }

    /// The report of the panics of the actor or link that gets the key instance `key`.
    fn panic_report(&self, key: &Arc<str>) -> PanicReport {
        PanicReport::new(key.clone(), self.panics.clone())
    }

    /// The actor or the link of a device panicked: stop what is left of both, and restart the
    /// device with a new actor and link. At most [`RESTARTS`] restarts in [`RESTART_WINDOW`];
    /// after a panic past that limit, the device stays unreachable until a setup of the device
    /// finishes, see [`Self::start_again`], or the driver restarts.
    async fn panicked(&mut self, panicked: Panicked) -> Result<(), Error> {
        let Panicked { key, part } = panicked;
        // From the actor or link of a removed device, or of one that was restarted. A device
        // without an actor has stopped both already: the other one can panic at its stop.
        let Some(device) = self
            .devices
            .get_mut(&*key)
            .filter(|d| d.run.as_ref().is_some_and(|r| Arc::ptr_eq(&r.key, &key)))
        else {
            return Ok(());
        };
        // On the sender of the old actor, before the restart points the address to the new one.
        device.end_run();
        // The new link sets the marks again from the events of the new actor. A device that is
        // not restarted has no link that clears them.
        self.lost.remove(&key);
        self.passwords.remove(&key);
        self.access.remove(&key);
        let minutes = RESTART_WINDOW.as_secs() / 60;
        let Some(count) = device.restarts.add(tokio::time::Instant::now()) else {
            error!(
                "[{}] the {part} panicked after {RESTARTS} restarts in {minutes} min: the device \
                 stays unreachable until a setup of the device finishes or the driver restarts",
                device.cfg.name
            );
            // The cache can be what makes the actor panic at its start.
            self.ctx.store.remove_cache(key.clone());
            return device
                .handle
                .set_connection(DeviceConnection::Unreachable)
                .await;
        };
        error!(
            "[{}] the {part} panicked: restarting the device, restart {count} of {RESTARTS} in \
             {minutes} min",
            device.cfg.name
        );
        self.restart(&key).await
    }

    /// Start a new actor and link for the device with `key`, with the configuration in memory
    /// and the cache file, see [`Self::run_device`]. The entities stay, and the address of their
    /// handlers sends to the new actor. Stop the old actor and link first.
    async fn restart(&mut self, key: &str) -> Result<(), Error> {
        let Some(device) = self.devices.get(key) else {
            return Ok(());
        };
        debug_assert!(device.run.is_none(), "the old actor and link are stopped");
        // From here on, messages wait in the queue of the new actor.
        let (tx, rx) = mpsc::unbounded_channel();
        device.actor.repoint(tx);
        let cache = self.ctx.store.load_cache(key).await.unwrap_or_default();
        let wanted = device.handle.wanted();
        let shown = connection(DeviceStatus::Disconnected, wanted.get());
        let run = self.run_device(device, wanted, rx, cache);
        let Some(device) = self.devices.get_mut(key) else {
            return Ok(());
        };
        device.run = Some(run);
        // The new actor sends no status at its start, so the library still shows the connection
        // of the old link. The old connection is closed or closing: after a panic of the link,
        // the send of its lost ends at the stop can keep it open while the new actor connects.
        // The new link runs only after this call starts, and shows `Connected` only after a
        // connect and `CONNECTED_HOLD`; a failed connect shows the same `Unreachable`.
        match shown {
            Some(shown) => device.handle.set_connection(shown).await,
            None => Ok(()),
        }
    }

    /// Take the values that the device found on the network, and store them.
    async fn config_changed(&mut self, changed: ConfigChanged) -> Result<(), Error> {
        let ConfigChanged { key, cfg, version } = changed;
        // From the actor of a removed device, or from an actor that did not handle the last
        // `UpdateConfig` yet: it has old values.
        let Some(device) = self.devices.get_mut(&*key).filter(|d| {
            d.run
                .as_ref()
                .is_some_and(|r| Arc::ptr_eq(&r.key, &key) && r.cfg_version == version)
        }) else {
            return Ok(());
        };
        if same_learned(&device.cfg, &cfg) {
            return Ok(());
        }
        let renamed = device.cfg.name != cfg.name;
        // An address alone is stored only without a manual address.
        let store = stored_differs(&device.cfg, &cfg);
        // The values in memory from before, if the found values are stored. The store has
        // them too, except the address of a device with a manual address.
        let before = store.then(|| Learned::of(&device.cfg));
        let mut learned = device.cfg.clone();
        Learned::of_owned(cfg).apply(&mut learned);
        // A device that cannot be read again is not stored.
        if let Err(e) = learned.check() {
            warn!("[{}] found values not saved: {e}", device.cfg.name);
            return Ok(());
        }
        if before.is_some() {
            info!("[{}] saving changed configuration", learned.name);
        }
        device.cfg = learned;
        let result = if renamed {
            // The actor that found the name has named the media player.
            debug_assert!(device.run.is_some(), "the device has an actor");
            redefine(&device.entities, &device.cfg, self.ctx.press_and_hold).await
        } else {
            Ok(())
        };
        if let Some(before) = &before {
            self.store_learned(&key, before).await;
        }
        result
    }

    /// Store the learned values in memory of the device with `key`, where the stored device
    /// still has the values of `before`, and wait for the write.
    async fn store_learned(&self, key: &str, before: &Learned) {
        let Some(device) = self.devices.get(key) else {
            return;
        };
        let values = Learned::of(&device.cfg);
        store_learned(&self.store, key, &device.cfg.pairing_id, before, values).await;
    }
}

/// Add the entities of the device of `cfg`, one of each [`EntityKind`], with handlers that
/// send to `actor`. `press_and_hold`: the media player and the remote entity have the
/// press-and-hold feature. The handlers share a new [`ReleaseGate`], which [`Entities::gate`]
/// keeps. The media player has all features that follow the Apple TV, and the search features
/// with `search`. Also returns the cell of its features for the actors of the device, see
/// [`ActorStart::features`].
pub(super) async fn add_entities(
    device: &DeviceHandle,
    cfg: &DeviceConfig,
    actor: &DeviceAddr,
    press_and_hold: bool,
    search: bool,
) -> Result<(Entities, Rc<Cell<MediaFeatures>>), Error> {
    let features = MediaFeatures::ALL.with_search(search);
    // Before the first entity: a Remote can start to use the device as soon as it has one.
    let gate = ReleaseGate::new(device);
    let addr = || actor.clone();
    let media_player = device
        .add_media_player(
            media_player::entity(cfg, press_and_hold, features),
            MediaPlayerHandler {
                actor: addr(),
                gate: gate.clone(),
                entity_id: EntityKind::MediaPlayer.entity_id(&cfg.key),
                press_and_hold,
            },
        )
        .await?;
    let remote = device
        .add_entity(
            remote::entity(cfg, press_and_hold),
            RemoteHandler {
                actor: addr(),
                gate: gate.clone(),
                press_and_hold,
            },
        )
        .await?;
    let voice = device
        .add_voice_assistant(voice::entity(cfg), SiriVoice::new(addr()))
        .await?;
    let mut selects = Vec::with_capacity(SelectKind::VARIANTS.len());
    for &kind in SelectKind::VARIANTS {
        let handler = SelectHandler {
            actor: addr(),
            gate: gate.clone(),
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
    let entities = Entities {
        gate,
        media_player,
        remote,
        voice,
        selects: selects.try_into().map_err(|_| count())?,
        sensors: sensors.try_into().map_err(|_| count())?,
    };
    // After the last await: the cell is not `Send`.
    let features = Rc::new(Cell::new(features));
    Ok((entities, features))
}

/// Give the entities the names of `cfg`, except the media player: the actor of the device sends
/// its definition with the name and its features, see `AppleTvActor::set_config`. Call it only
/// while the device has an actor. The library keeps the attributes and subscriptions.
/// `press_and_hold`: the remote entity has the press-and-hold feature, as in [`add_entities`].
async fn redefine(
    entities: &Entities,
    cfg: &DeviceConfig,
    press_and_hold: bool,
) -> Result<(), Error> {
    entities
        .remote
        .redefine(remote::entity(cfg, press_and_hold))
        .await?;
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
    use crate::apple_music::token::DeveloperToken;
    use crate::config_store::tests::{device, password, test_dir, user_token, with_unknown};
    use crate::config_store::{FileStore, UnknownFields, device_key, open_devices};
    use crate::device::{
        DEVICE_STOPPED, DeviceEvent, SiriEvent, local, panic_msg, save_cache_now,
        volume_control_msg,
    };
    use crate::driver::host::{ManagerHost, host};
    use crate::entities::media_player::PlayerChange;
    use crate::entities::voice::VOICE_SAMPLE_RATE;
    use crate::entities::{Change, entity_name};
    use crate::setup::{Network, Ratv, apple_tv_flow};
    use crate::test_support::{
        PNG, TestDriver, WAIT_LIMIT, subscribe, until, until_async, until_with,
    };
    use serde_json::{Value, json};
    use std::cell::{Cell, RefCell};
    use std::path::PathBuf;
    use std::rc::Rc;
    use tokio::sync::watch;
    use ucr_integration::artwork::ArtworkSource;
    use ucr_integration_testing::TestRemote;

    /// A fake actor that the manager started.
    pub(crate) struct Started {
        pub(crate) key: Arc<str>,
        /// The cache as JSON.
        cache: Value,
        /// The configuration that the actor started with.
        pub(crate) cfg: DeviceConfig,
        rx: mpsc::UnboundedReceiver<DeviceMsg>,
        /// Sends to the link of the device and to the manager, as the actor does.
        pub(crate) sink: EventSink,
        /// The features cell of the device, see [`ActorStart::features`].
        pub(crate) features: Rc<Cell<MediaFeatures>>,
        /// Makes the task of the fake actor panic, see [`fake_panic`].
        trigger: Option<oneshot::Sender<()>>,
        /// Ends when the task of the fake actor has ended.
        ended: Option<oneshot::Receiver<Infallible>>,
    }

    impl Started {
        /// The names of the queued messages.
        pub(crate) fn messages(&mut self) -> Vec<String> {
            std::iter::from_fn(|| self.rx.try_recv().ok())
                .map(|msg| match msg {
                    DeviceMsg::Connect => "Connect".into(),
                    DeviceMsg::Disconnect => "Disconnect".into(),
                    DeviceMsg::Stop { remove_cache, .. } => format!("Stop({remove_cache})"),
                    DeviceMsg::UpdateConfig(cfg) => {
                        format!("UpdateConfig({})", cfg.name)
                    }
                    DeviceMsg::PasswordStored => "PasswordStored".into(),
                    DeviceMsg::Command(cmd, _) => format!("Command({})", cmd.name),
                    _ => "another message".into(),
                })
                .collect()
        }

        /// Sends a wanted status of the actor to the link of the device.
        pub(crate) fn status(&self, status: DeviceStatus, rejected: bool) {
            let wanted = true;
            self.sink.send_event(DeviceEvent::Status {
                status,
                wanted,
                rejected,
            });
        }
    }

    pub(crate) type Actors = Rc<RefCell<Vec<Started>>>;

    /// Makes fake actors and keeps them in the returned list.
    pub(crate) fn fake_actors() -> (Actors, MakeActor) {
        let actors = Actors::default();
        let list = actors.clone();
        let make: MakeActor = Box::new(move |start: ActorStart, rx| {
            let (trigger, triggered) = oneshot::channel::<()>();
            let (done, ended) = oneshot::channel::<Infallible>();
            list.borrow_mut().push(Started {
                key: start.key,
                cache: serde_json::to_value(&start.cache).expect("json"),
                cfg: start.cfg,
                rx,
                sink: start.sink,
                features: start.features,
                trigger: Some(trigger),
                ended: Some(ended),
            });
            // Ends without a panic when the test drops `trigger`.
            let run = async move {
                let _done = done;
                assert!(triggered.await.is_err(), "test panic of the actor");
            };
            Box::pin(run)
        });
        (actors, make)
    }

    /// Makes the task of the fake actor `index` of `actors` panic. The returned future ends after
    /// the task has ended and the panic was reported.
    fn fake_panic(actors: &Actors, index: usize) -> impl Future<Output = ()> + use<> {
        let mut actors = actors.borrow_mut();
        let fake = &mut actors[index];
        let trigger = fake.trigger.take().expect("the actor did not panic before");
        let ended = fake.ended.take().expect("the actor did not panic before");
        async move {
            let _ = trigger.send(());
            // The report is sent in the same poll of the task as the end.
            let _ = ended.await;
        }
    }

    /// Makes real device actors and counts them.
    fn real_actors() -> (Rc<Cell<usize>>, MakeActor) {
        let count = Rc::new(Cell::new(0));
        let counter = count.clone();
        let actors: MakeActor = Box::new(move |start: ActorStart, rx| {
            counter.set(counter.get() + 1);
            make_apple_tv(start, rx)
        });
        (count, actors)
    }

    /// A second device.
    pub(crate) fn other() -> DeviceConfig {
        let id = "11:22:33:44:55:66";
        DeviceConfig {
            pairing_id: id.into(),
            key: device_key(id),
            name: "Den".into(),
            ..device()
        }
    }

    /// A third device.
    fn attic() -> DeviceConfig {
        let id = "22:33:44:55:66:77";
        DeviceConfig {
            pairing_id: id.into(),
            key: device_key(id),
            name: "Attic".into(),
            ..device()
        }
    }

    /// [`device`] with another pairing id that has the same key, as a backup can have it.
    fn repaired() -> DeviceConfig {
        let cfg = DeviceConfig {
            pairing_id: "aa:bb:cc:dd:ee:ff".into(),
            ..device()
        };
        assert_eq!(device().key, cfg.key);
        cfg
    }

    /// More settings of [`Running::start_extra`].
    #[derive(Default)]
    pub(crate) struct Extra {
        /// The Apple Music API of the setup. `None`: the menu has no Apple Music actions.
        pub(crate) api: Option<crate::apple_music::api::Api>,
        /// The settings and the limits of the sign-in page. `None`: a free port on 127.0.0.1
        /// and the default limits.
        pub(crate) sign_in: Option<(
            crate::apple_music::sign_in::Settings,
            crate::apple_music::sign_in::Limits,
        )>,
        /// The driver traces each message, see `UC_API_MSG_TRACING`.
        pub(crate) tracing: bool,
    }

    /// A driver with a running manager and the setup flow.
    pub(crate) struct Running {
        pub(crate) driver: TestDriver,
        /// Sends the requests of a setup, as the setup flow does.
        pub(crate) host: ManagerHost,
        pub(crate) reader: Reader,
        pub(crate) dir: PathBuf,
        /// The stored devices.
        pub(crate) devices: DeviceStore<DeviceConfig>,
        /// The cache files.
        pub(crate) files: FileStore,
        /// The devices that rejected the credentials.
        pub(crate) lost: LostPairings,
        /// The devices that need an AirPlay password.
        pub(crate) passwords: PasswordMarks,
        /// The devices whose Apple TV allows only people of its home.
        pub(crate) access: AccessMarks,
        /// The developer token of the media players.
        pub(crate) developer_token: watch::Sender<Option<DeveloperToken>>,
        /// A drop keeps the manager running.
        pub(crate) manager: ManagerTask,
    }

    impl Running {
        /// Like [`Self::start_with`], with the setup flow on the network of ratv. The name gets
        /// the prefix `manager-`.
        #[allow(clippy::future_not_send, reason = "`MakeActor` is not `Send`")]
        async fn start(
            name: &str,
            devices: &[&DeviceConfig],
            files: &[(&str, &str)],
            make: MakeActor,
        ) -> Self {
            let network = Ratv {
                client_name: "test".into(),
            };
            let name = format!("manager-{name}");
            Self::start_with(&name, devices, files, make, network).await
        }

        /// Writes `devices` to `config.json` in a new directory for `name`, then starts a
        /// driver with the setup flow on `network`, and a manager that loads the devices. Run
        /// it on a `LocalSet`.
        #[allow(clippy::future_not_send, reason = "`MakeActor` is not `Send`")]
        pub(crate) async fn start_with(
            name: &str,
            devices: &[&DeviceConfig],
            files: &[(&str, &str)],
            make: MakeActor,
            network: impl Network,
        ) -> Self {
            Self::start_extra(name, devices, files, make, network, Extra::default()).await
        }

        /// [`Self::start_with`] with `extra`.
        #[allow(clippy::future_not_send, reason = "`MakeActor` is not `Send`")]
        pub(crate) async fn start_extra(
            name: &str,
            devices: &[&DeviceConfig],
            files: &[(&str, &str)],
            make: MakeActor,
            network: impl Network,
            extra: Extra,
        ) -> Self {
            // Boxed: the future is large.
            Box::pin(Self::start_hooked(
                name,
                devices,
                files,
                make,
                network,
                false,
                extra,
                async |_| {},
            ))
            .await
        }

        /// [`Self::start_with`] that runs `hook` after the manager loaded the devices and
        /// before it runs. `press_and_hold`: the value of the switch, see
        /// [`DeviceContext::press_and_hold`].
        #[allow(clippy::future_not_send, reason = "`MakeActor` is not `Send`")]
        #[allow(clippy::too_many_arguments, reason = "a test helper with its settings")]
        async fn start_hooked(
            name: &str,
            devices: &[&DeviceConfig],
            files: &[(&str, &str)],
            make: MakeActor,
            network: impl Network,
            press_and_hold: bool,
            extra: Extra,
            hook: impl AsyncFnOnce(&DeviceStore<DeviceConfig>),
        ) -> Self {
            let dir = test_dir(name);
            for (file, text) in files {
                std::fs::write(dir.join(file), text).expect("file");
            }
            let list = serde_json::to_vec(devices).expect("json");
            std::fs::write(dir.join("config.json"), list).expect("config");
            let store = open_devices(&dir).await.expect("open");
            let files = FileStore::new(&dir);
            let (host, requests) = host();
            let (reader, reads) = reader();
            let pairings = LostPairings::default();
            let passwords = PasswordMarks::default();
            let access = AccessMarks::default();
            // The token of the file `apple_music.json` in `dir`, which a test can change through
            // the sender, and the setup too.
            let (developer_token, tokens) =
                watch::channel(crate::apple_music::token::load(&dir).await);
            let local = crate::apple_music::sign_in::Settings {
                port: 0,
                interface: std::net::Ipv4Addr::LOCALHOST,
                url: None,
            };
            let limits = crate::apple_music::sign_in::Limits::DEFAULT;
            let music = crate::setup::MusicSetup {
                api: extra.api,
                dir: dir.clone(),
                tokens: developer_token.clone(),
                sign_in: Some(extra.sign_in.unwrap_or((local, limits))),
            };
            let flow = apple_tv_flow(
                network,
                store.clone(),
                pairings.clone(),
                passwords.clone(),
                access.clone(),
                host.clone(),
                music,
            )
            .expect("texts");
            let tracing = extra.tracing;
            let driver = TestDriver::start_with(|builder| {
                let builder = builder.setup(flow);
                if tracing {
                    builder.message_tracing(ucr_integration::MessageTracing::All)
                } else {
                    builder
                }
            })
            .await;
            // No HTTPS client for the actors: the search features follow the token alone, and
            // no browse request goes to Apple.
            let ctx = Arc::new(DeviceContext {
                client_name: "test".into(),
                store: files.clone(),
                artwork: driver.handle().artwork(),
                press_and_hold,
                developer_token: tokens,
                apple_music: crate::apple_music::AppleMusic {
                    api: None,
                    languages: crate::apple_music::Languages::Fixed(None),
                },
            });
            let manager = Manager::new(
                driver.handle().clone(),
                ctx,
                store.clone(),
                make,
                pairings.clone(),
                passwords.clone(),
                access.clone(),
            )
            .await
            .expect("load the devices");
            hook(&store).await;
            let manager = manager.spawn_with(requests, reads);
            Self {
                driver,
                host,
                reader,
                dir,
                devices: store,
                files,
                lost: pairings,
                passwords,
                access,
                developer_token,
                manager,
            }
        }

        async fn stop(self, remotes: impl IntoIterator<Item = TestRemote>) {
            for remote in remotes {
                remote.close().await;
            }
            self.driver.stop().await.expect("a clean stop");
            self.files.flush().await;
            let _ = std::fs::remove_dir_all(&self.dir);
        }

        /// The device with `key` in memory.
        pub(crate) async fn device(&self, key: &str) -> Option<DeviceConfig> {
            let devices = self.reader.devices().await;
            devices.into_iter().find(|d| d.key == key)
        }
    }

    async fn request(remote: &mut TestRemote, msg: &str, data: Option<Value>) -> Value {
        let answer = remote.request(msg, data).await.expect("an answer");
        assert_eq!(200, answer["code"], "{answer}");
        answer["msg_data"].clone()
    }

    /// The entity ids and English names of the available entities.
    async fn available(remote: &mut TestRemote) -> Vec<(String, String)> {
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

    /// The English name of the entity `id`.
    async fn entity_name_of(remote: &mut TestRemote, id: &str) -> Option<String> {
        let entities = available(remote).await;
        entities.into_iter().find(|(e, _)| e == id).map(|e| e.1)
    }

    /// The state of an entity, as `get_entity_states` gives it.
    async fn state(remote: &mut TestRemote, entity_id: &str) -> Value {
        let states = request(remote, "get_entity_states", None).await;
        states
            .as_array()
            .expect("list")
            .iter()
            .find(|s| s["entity_id"] == entity_id)
            .map_or(Value::Null, |s| s["attributes"]["state"].clone())
    }

    /// Each device has one entity of each kind, and one actor: the first changes of the store do
    /// not add the devices again. A subscription connects only the device of the subscribed entity.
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
            subscribe(&mut remote, &[&EntityKind::MediaPlayer.entity_id(&a.key)]).await;
            // The list is in the order of the file.
            assert_eq!(*a.key, *actors.borrow()[0].key);
            until("the connect of the subscribed device", || {
                actors.borrow_mut()[0].messages() == ["Connect"]
            })
            .await;
            assert_eq!(Vec::<String>::new(), actors.borrow_mut()[1].messages());
            assert_eq!(2, actors.borrow().len());
            running.stop([remote]).await;
        })
        .await;
    }

    /// The cache of each device is loaded at the start. A restore with the same pairing id
    /// keeps the actor and its cache: the actor gets the new configuration. A new name in the
    /// backup changes the entity names, except the one of the media player: its actor names it.
    /// The actor gets the features cell with all features.
    #[tokio::test]
    async fn startup_loads_the_cache_and_a_restore_keeps_the_actor() {
        local(async {
            let (actors, start) = fake_actors();
            let cfg = device();
            let cache = format!("cache_{}.json", cfg.key);
            let text = r#"{"apps":[{"bundle_id":"com.example.app","name":"Cached App"}],"airplay_devices":[]}"#;
            let running = Running::start("restore", &[&cfg], &[(&cache, text)], start).await;
            assert_eq!("Cached App", actors.borrow()[0].cache["apps"][0]["name"]);
            assert_eq!(MediaFeatures::ALL, actors.borrow()[0].features.get());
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
            let remote_id = EntityKind::Remote.entity_id(&cfg.key);
            let remote_name = entity_name(&renamed.name, EntityKind::Remote);
            running
                .devices
                .replace(vec![renamed])
                .await
                .expect("restored");
            until_async(
                "the new name",
                async || entity_name_of(&mut remote, &remote_id).await,
                |name| name.as_ref() == Some(&remote_name),
            )
            .await;
            let player_name = entity_name_of(&mut remote, &player).await;
            let old_name = entity_name(&cfg.name, EntityKind::MediaPlayer);
            assert_eq!(Some(old_name), player_name, "no media player definition");
            assert_eq!(1, actors.borrow().len());
            assert_eq!(
                vec!["UpdateConfig(Bedroom)"],
                actors.borrow_mut()[0].messages()
            );
            let change = Change::MediaPlayer(PlayerChange {
                update: Some(ucr_integration::entity::MediaPlayerUpdate::new().title("Song")),
                ..PlayerChange::default()
            });
            actors.borrow()[0]
                .sink
                .send_event(DeviceEvent::Change(change));
            let event = remote.expect_event("entity_change").await.expect("event");
            assert_eq!(player, event["msg_data"]["entity_id"]);
            assert_eq!("Song", event["msg_data"]["attributes"]["media_title"]);
            running.stop([remote]).await;
        })
        .await;
    }

    /// The English name and the features of the entity `id`.
    async fn name_and_features(remote: &mut TestRemote, id: &str) -> (Value, Value) {
        let data = request(remote, "get_available_entities", None).await;
        let entities = data["available_entities"].as_array().expect("list");
        let entity = entities
            .iter()
            .find(|e| e["entity_id"] == id)
            .expect("the entity");
        (entity["name"]["en"].clone(), entity["features"].clone())
    }

    /// The remote entity and the media player have the press-and-hold feature only with the
    /// switch on, the media player as its last feature. A new name of the device keeps it. The
    /// manager does not redefine the media player: its actor does.
    #[tokio::test]
    async fn a_new_name_keeps_the_press_and_hold_feature() {
        local(async {
            let tap = json!(["send_cmd", "on_off", "toggle"]);
            let held = json!(["send_cmd", "on_off", "toggle", "press_and_hold"]);
            for (name, press_and_hold, features) in
                [("hold-on", true, held), ("hold-off", false, tap)]
            {
                let (_actors, start) = fake_actors();
                let cfg = device();
                let network = Ratv {
                    client_name: "test".into(),
                };
                let name = format!("manager-{name}");
                let running = Box::pin(Running::start_hooked(
                    &name,
                    &[&cfg],
                    &[],
                    start,
                    network,
                    press_and_hold,
                    Extra::default(),
                    async |_| {},
                ))
                .await;
                let mut remote = running.driver.remote().await;
                let id = EntityKind::Remote.entity_id(&cfg.key);
                let first = name_and_features(&mut remote, &id).await;
                assert_eq!(features, first.1, "{name}");
                let player = EntityKind::MediaPlayer.entity_id(&cfg.key);
                let player_first = name_and_features(&mut remote, &player).await;
                let last = player_first.1.as_array().and_then(|f| f.last());
                let last_is_hold = last == Some(&json!("press_and_hold"));
                assert_eq!(press_and_hold, last_is_hold, "{name}: {last:?}");

                let renamed = DeviceConfig {
                    name: "Bedroom".into(),
                    ..cfg.clone()
                };
                let new_name = json!(entity_name(&renamed.name, EntityKind::Remote));
                assert_ne!(new_name, first.0, "{name}");
                running
                    .devices
                    .replace(vec![renamed])
                    .await
                    .expect("restored");
                let (_, after) = until_async(
                    "the new name",
                    async || name_and_features(&mut remote, &id).await,
                    |(now, _)| *now == new_name,
                )
                .await;
                assert_eq!(features, after, "{name}");
                let player_after = name_and_features(&mut remote, &player).await;
                assert_eq!(player_first, player_after, "{name}");
                running.stop([remote]).await;
            }
        })
        .await;
    }

    /// A device with a pairing error is shown as unavailable. A device that gets another
    /// pairing id keeps its actor: the actor gets the new configuration, and the commands go
    /// to it.
    #[tokio::test]
    async fn another_pairing_id_keeps_the_actor() {
        local(async {
            let (actors, start) = fake_actors();
            let cfg = device();
            let running = Running::start("pairing-id", &[&cfg], &[], start).await;
            let mut remote = running.driver.remote().await;
            let player = EntityKind::MediaPlayer.entity_id(&cfg.key);
            subscribe(&mut remote, &[&player]).await;
            until("the connect", || {
                actors.borrow_mut()[0].messages() == ["Connect"]
            })
            .await;
            let status = DeviceEvent::Status {
                status: DeviceStatus::AuthError,
                wanted: true,
                rejected: true,
            };
            actors.borrow()[0].sink.send_event(status);
            until_async(
                "the unavailable state",
                async || state(&mut remote, &player).await,
                |s| *s == "UNAVAILABLE",
            )
            .await;

            running
                .devices
                .replace(vec![repaired()])
                .await
                .expect("restored");
            let (_, mut rx) = mpsc::unbounded_channel();
            std::mem::swap(&mut rx, &mut actors.borrow_mut()[0].rx);
            let msg = tokio::time::timeout(WAIT_LIMIT, rx.recv()).await;
            let Ok(Some(DeviceMsg::UpdateConfig(new))) = msg else {
                panic!("the new configuration reaches the actor");
            };
            assert_eq!(repaired(), new);
            assert_eq!(Some(repaired()), running.device(&cfg.key).await);
            let data = json!({ "entity_id": player, "cmd_id": "play_pause" });
            let (answer, ()) = tokio::join!(remote.request("entity_command", Some(data)), async {
                let msg = tokio::time::timeout(WAIT_LIMIT, rx.recv());
                let Ok(Some(DeviceMsg::Command(_, reply))) = msg.await else {
                    panic!("the command reaches the actor");
                };
                let _ = reply.send(Ok(()));
            });
            assert_eq!(200, answer.expect("an answer")["code"]);
            assert_eq!(1, actors.borrow().len());
            running.stop([remote]).await;
        })
        .await;
    }

    /// A pairing error shows the device as unauthorized in the library: the answer to a refused
    /// command names `DEVICE_UNAUTHORIZED` as its reason.
    #[tokio::test]
    async fn a_pairing_error_answers_device_unauthorized() {
        local(async {
            let (actors, start) = fake_actors();
            let cfg = device();
            let running = Running::start("unauthorized", &[&cfg], &[], start).await;
            let mut remote = running.driver.remote().await;
            let player = EntityKind::MediaPlayer.entity_id(&cfg.key);
            subscribe(&mut remote, &[&player]).await;
            until("the connect", || {
                actors.borrow_mut()[0].messages() == ["Connect"]
            })
            .await;
            actors.borrow()[0].status(DeviceStatus::AuthError, true);
            until_async(
                "the unavailable state",
                async || state(&mut remote, &player).await,
                |s| *s == "UNAVAILABLE",
            )
            .await;
            let mut rx = take_rx(&actors, 0);
            let text = "Pairing is not valid, pair the Apple TV again";
            let data = json!({ "entity_id": player, "cmd_id": "play_pause" });
            let (answer, ()) = tokio::join!(remote.request("entity_command", Some(data)), async {
                let msg = tokio::time::timeout(WAIT_LIMIT, rx.recv());
                let Ok(Some(DeviceMsg::Command(_, reply))) = msg.await else {
                    panic!("the command reaches the actor");
                };
                let error = crate::errors::ServiceError::ServiceUnavailable(text.into());
                let _ = reply.send(Err(error));
            });
            let answer = answer.expect("an answer");
            assert_eq!(503, answer["code"], "{answer}");
            assert_eq!(
                "DEVICE_UNAUTHORIZED", answer["msg_data"]["code"],
                "{answer}"
            );
            let message = answer["msg_data"]["message"].as_str().unwrap_or_default();
            assert!(message.ends_with(text), "{answer}");
            running.stop([remote]).await;
        })
        .await;
    }

    /// A removed device leaves the library, and its actor deletes the cache file after a save
    /// that it had queued.
    #[tokio::test]
    async fn removed_device_has_no_cache_after_a_late_save() {
        local(async {
            let (_, start) = real_actors();
            let cfg = device();
            let running = Running::start("remove", &[&cfg], &[], start).await;
            let actor = running.reader.actor(&cfg.key).await.expect("the device");
            actor.do_send(save_cache_now());
            running.devices.remove(&cfg.key).await.expect("removed");
            let cache = running.dir.join(format!("cache_{}.json", cfg.key));
            until_with(
                "the stop of the actor",
                || !actor.connected(),
                || format!("cache file there: {}", cache.exists()),
            )
            .await;
            running.files.flush().await;
            assert!(!cache.exists());
            let mut client = running.driver.remote().await;
            until_async(
                "the removal",
                async || available(&mut client).await.len(),
                |n| *n == 0,
            )
            .await;
            running.stop([client]).await;
        })
        .await;
    }

    /// A removed device leaves the library before its actor gets `Stop`: a command handler
    /// rarely meets a stopped actor.
    #[tokio::test]
    async fn a_removed_device_leaves_the_library_before_its_actor_stops() {
        local(async {
            // At `Stop`: whether the device was removed from the library.
            let removed: Rc<Cell<Option<bool>>> = Rc::default();
            let wanted: Rc<RefCell<Option<Wanted>>> = Rc::default();
            let (seen, slot) = (removed.clone(), wanted.clone());
            let start: MakeActor = Box::new(move |start: ActorStart, mut rx| {
                let (seen, slot) = (seen.clone(), slot.clone());
                Box::pin(async move {
                    // The link runs while the actor has the sender of the events.
                    let _sink = start.sink;
                    while let Some(msg) = rx.recv().await {
                        if matches!(msg, DeviceMsg::Stop { .. }) {
                            // No Remote uses the device, so the wait ends at once only with
                            // the error of a removed device.
                            let gone = slot.borrow_mut().as_mut().map(|wanted| {
                                matches!(wanted.wait_for(true).now_or_never(), Some(Err(_)))
                            });
                            seen.set(gone);
                            break;
                        }
                    }
                })
            });
            let cfg = device();
            let running = Running::start("remove-order", &[&cfg], &[], start).await;
            let key = cfg.key.clone();
            let read = running
                .reader
                .read(move |m| m.devices.get(key.as_str()).map(|d| d.handle.wanted()));
            *wanted.borrow_mut() = read.await.flatten();
            let pending = wanted
                .borrow_mut()
                .as_mut()
                .map(|wanted| wanted.wait_for(true).now_or_never().is_none());
            assert_eq!(Some(true), pending, "the device is there and not wanted");

            running.devices.remove(&cfg.key).await.expect("removed");
            until("the stop of the actor", || removed.get().is_some()).await;
            assert_eq!(Some(true), removed.get());
            running.stop([]).await;
        })
        .await;
    }

    /// A removed device has no images in the artwork store. The images of another device stay.
    #[tokio::test]
    async fn removed_device_has_no_artwork() {
        local(async {
            let (_actors, start) = fake_actors();
            let (a, b) = (device(), other());
            let running = Running::start("remove-artwork", &[&a, &b], &[], start).await;
            let store = running.driver.handle().artwork();
            let of = |cfg: &DeviceConfig| store.scoped(cfg.key.as_str());
            for cfg in [&a, &b] {
                let source = ArtworkSource::from(PNG).with_key("art");
                of(cfg).load(source).await.expect("an image");
            }
            assert!(of(&a).cached("art").await.is_some());
            running.devices.remove(&a.key).await.expect("removed");
            until_async(
                "the removal of the images",
                async || of(&a).cached("art").await.is_none(),
                |gone| *gone,
            )
            .await;
            assert!(of(&b).cached("art").await.is_some());
            running.stop([]).await;
        })
        .await;
    }

    /// A configuration that the actor found before it handled the last `UpdateConfig`, or that
    /// the actor of a removed device with the same key found, is dropped. A new name changes
    /// the entity names, except the one of the media player: its actor names it. The found values
    /// are stored, and their own change of the store changes nothing.
    #[tokio::test]
    async fn config_of_an_old_version_is_dropped() {
        local(async {
            let (actors, start) = fake_actors();
            let cfg = device();
            let running = Running::start("config-version", &[&cfg], &[], start).await;
            let key = actors.borrow()[0].key.clone();
            let mut paired = cfg.clone();
            paired.name = "Kitchen".into();
            running
                .devices
                .add_or_update(paired.clone())
                .await
                .expect("paired");
            until("the new configuration", || {
                actors.borrow_mut()[0].messages() == ["UpdateConfig(Kitchen)"]
            })
            .await;
            let mut remote = running.driver.remote().await;
            let remote_id = EntityKind::Remote.entity_id(&cfg.key);
            until_async(
                "the new name",
                async || entity_name_of(&mut remote, &remote_id).await,
                |name| name.as_ref() == Some(&entity_name("Kitchen", EntityKind::Remote)),
            )
            .await;

            let found = |name: &str, ids: &[&str]| {
                let mut found = paired.clone();
                found.name = name.into();
                found.known_ids = ids.iter().map(|&id| id.to_owned()).collect();
                found
            };
            let send = |key: &Arc<str>, cfg, version| {
                let changed = ConfigChanged {
                    key: key.clone(),
                    cfg,
                    version,
                };
                actors.borrow()[0].sink.send_config(changed);
            };
            // The values of the actor are taken.
            send(&key, found("Kitchen", &["marker"]), 1);
            let stored = || running.devices.get(&cfg.key).expect("stored");
            until("the stored ids", || stored().known_ids == ["marker"]).await;
            // Before the actor handled `UpdateConfig`, and from another actor.
            send(&key, found("Old", &["stale"]), 0);
            send(&cfg.key.as_str().into(), found("Other", &["stale"]), 1);
            let memory = running.device(&cfg.key).await.expect("device");
            assert_eq!(["marker"], memory.known_ids.as_slice());
            assert_eq!("Kitchen", memory.name);

            send(&key, found("New", &["marker"]), 1);
            until("the stored name", || stored().name == "New").await;
            let entities = available(&mut remote).await;
            assert_eq!(EntityKind::all().count(), entities.len());
            for kind in EntityKind::all() {
                let id = kind.entity_id(&cfg.key);
                let name = entities.iter().find(|(e, _)| *e == id).map(|(_, n)| n);
                // The fake actor sends no media player definition.
                let device = if kind == EntityKind::MediaPlayer {
                    cfg.name.as_str()
                } else {
                    "New"
                };
                assert_eq!(Some(&entity_name(device, kind)), name, "{id}");
            }

            // Only a new address.
            let address = Some("192.0.2.7".parse().expect("ip"));
            let moved = DeviceConfig {
                address,
                ..found("New", &["marker"])
            };
            send(&key, moved, 1);
            until("the stored address", || stored().address == address).await;
            // The own writes of the found values are no new configuration for the actor.
            let memory = running.device(&cfg.key).await.expect("device");
            assert_eq!(stored(), memory);
            assert_eq!(Vec::<String>::new(), actors.borrow_mut()[0].messages());
            running.stop([remote]).await;
        })
        .await;
    }

    /// The features without volume control.
    const NO_VOLUME: MediaFeatures = MediaFeatures {
        slider: false,
        keys: false,
        mute: false,
        ..MediaFeatures::ALL
    };

    /// The English name and the features of the media player of the device `name` with
    /// `features`, as the Remote gets them.
    fn player_definition(name: &str, features: MediaFeatures) -> (Value, Value) {
        let cfg = DeviceConfig {
            name: name.into(),
            ..device()
        };
        let definition = media_player::entity(&cfg, false, features).definition();
        (
            definition["name"]["en"].clone(),
            definition["features"].clone(),
        )
    }

    /// Two requests in a row: the Remote has answered the question of the driver for its entity
    /// types before the second one, so it gets each `entity_available` from then on.
    async fn hear_definitions(remote: &mut TestRemote) {
        for _ in 0..2 {
            available(remote).await;
        }
    }

    /// The English names and features of each `entity_available` of the entity `id` that the
    /// Remote got so far, in order. The answer to a new request marks the end: the Remote reads
    /// the messages in order.
    async fn definitions_of(remote: &mut TestRemote, id: &str) -> Vec<(Value, Value)> {
        let end = remote
            .send_request("get_available_entities", None)
            .await
            .expect("send");
        let mut definitions = Vec::new();
        loop {
            let message = remote
                .expect("a definition or the answer", |m| {
                    (m["msg"] == "entity_available" && m["msg_data"]["entity_id"] == id)
                        || (m["kind"] == "resp" && m["req_id"] == end)
                })
                .await
                .expect("a message");
            if message["kind"] == "resp" {
                return definitions;
            }
            let data = &message["msg_data"];
            definitions.push((data["name"]["en"].clone(), data["features"].clone()));
        }
    }

    /// A rename keeps the features of the media player. A setup rename: the actor sends the
    /// definition with the new name and its features. A found name with fake actors: the manager
    /// renames the other entities and sends no media player definition.
    #[tokio::test]
    async fn a_rename_keeps_the_features() {
        local(async {
            let (_made, start) = real_actors();
            let cfg = device();
            let running = Running::start("rename-features", &[&cfg], &[], start).await;
            let mut remote = running.driver.remote().await;
            hear_definitions(&mut remote).await;
            let player = EntityKind::MediaPlayer.entity_id(&cfg.key);
            let actor = running.reader.actor(&cfg.key).await.expect("the device");
            actor
                .send(volume_control_msg(false))
                .await
                .expect("handled");
            let renamed = DeviceConfig {
                name: "Bedroom".into(),
                ..cfg.clone()
            };
            running
                .devices
                .replace(vec![renamed])
                .await
                .expect("restored");
            let after = player_definition("Bedroom", NO_VOLUME);
            until_async(
                "the new name",
                async || name_and_features(&mut remote, &player).await,
                |now| *now == after,
            )
            .await;
            assert_eq!(
                vec![player_definition(&cfg.name, NO_VOLUME), after],
                definitions_of(&mut remote, &player).await
            );
            running.stop([remote]).await;

            let (actors, start) = fake_actors();
            let running = Running::start("found-name-features", &[&cfg], &[], start).await;
            let mut remote = running.driver.remote().await;
            hear_definitions(&mut remote).await;
            let found = DeviceConfig {
                name: "Kitchen".into(),
                ..cfg.clone()
            };
            let changed = ConfigChanged {
                key: actors.borrow()[0].key.clone(),
                cfg: found,
                version: 0,
            };
            actors.borrow()[0].sink.send_config(changed);
            let remote_id = EntityKind::Remote.entity_id(&cfg.key);
            let remote_name = entity_name("Kitchen", EntityKind::Remote);
            until_async(
                "the found name",
                async || entity_name_of(&mut remote, &remote_id).await,
                |name| name.as_ref() == Some(&remote_name),
            )
            .await;
            assert_eq!(
                Vec::<(Value, Value)>::new(),
                definitions_of(&mut remote, &player).await
            );
            running.stop([remote]).await;
        })
        .await;
    }

    /// A setup of a device that has no actor starts a new actor with the new name. Its start
    /// definition gives the media player the new name, with the features of the cell. The
    /// restarts before keep the features.
    #[tokio::test]
    async fn a_setup_of_a_device_without_an_actor_gets_the_new_name() {
        local(async {
            let (made, start) = real_actors();
            let cfg = device();
            let running = Running::start("setup-no-actor", &[&cfg], &[], start).await;
            let mut remote = running.driver.remote().await;
            hear_definitions(&mut remote).await;
            let player = EntityKind::MediaPlayer.entity_id(&cfg.key);
            let shared = running.reader.actor(&cfg.key).await.expect("the device");
            shared
                .send(volume_control_msg(false))
                .await
                .expect("handled");
            for _ in 0..=RESTARTS {
                let answer = shared.send(panic_msg()).await;
                assert!(answer.is_err(), "the actor panicked");
                // The manager handles the panic before this read.
                running.reader.devices().await;
            }
            assert_eq!(RESTARTS + 1, made.get(), "no actor after the limit");
            let renamed = DeviceConfig {
                name: "Kitchen".into(),
                ..cfg.clone()
            };
            running
                .devices
                .add_or_update(renamed)
                .await
                .expect("stored");
            let after = player_definition("Kitchen", NO_VOLUME);
            until_async(
                "the new name",
                async || name_and_features(&mut remote, &player).await,
                |now| *now == after,
            )
            .await;
            assert_eq!(RESTARTS + 2, made.get(), "the new actor");
            assert_eq!(
                vec![player_definition(&cfg.name, NO_VOLUME), after],
                definitions_of(&mut remote, &player).await
            );
            running.stop([remote]).await;
        })
        .await;
    }

    /// A restart after a panic keeps the features: the new actor reads them from the cell, and
    /// its start definition is the one that the entity has, so the Remote gets none. A feature
    /// change of the new actor comes after its start and marks the end of the check.
    #[tokio::test]
    async fn a_restart_after_a_panic_keeps_the_features() {
        local(async {
            let (made, start) = real_actors();
            let cfg = device();
            let running = Running::start("restart-features", &[&cfg], &[], start).await;
            let mut remote = running.driver.remote().await;
            hear_definitions(&mut remote).await;
            let player = EntityKind::MediaPlayer.entity_id(&cfg.key);
            let shared = running.reader.actor(&cfg.key).await.expect("the device");
            shared
                .send(volume_control_msg(false))
                .await
                .expect("handled");
            let set = player_definition(&cfg.name, NO_VOLUME);
            until_async(
                "the set features",
                async || name_and_features(&mut remote, &player).await,
                |now| *now == set,
            )
            .await;
            shared.do_send(panic_msg());
            until("the new actor", || made.get() == 2).await;
            shared
                .send(volume_control_msg(true))
                .await
                .expect("handled");
            let cec = MediaFeatures {
                slider: false,
                mute: false,
                ..MediaFeatures::ALL
            };
            let last = player_definition(&cfg.name, cec);
            until_async(
                "the features of the new actor",
                async || name_and_features(&mut remote, &player).await,
                |now| *now == last,
            )
            .await;
            assert_eq!(vec![set, last], definitions_of(&mut remote, &player).await);
            running.stop([remote]).await;
        })
        .await;
    }

    /// The file of a stored developer token, for [`Running::start`].
    const TOKEN_FILE: (&str, &str) = ("apple_music.json", r#"{"developer_token":"dev-token"}"#);

    /// With a stored developer token, the media player has the search features from the start.
    /// A removed token and a new token change them at once, also without a connection, and keep the
    /// entity.
    #[tokio::test]
    async fn the_search_features_follow_the_developer_token() {
        local(async {
            let (made, start) = real_actors();
            let cfg = device();
            let running = Running::start("search-token", &[&cfg], &[TOKEN_FILE], start).await;
            let mut remote = running.driver.remote().await;
            hear_definitions(&mut remote).await;
            let player = EntityKind::MediaPlayer.entity_id(&cfg.key);
            let search = player_definition(&cfg.name, MediaFeatures::ALL.with_search(true));
            assert_eq!(search, name_and_features(&mut remote, &player).await);
            running.developer_token.send_replace(None);
            let none = player_definition(&cfg.name, MediaFeatures::ALL);
            until_async(
                "the features without search",
                async || name_and_features(&mut remote, &player).await,
                |now| *now == none,
            )
            .await;
            let token = DeveloperToken::parse("new-token").expect("token");
            running.developer_token.send_replace(Some(token));
            until_async(
                "the search features",
                async || name_and_features(&mut remote, &player).await,
                |now| *now == search,
            )
            .await;
            assert_eq!(
                vec![none, search],
                definitions_of(&mut remote, &player).await
            );
            assert_eq!(1, made.get(), "the same actor");
            running.stop([remote]).await;
        })
        .await;
    }

    /// Without a developer token, the media player has no search features. It has the media
    /// classes of a search from the start: a later token adds only the features.
    #[tokio::test]
    async fn no_developer_token_gives_no_search_features() {
        local(async {
            let (actors, start) = fake_actors();
            let cfg = device();
            let running = Running::start("no-search-token", &[&cfg], &[], start).await;
            assert_eq!(MediaFeatures::ALL, actors.borrow()[0].features.get());
            let mut remote = running.driver.remote().await;
            let player = EntityKind::MediaPlayer.entity_id(&cfg.key);
            assert_eq!(
                player_definition(&cfg.name, MediaFeatures::ALL),
                name_and_features(&mut remote, &player).await
            );
            subscribe(&mut remote, &[&player]).await;
            let states = request(&mut remote, "get_entity_states", None).await;
            let attributes = states
                .as_array()
                .expect("list")
                .iter()
                .find(|s| s["entity_id"] == player)
                .map(|s| s["attributes"].clone());
            assert_eq!(
                Some(json!(["album", "playlist", "artist", "track", "directory"])),
                attributes.map(|a| a["search_media_classes"].clone())
            );
            running.stop([remote]).await;
        })
        .await;
    }

    /// A restart after a panic and a rename keep the search features. The new actor sends the
    /// definition that the entity has, so the Remote gets only the one of the rename.
    #[tokio::test]
    async fn a_restart_and_a_rename_keep_the_search_features() {
        local(async {
            let (made, start) = real_actors();
            let cfg = device();
            let running = Running::start("search-restart", &[&cfg], &[TOKEN_FILE], start).await;
            let mut remote = running.driver.remote().await;
            hear_definitions(&mut remote).await;
            let player = EntityKind::MediaPlayer.entity_id(&cfg.key);
            let shared = running.reader.actor(&cfg.key).await.expect("the device");
            shared.do_send(panic_msg());
            until("the new actor", || made.get() == 2).await;
            let renamed = DeviceConfig {
                name: "Bedroom".into(),
                ..cfg.clone()
            };
            running
                .devices
                .replace(vec![renamed])
                .await
                .expect("restored");
            let after = player_definition("Bedroom", MediaFeatures::ALL.with_search(true));
            until_async(
                "the new name",
                async || name_and_features(&mut remote, &player).await,
                |now| *now == after,
            )
            .await;
            assert_eq!(vec![after], definitions_of(&mut remote, &player).await);
            running.stop([remote]).await;
        })
        .await;
    }

    /// Found values go into the stored device: the fields that this version does not know
    /// stay, also when the found configuration does not have them.
    #[tokio::test]
    async fn found_values_keep_unknown_fields() {
        local(async {
            let (actors, start) = fake_actors();
            let cfg = with_unknown(device());
            let running = Running::start("found-unknown", &[&cfg], &[], start).await;
            let found = DeviceConfig {
                name: "Kitchen".into(),
                known_ids: vec!["marker".into()],
                unknown: UnknownFields::default(),
                ..cfg.clone()
            };
            let changed = ConfigChanged {
                key: actors.borrow()[0].key.clone(),
                cfg: found,
                version: 0,
            };
            actors.borrow()[0].sink.send_config(changed);
            let stored = || running.devices.get(&cfg.key).expect("stored");
            until("the stored name", || stored().name == "Kitchen").await;
            assert_eq!(cfg.unknown, stored().unknown);
            running.stop([]).await;
        })
        .await;
    }

    /// Found values go into the stored device, and the AirPlay password stays, also when the
    /// found configuration has none.
    #[tokio::test]
    async fn found_values_keep_the_password() {
        local(async {
            let (actors, start) = fake_actors();
            let cfg = DeviceConfig {
                airplay_password: password("Blåbär & grädde 100% "),
                ..device()
            };
            let running = Running::start("found-password", &[&cfg], &[], start).await;
            let found = DeviceConfig {
                name: "Kitchen".into(),
                airplay_password: None,
                ..cfg.clone()
            };
            let changed = ConfigChanged {
                key: actors.borrow()[0].key.clone(),
                cfg: found,
                version: 0,
            };
            actors.borrow()[0].sink.send_config(changed);
            let stored = || running.devices.get(&cfg.key).expect("stored");
            until("the stored name", || stored().name == "Kitchen").await;
            assert_eq!(cfg.airplay_password, stored().airplay_password);
            running.stop([]).await;
        })
        .await;
    }

    /// Found values keep the Music User Token, also when the found configuration has none.
    #[tokio::test]
    async fn found_values_keep_the_user_token() {
        local(async {
            let (actors, start) = fake_actors();
            let cfg = DeviceConfig {
                apple_music_user_token: user_token("user-token"),
                ..device()
            };
            let running = Running::start("found-user-token", &[&cfg], &[], start).await;
            let found = DeviceConfig {
                name: "Kitchen".into(),
                address: Some("192.0.2.77".parse().expect("ip")),
                apple_music_user_token: None,
                ..cfg.clone()
            };
            let changed = ConfigChanged {
                key: actors.borrow()[0].key.clone(),
                cfg: found,
                version: 0,
            };
            actors.borrow()[0].sink.send_config(changed);
            let stored = || running.devices.get(&cfg.key).expect("stored");
            until("the stored name", || stored().name == "Kitchen").await;
            assert_eq!(cfg.apple_music_user_token, stored().apple_music_user_token);
            running.stop([]).await;
        })
        .await;
    }

    /// A found name that cannot be read again is not used.
    #[tokio::test]
    async fn found_values_that_fail_the_check_are_dropped() {
        local(async {
            let (actors, start) = fake_actors();
            let cfg = device();
            let running = Running::start("bad-found", &[&cfg], &[], start).await;
            let bad = DeviceConfig {
                name: "a\nb".into(),
                ..cfg.clone()
            };
            let changed = ConfigChanged {
                key: actors.borrow()[0].key.clone(),
                cfg: bad,
                version: 0,
            };
            actors.borrow()[0].sink.send_config(changed);
            assert_eq!(Some(cfg.clone()), running.device(&cfg.key).await);
            running.files.flush().await;
            assert_eq!(vec![cfg], running.devices.all());
            running.stop([]).await;
        })
        .await;
    }

    /// A command of the Remote for the media player of `cfg`, answered by the fake actor whose
    /// messages `rx` receives. Returns the code of the answer.
    async fn command_reaches(
        remote: &mut TestRemote,
        cfg: &DeviceConfig,
        rx: &mut mpsc::UnboundedReceiver<DeviceMsg>,
    ) -> Value {
        let player = EntityKind::MediaPlayer.entity_id(&cfg.key);
        let data = json!({ "entity_id": player, "cmd_id": "play_pause" });
        let (answer, ()) = tokio::join!(remote.request("entity_command", Some(data)), async {
            let msg = tokio::time::timeout(WAIT_LIMIT, rx.recv());
            let Ok(Some(DeviceMsg::Command(_, reply))) = msg.await else {
                panic!("the command reaches the actor");
            };
            let _ = reply.send(Ok(()));
        });
        answer.expect("an answer")["code"].clone()
    }

    /// The receiver of the messages of the fake actor `index`. Its queue in `actors` is empty
    /// after this.
    fn take_rx(actors: &Actors, index: usize) -> mpsc::UnboundedReceiver<DeviceMsg> {
        let (_, mut rx) = mpsc::unbounded_channel();
        std::mem::swap(&mut rx, &mut actors.borrow_mut()[index].rx);
        rx
    }

    /// A panic of the actor restarts the device: the old actor stops and keeps its cache file,
    /// a new actor starts with the cache and a new link connects it. The entities show the lost
    /// connection, and the commands of the Remote reach the new actor. Values that the old actor
    /// found are not used.
    #[tokio::test]
    async fn a_panic_of_the_actor_restarts_the_device() {
        local(async {
            let (actors, start) = fake_actors();
            let cfg = device();
            let cache = format!("cache_{}.json", cfg.key);
            let text = r#"{"apps":[{"bundle_id":"com.example.app","name":"Cached App"}],"airplay_devices":[]}"#;
            let running = Running::start("actor-panic", &[&cfg], &[(&cache, text)], start).await;
            let mut remote = running.driver.remote().await;
            let player = EntityKind::MediaPlayer.entity_id(&cfg.key);
            subscribe(&mut remote, &[&player]).await;
            until("the connect", || {
                actors.borrow_mut()[0].messages() == ["Connect"]
            })
            .await;
            actors.borrow()[0].status(DeviceStatus::Connected, false);
            let playing = PlayerChange {
                state: Some(ucr_integration::entity::MediaPlayerState::Playing),
                ..PlayerChange::default()
            };
            actors.borrow()[0]
                .sink
                .send_event(DeviceEvent::Change(Change::MediaPlayer(playing)));
            until_async(
                "the playing state",
                async || state(&mut remote, &player).await,
                |s| *s == "PLAYING",
            )
            .await;

            fake_panic(&actors, 0).await;
            until("the new actor", || actors.borrow().len() == 2).await;
            assert_eq!(vec!["Stop(false)"], actors.borrow_mut()[0].messages());
            assert_eq!("Cached App", actors.borrow()[1].cache["apps"][0]["name"]);
            assert!(!Arc::ptr_eq(&actors.borrow()[0].key, &actors.borrow()[1].key));
            until("the connect of the new actor", || {
                actors.borrow_mut()[1].messages() == ["Connect"]
            })
            .await;
            until_async(
                "the unavailable state",
                async || state(&mut remote, &player).await,
                |s| *s == "UNAVAILABLE",
            )
            .await;
            let mut rx = take_rx(&actors, 1);
            assert_eq!(200, command_reaches(&mut remote, &cfg, &mut rx).await);

            // The configuration of the old actor is dropped, the one of the new actor is taken.
            let found = |name: &str| DeviceConfig {
                name: name.into(),
                ..cfg.clone()
            };
            let send = |index: usize, name: &str| {
                let changed = ConfigChanged {
                    key: actors.borrow()[index].key.clone(),
                    cfg: found(name),
                    version: 0,
                };
                actors.borrow()[0].sink.send_config(changed);
            };
            send(1, "New");
            until("the stored name", || {
                running.devices.get(&cfg.key).expect("stored").name == "New"
            })
            .await;
            send(0, "Old");
            // The manager handles the configuration before this read.
            let memory = running.device(&cfg.key).await.expect("device");
            assert_eq!("New", memory.name);
            running.stop([remote]).await;
        })
        .await;
    }

    /// A panic of a real actor restarts the device. The address that the manager and the
    /// handlers hold sends to the new actor.
    #[tokio::test]
    async fn a_panic_of_a_real_actor_restarts_the_device() {
        local(async {
            let (made, start) = real_actors();
            let cfg = device();
            let running = Running::start("real-panic", &[&cfg], &[], start).await;
            let shared = running.reader.actor(&cfg.key).await.expect("the device");
            shared.do_send(panic_msg());
            until("the new actor", || made.get() == 2).await;
            shared
                .send(save_cache_now())
                .await
                .expect("the new actor answers");
            assert!(shared.connected());
            running.stop([]).await;
        })
        .await;
    }

    /// A panic removes the mark of rejected credentials. A rejected status of the new actor
    /// sets it again.
    #[tokio::test]
    async fn a_panic_removes_the_lost_pairing_mark() {
        local(async {
            let (actors, start) = fake_actors();
            let cfg = device();
            let running = Running::start("panic-lost", &[&cfg], &[], start).await;
            let mut remote = running.driver.remote().await;
            let player = EntityKind::MediaPlayer.entity_id(&cfg.key);
            subscribe(&mut remote, &[&player]).await;
            until("the connect", || {
                actors.borrow_mut()[0].messages() == ["Connect"]
            })
            .await;
            actors.borrow()[0].status(DeviceStatus::AuthError, true);
            until("the mark", || running.lost.contains(&cfg.key)).await;
            fake_panic(&actors, 0).await;
            until("the new actor", || actors.borrow().len() == 2).await;
            until("no mark", || !running.lost.contains(&cfg.key)).await;
            actors.borrow()[1].status(DeviceStatus::AuthError, true);
            until("the mark again", || running.lost.contains(&cfg.key)).await;
            running.stop([remote]).await;
        })
        .await;
    }

    /// A panic removes the mark of a needed AirPlay password and the mark for home-only access.
    /// A password event and an access event of the new actor set them again.
    #[tokio::test]
    async fn a_panic_clears_the_password_mark() {
        local(async {
            let (actors, start) = fake_actors();
            let cfg = device();
            let running = Running::start("panic-password", &[&cfg], &[], start).await;
            let needed = |index: usize| {
                let actors = actors.borrow();
                let sink = &actors[index].sink;
                sink.send_event(DeviceEvent::PasswordNeeded(true));
                sink.send_event(DeviceEvent::AccessDenied(true));
            };
            let marked =
                || running.passwords.contains(&cfg.key) && running.access.contains(&cfg.key);
            let no_mark =
                || !running.passwords.contains(&cfg.key) && !running.access.contains(&cfg.key);
            needed(0);
            until("the marks", marked).await;
            fake_panic(&actors, 0).await;
            until("the new actor", || actors.borrow().len() == 2).await;
            until("no mark", no_mark).await;
            needed(1);
            until("the marks again", marked).await;
            assert!(!running.lost.contains(&cfg.key), "its own set");
            running.stop([]).await;
        })
        .await;
    }

    /// A removed device loses its mark of a needed AirPlay password and its mark for home-only
    /// access. The marks of another device stay.
    #[tokio::test]
    async fn a_removed_device_loses_the_password_mark() {
        local(async {
            let (actors, start) = fake_actors();
            let (a, b) = (device(), other());
            let running = Running::start("remove-password", &[&a, &b], &[], start).await;
            for actor in actors.borrow().iter() {
                actor.sink.send_event(DeviceEvent::PasswordNeeded(true));
                actor.sink.send_event(DeviceEvent::AccessDenied(true));
            }
            let marked =
                |key: &str| running.passwords.contains(key) && running.access.contains(key);
            until("the marks", || marked(&a.key) && marked(&b.key)).await;
            running.devices.remove(&a.key).await.expect("removed");
            until("no mark", || {
                !running.passwords.contains(&a.key) && !running.access.contains(&a.key)
            })
            .await;
            assert!(marked(&b.key));
            running.stop([]).await;
        })
        .await;
    }

    /// A password request of the setup sends `PasswordStored` to the actor of the device, and
    /// no configuration. A key that is not configured and a device without an actor get
    /// nothing.
    #[tokio::test]
    async fn a_password_request_reaches_the_actor() {
        local(async {
            let (actors, start) = fake_actors();
            let cfg = device();
            let running = Running::start("password-request", &[&cfg], &[], start).await;
            running.host.password_stored("unknown");
            running.host.password_stored(&cfg.key);
            // The manager handles the requests before this read.
            assert_eq!(vec![cfg.clone()], running.reader.devices().await);
            assert_eq!(vec!["PasswordStored"], actors.borrow_mut()[0].messages());

            // The device has no actor after too many panics.
            past_the_limit(&actors, &running, 0).await;
            let before = actors.borrow().len();
            running.host.password_stored(&cfg.key);
            assert_eq!(vec![cfg.clone()], running.reader.devices().await);
            assert_eq!(before, actors.borrow().len(), "no start");
            // The start of the device gives its new actor no message of the request.
            running.host.start_again(&cfg.key);
            until("the started device", || actors.borrow().len() == before + 1).await;
            assert_eq!(Vec::<String>::new(), actors.borrow_mut()[before].messages());
            running.stop([]).await;
        })
        .await;
    }

    /// Without a Remote that wants the device, a restart starts no connect. Messages that are
    /// sent while the restart runs wait for the new actor.
    #[tokio::test]
    async fn messages_during_a_restart_reach_the_new_actor() {
        local(async {
            let (actors, start) = fake_actors();
            let cfg = device();
            let running = Running::start("restart-queue", &[&cfg], &[], start).await;
            let addr = running.reader.actor(&cfg.key).await.expect("the device");
            fake_panic(&actors, 0).await;
            // Each message goes to the old actor before the restart points the address to the
            // new one, and to the new one after that.
            // The loop runs while the manager waits in `load_cache` for the flush of the file
            // writer: `RunUntil` polls this future before the tasks of the `LocalSet`.
            let mut sent = 0;
            let markers = async {
                while actors.borrow().len() == 1 {
                    sent += 1;
                    let marker = DeviceConfig {
                        name: format!("m{sent}"),
                        ..cfg.clone()
                    };
                    addr.do_send(DeviceMsg::UpdateConfig(marker));
                    tokio::task::yield_now().await;
                }
            };
            tokio::time::timeout(WAIT_LIMIT, markers)
                .await
                .expect("the new actor in time");
            let old = actors.borrow_mut()[0].messages();
            let new = actors.borrow_mut()[1].messages();
            assert!(old.contains(&"Stop(false)".to_owned()), "{old:?}");
            assert!(
                !new.is_empty(),
                "sent while the new actor was not made: {new:?}"
            );
            assert!(
                new.iter().all(|m| m.starts_with("UpdateConfig(m")),
                "no connect: {new:?}"
            );
            assert_eq!(sent, old.len() - 1 + new.len(), "{old:?} {new:?}");
            running.stop([]).await;
        })
        .await;
    }

    /// A restart of a device that no Remote uses shows its connection as `Disconnected`, not
    /// `Unreachable`: the media player keeps its state, and the new actor gets no `Connect`.
    /// The fake actors send no state at their start.
    #[tokio::test]
    async fn a_restart_of_an_unused_device_shows_it_disconnected() {
        local(async {
            let (actors, start) = fake_actors();
            let cfg = device();
            let running = Running::start("unused-restart", &[&cfg], &[], start).await;
            let mut remote = running.driver.remote().await;
            let player = EntityKind::MediaPlayer.entity_id(&cfg.key);
            // The library sends the states of subscribed entities only.
            subscribe(&mut remote, &[&player]).await;
            until("the connect", || {
                actors.borrow_mut()[0].messages() == ["Connect"]
            })
            .await;
            actors.borrow()[0].status(DeviceStatus::Connected, false);
            let playing = PlayerChange {
                state: Some(ucr_integration::entity::MediaPlayerState::Playing),
                ..PlayerChange::default()
            };
            actors.borrow()[0]
                .sink
                .send_event(DeviceEvent::Change(Change::MediaPlayer(playing)));
            until_async(
                "the playing state",
                async || state(&mut remote, &player).await,
                |s| *s == "PLAYING",
            )
            .await;
            // The Remote asks the driver to disconnect, so no Remote uses the device.
            remote
                .send_event("disconnect", None)
                .await
                .expect("send the event");
            until("the disconnect", || {
                actors.borrow_mut()[0].messages() == ["Disconnect"]
            })
            .await;

            fake_panic(&actors, 0).await;
            // The manager handles the panic before this read.
            running.reader.devices().await;
            assert_eq!(2, actors.borrow().len(), "a restart");
            assert_eq!(vec!["Stop(false)"], actors.borrow_mut()[0].messages());
            // The answer comes after the new link started: it would have sent `Connect`.
            assert_eq!("PLAYING", state(&mut remote, &player).await);
            assert_eq!(Vec::<String>::new(), actors.borrow_mut()[1].messages());
            running.stop([remote]).await;
        })
        .await;
    }

    /// A panic of the actor is handled before the values that the same actor found: they are
    /// neither stored nor kept in memory.
    #[tokio::test]
    async fn a_panic_comes_before_the_found_values_of_the_actor() {
        local(async {
            let (actors, start) = fake_actors();
            let cfg = device();
            let running = Running::start("panic-first", &[&cfg], &[], start).await;
            let key = actors.borrow()[0].key.clone();
            let changed = ConfigChanged {
                key: key.clone(),
                cfg: DeviceConfig {
                    name: "Found".into(),
                    ..cfg.clone()
                },
                version: 0,
            };
            let panicked = Panicked {
                key,
                part: Part::Actor,
            };
            // Both messages are queued while the manager runs this read, so its next select
            // sees both at once.
            running
                .reader
                .read(move |manager| {
                    manager.configs.send(changed).expect("the manager runs");
                    manager.panics.send(panicked).expect("the manager runs");
                })
                .await
                .expect("the manager runs");
            // The manager handles both before this read.
            assert_eq!(vec![cfg.clone()], running.reader.devices().await);
            assert_eq!(2, actors.borrow().len(), "a restart");
            running.files.flush().await;
            assert_eq!(vec![cfg], running.devices.all());
            running.stop([]).await;
        })
        .await;
    }

    /// A panic of the link also restarts the device, and a later panic of the old actor is
    /// ignored. After [`RESTARTS`] restarts in [`RESTART_WINDOW`], the next panic leaves the
    /// device unreachable: no new actor, a command fails, and a panic of the stopped actor is
    /// ignored. A setup that changes the device starts it again, with new restarts.
    #[tokio::test]
    async fn the_fourth_panic_in_the_window_leaves_the_device_unreachable() {
        local(async {
            let (actors, start) = fake_actors();
            let cfg = device();
            let cache = format!("cache_{}.json", cfg.key);
            let text = r#"{"apps":[],"airplay_devices":[]}"#;
            let running = Running::start("panic-limit", &[&cfg], &[(&cache, text)], start).await;
            let mut remote = running.driver.remote().await;
            let player = EntityKind::MediaPlayer.entity_id(&cfg.key);
            subscribe(&mut remote, &[&player]).await;
            for index in 0..RESTARTS {
                until("the connect", || {
                    actors.borrow_mut()[index].messages() == ["Connect"]
                })
                .await;
                if index == 1 {
                    actors.borrow()[index].sink.send_event(DeviceEvent::Panic);
                } else {
                    fake_panic(&actors, index).await;
                }
                until("the new actor", || actors.borrow().len() == index + 2).await;
                assert_eq!(vec!["Stop(false)"], actors.borrow_mut()[index].messages());
            }
            let last = RESTARTS;
            until("the connect", || {
                actors.borrow_mut()[last].messages() == ["Connect"]
            })
            .await;
            // A late panic of the old actor after the restart for its link is ignored.
            fake_panic(&actors, 1).await;
            // The manager handles the panic before this read.
            running.reader.devices().await;
            assert_eq!(RESTARTS + 1, actors.borrow().len(), "no restart");
            assert_eq!(Vec::<String>::new(), actors.borrow_mut()[last].messages());

            // The last actor connects and plays: the panic after the limit makes the entities
            // unavailable.
            actors.borrow()[last].status(DeviceStatus::Connected, false);
            let playing = PlayerChange {
                state: Some(ucr_integration::entity::MediaPlayerState::Playing),
                ..PlayerChange::default()
            };
            actors.borrow()[last]
                .sink
                .send_event(DeviceEvent::Change(Change::MediaPlayer(playing)));
            until_async(
                "the playing state",
                async || state(&mut remote, &player).await,
                |s| *s == "PLAYING",
            )
            .await;
            actors.borrow()[last].sink.send_event(DeviceEvent::Panic);
            until("the stop of the last actor", || {
                actors.borrow_mut()[last].messages() == ["Stop(false)"]
            })
            .await;
            assert_eq!(RESTARTS + 1, actors.borrow().len(), "no restart");
            // A panic of the actor at its stop is ignored: no second stop.
            fake_panic(&actors, last).await;
            running.reader.devices().await;
            assert_eq!(Vec::<String>::new(), actors.borrow_mut()[last].messages());
            until_async(
                "the unavailable state",
                async || state(&mut remote, &player).await,
                |s| *s == "UNAVAILABLE",
            )
            .await;
            // The cache file is deleted.
            running.files.flush().await;
            assert!(!running.dir.join(&cache).exists());
            // A real actor has ended after the stop.
            actors.borrow_mut()[last].rx.close();
            let data = json!({ "entity_id": player, "cmd_id": "play_pause" });
            let answer = remote.request("entity_command", Some(data)).await;
            let answer = answer.expect("an answer");
            assert_eq!(503, answer["code"], "{answer}");
            assert!(answer.to_string().contains(DEVICE_STOPPED), "{answer}");

            let renamed = DeviceConfig {
                name: "Kitchen".into(),
                ..cfg.clone()
            };
            running
                .devices
                .add_or_update(renamed)
                .await
                .expect("stored");
            until("the started device", || {
                actors.borrow().len() == RESTARTS + 2
            })
            .await;
            until("the connect of the started device", || {
                actors.borrow_mut()[RESTARTS + 1].messages() == ["Connect"]
            })
            .await;
            let mut rx = take_rx(&actors, RESTARTS + 1);
            assert_eq!(200, command_reaches(&mut remote, &cfg, &mut rx).await);
            // The restarts start again.
            fake_panic(&actors, RESTARTS + 1).await;
            until("a restart", || actors.borrow().len() == RESTARTS + 3).await;
            running.stop([remote]).await;
        })
        .await;
    }

    /// A given-up device shows as unreachable in the library: the answer to a command names
    /// `DEVICE_UNREACHABLE` as its reason.
    #[tokio::test]
    async fn a_given_up_device_answers_device_unreachable() {
        local(async {
            let (actors, start) = fake_actors();
            let cfg = device();
            let running = Running::start("given-up", &[&cfg], &[], start).await;
            let mut remote = running.driver.remote().await;
            past_the_limit(&actors, &running, 0).await;
            // A real actor has ended after the stop.
            actors.borrow_mut()[RESTARTS].rx.close();
            let player = EntityKind::MediaPlayer.entity_id(&cfg.key);
            let data = json!({ "entity_id": player, "cmd_id": "play_pause" });
            let answer = remote.request("entity_command", Some(data)).await;
            let answer = answer.expect("an answer");
            assert_eq!(503, answer["code"], "{answer}");
            assert_eq!("DEVICE_UNREACHABLE", answer["msg_data"]["code"], "{answer}");
            let message = answer["msg_data"]["message"].as_str().unwrap_or_default();
            assert!(message.ends_with(DEVICE_STOPPED), "{answer}");
            running.stop([remote]).await;
        })
        .await;
    }

    /// Makes the fake actors from `first` on panic until the device is past the restart limit:
    /// it has no actor.
    #[allow(clippy::future_not_send, reason = "the fake actors are in an `Rc`")]
    pub(crate) async fn past_the_limit(actors: &Actors, running: &Running, first: usize) {
        for index in first..=first + RESTARTS {
            fake_panic(actors, index).await;
            // The manager handles the panic before this read.
            running.reader.devices().await;
        }
        assert_eq!(first + RESTARTS + 1, actors.borrow().len(), "no restart");
    }

    /// A start request of a setup that stores the same values starts a device without an actor
    /// again, with new restarts. A start request for a key that is not configured changes
    /// nothing.
    #[tokio::test]
    async fn a_start_request_starts_a_device_without_an_actor() {
        local(async {
            let (actors, start) = fake_actors();
            let cfg = device();
            let running = Running::start("start-again", &[&cfg], &[], start).await;
            past_the_limit(&actors, &running, 0).await;
            running.host.start_again("unknown");
            running.host.start_again(&cfg.key);
            until("the started device", || {
                actors.borrow().len() == RESTARTS + 2
            })
            .await;
            assert_eq!(vec![cfg.clone()], running.reader.devices().await);
            assert_eq!(cfg, actors.borrow()[RESTARTS + 1].cfg);
            // The restarts start again.
            fake_panic(&actors, RESTARTS + 1).await;
            until("a restart", || actors.borrow().len() == RESTARTS + 3).await;
            running.stop([]).await;
        })
        .await;
    }

    /// A start request for a device with an actor changes nothing.
    #[tokio::test]
    async fn a_start_request_for_a_running_device_does_nothing() {
        local(async {
            let (actors, start) = fake_actors();
            let cfg = device();
            let running = Running::start("start-again-running", &[&cfg], &[], start).await;
            running.host.start_again(&cfg.key);
            // The manager handles the request before this read, and still runs.
            assert_eq!(vec![cfg.clone()], running.reader.devices().await);
            assert_eq!(1, actors.borrow().len(), "no restart");
            assert_eq!(Vec::<String>::new(), actors.borrow_mut()[0].messages());
            running.stop([]).await;
        })
        .await;
    }

    /// A setup that comes as a start request and as a store change starts a device without an
    /// actor once, in either order, and the device has the new configuration.
    #[tokio::test]
    async fn a_start_request_and_a_store_change_start_the_device_once() {
        local(async {
            let (actors, start) = fake_actors();
            let cfg = device();
            let running = Running::start("start-again-once", &[&cfg], &[], start).await;
            let renamed = DeviceConfig {
                name: "Kitchen".into(),
                ..cfg.clone()
            };
            // The request first, as the setup sends it. The manager takes a request before a
            // read, so it handles the request before this read. The test writes the store only
            // after the read: else the manager could take the store change first.
            past_the_limit(&actors, &running, 0).await;
            running.host.start_again(&cfg.key);
            assert_eq!(vec![cfg.clone()], running.reader.devices().await);
            assert_eq!(RESTARTS + 2, actors.borrow().len(), "the start");
            running
                .devices
                .add_or_update(renamed.clone())
                .await
                .expect("stored");
            until_async(
                "the new name",
                async || running.device(&cfg.key).await,
                |d| d.as_ref() == Some(&renamed),
            )
            .await;
            assert_eq!(RESTARTS + 2, actors.borrow().len(), "one start");
            let started = RESTARTS + 1;
            assert_eq!(cfg, actors.borrow()[started].cfg);
            // The new configuration goes to the started actor.
            assert_eq!(
                vec!["UpdateConfig(Kitchen)"],
                actors.borrow_mut()[started].messages()
            );

            // The store change first: the manager handled it before the request is sent.
            let first = RESTARTS + 1;
            past_the_limit(&actors, &running, first).await;
            running
                .devices
                .add_or_update(cfg.clone())
                .await
                .expect("stored");
            until_async(
                "the old name",
                async || running.device(&cfg.key).await,
                |d| d.as_ref() == Some(&cfg),
            )
            .await;
            let started = first + RESTARTS + 1;
            assert_eq!(
                started + 1,
                actors.borrow().len(),
                "the start by the store change"
            );
            running.host.start_again(&cfg.key);
            // The manager handles the request before this read, and still runs.
            assert_eq!(vec![cfg.clone()], running.reader.devices().await);
            assert_eq!(started + 1, actors.borrow().len(), "one start");
            // The actor started with the new configuration, and gets no message.
            assert_eq!(cfg, actors.borrow()[started].cfg);
            assert_eq!(
                Vec::<String>::new(),
                actors.borrow_mut()[started].messages()
            );
            running.stop([]).await;
        })
        .await;
    }

    /// A device that failed has no cache file. Its removal deletes a cache file that the old
    /// actor saved late: it has no actor that does it.
    #[tokio::test]
    async fn a_failed_device_has_no_cache() {
        local(async {
            let (actors, start) = fake_actors();
            let cfg = device();
            let cache = format!("cache_{}.json", cfg.key);
            let text = r#"{"apps":[],"airplay_devices":[]}"#;
            let running = Running::start("failed-remove", &[&cfg], &[(&cache, text)], start).await;
            for index in 0..=RESTARTS {
                fake_panic(&actors, index).await;
                running.reader.devices().await;
            }
            assert_eq!(RESTARTS + 1, actors.borrow().len(), "no restart");
            let path = running.dir.join(&cache);
            running.files.flush().await;
            assert!(!path.exists(), "deleted at the failure");
            std::fs::write(&path, text).expect("a late save");
            running.devices.remove(&cfg.key).await.expect("removed");
            until_async(
                "the removal",
                async || {
                    running.files.flush().await;
                    path.exists()
                },
                |exists| !exists,
            )
            .await;
            running.stop([]).await;
        })
        .await;
    }

    /// A new device of the store while a Remote uses all entities is added and connected at
    /// once. A restore without a device removes it.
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
            running
                .devices
                .replace(vec![other()])
                .await
                .expect("paired");
            until("the new actor", || actors.borrow().len() == 2).await;
            until("the connect of the new device", || {
                actors.borrow_mut()[1].messages() == ["Connect"]
            })
            .await;
            assert_eq!(vec!["Stop(true)"], actors.borrow_mut()[0].messages());
            let keys: Vec<String> = running
                .reader
                .devices()
                .await
                .into_iter()
                .map(|d| d.key)
                .collect();
            assert_eq!(vec![other().key], keys);

            // The same device again: a new configuration of its actor.
            let study = DeviceConfig {
                name: "Study".into(),
                ..other()
            };
            running.devices.replace(vec![study]).await.expect("paired");
            until("the new configuration", || {
                actors.borrow_mut()[1].messages() == ["UpdateConfig(Study)"]
            })
            .await;
            assert_eq!(2, actors.borrow().len());
            running.stop([remote]).await;
        })
        .await;
    }

    /// A restore without a device removes it: its actor stops and deletes its cache file. A
    /// kept device keeps its actor. A new device of the backup is added with an empty cache,
    /// also when a cache file of it is there. A configuration from the actor of a removed device
    /// changes nothing.
    #[tokio::test]
    async fn restore_removes_the_devices_that_it_does_not_have() {
        local(async {
            let (actors, start) = fake_actors();
            let (a, b, c) = (device(), other(), attic());
            let cache = format!("cache_{}.json", c.key);
            let text = r#"{"apps":[{"bundle_id":"com.example.app","name":"Old App"}],"airplay_devices":[]}"#;
            let files = [(cache.as_str(), text)];
            let running = Running::start("restore-less", &[&a, &b], &files, start).await;
            running
                .devices
                .replace(vec![b.clone(), c.clone()])
                .await
                .expect("restored");
            until("the new device", || actors.borrow().len() == 3).await;
            assert_eq!(vec!["Stop(true)"], actors.borrow_mut()[0].messages());
            assert_eq!(Vec::<String>::new(), actors.borrow_mut()[1].messages());
            assert_eq!(*c.key, *actors.borrow()[2].key);
            assert_eq!(json!([]), actors.borrow()[2].cache["apps"]);
            let mut remote = running.driver.remote().await;
            let entities = available(&mut remote).await;
            assert_eq!(2 * EntityKind::all().count(), entities.len());
            assert!(
                entities
                    .iter()
                    .all(|(id, _)| id.contains(&*b.key) || id.contains(&*c.key)),
                "{entities:?}"
            );

            let changed = ConfigChanged {
                key: actors.borrow()[0].key.clone(),
                cfg: a.clone(),
                version: 0,
            };
            actors.borrow()[0].sink.send_config(changed);
            let names: Vec<String> = running
                .reader
                .devices()
                .await
                .into_iter()
                .map(|d| d.name)
                .collect();
            assert_eq!(vec!["Den", "Attic"], names);
            running.stop([remote]).await;
        })
        .await;
    }

    /// A restore that changes the device does not end a voice session in the manager: the actor
    /// is kept and gets the new configuration, and the audio goes to its audio queue. The actor
    /// ends the session itself when the change needs a reconnect.
    #[tokio::test]
    async fn a_voice_session_goes_on_during_a_restore() {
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
            let (audio, mut audio_rx) = mpsc::channel(1);
            session
                .events()
                .send(SiriEvent::Ready(audio))
                .expect("the session runs");
            let event = remote.expect_event("assistant_event").await.expect("ready");
            assert_eq!("ready", event["msg_data"]["type"], "{event}");

            running
                .devices
                .replace(vec![repaired()])
                .await
                .expect("restored");
            let msg = tokio::time::timeout(WAIT_LIMIT, rx.recv()).await;
            assert!(
                matches!(msg, Ok(Some(DeviceMsg::UpdateConfig(_)))),
                "the new configuration reaches the actor"
            );
            remote
                .voice_begin(3, 1, VOICE_SAMPLE_RATE, "I16")
                .await
                .expect("begin");
            remote.voice_data(3, &[1, 0]).await.expect("data");
            let data = tokio::time::timeout(WAIT_LIMIT, audio_rx.recv()).await;
            let Ok(Some(data)) = data else {
                panic!("the audio reaches the actor");
            };
            assert_eq!(&[1, 0][..], &data[..]);
            assert_eq!(1, actors.borrow().len());
            running.stop([remote]).await;
        })
        .await;
    }

    /// A library call after the stop of the driver ends the manager. The store keeps the
    /// written devices for the next start.
    #[tokio::test]
    async fn the_manager_ends_when_the_driver_stops() {
        local(async {
            let (_actors, start) = fake_actors();
            let (a, b, c) = (device(), other(), attic());
            let Running {
                driver,
                reader,
                dir,
                devices,
                ..
            } = Running::start("stopped", &[&a, &b], &[], start).await;
            driver.stop().await.expect("a clean stop");
            // The removal of `b` from the library fails: the manager ends.
            devices
                .replace(vec![a.clone(), c.clone()])
                .await
                .expect("written");
            until_async(
                "the end of the manager",
                async || reader.devices().await.len(),
                |n| *n == 0,
            )
            .await;
            let reopened = open_devices(&dir).await.expect("open");
            let keys: Vec<String> = reopened.all().into_iter().map(|d| d.key).collect();
            assert_eq!(vec![a.key, c.key], keys);
            let _ = std::fs::remove_dir_all(&dir);
        })
        .await;
    }

    /// At the driver stop, the manager stops each actor and keeps its cache file. Without lost
    /// ends to send, the stop does not wait for [`STOP_WAIT`].
    #[tokio::test]
    async fn the_driver_stop_stops_each_actor() {
        local(async {
            let (made, start) = real_actors();
            let (a, b) = (device(), other());
            let Running {
                driver,
                reader,
                dir,
                files,
                manager,
                ..
            } = Running::start("shutdown", &[&a, &b], &[], start).await;
            assert_eq!(2, made.get());
            let mut addrs = Vec::new();
            for cfg in [&a, &b] {
                addrs.push(reader.actor(&cfg.key).await.expect("the device"));
            }
            for addr in &addrs {
                addr.do_send(save_cache_now());
            }
            let started = tokio::time::Instant::now();
            manager.stop().await;
            assert!(started.elapsed() < STOP_WAIT, "no wait without sends");
            assert!(
                addrs.iter().all(|addr| !addr.connected()),
                "each actor stopped"
            );
            assert!(reader.devices().await.is_empty(), "the manager has ended");
            files.flush().await;
            for cfg in [&a, &b] {
                let cache = dir.join(format!("cache_{}.json", cfg.key));
                assert!(cache.exists(), "{} kept", cfg.name);
            }
            driver.stop().await.expect("a clean stop");
            let _ = std::fs::remove_dir_all(&dir);
        })
        .await;
    }

    /// The wait of the driver stop for the actors ends after [`STOP_WAIT`], also when an actor
    /// does not stop.
    #[tokio::test(start_paused = true)]
    async fn the_wait_for_the_actors_is_bounded() {
        local(async {
            let (done, stopped) = oneshot::channel::<Infallible>();
            let task = tokio::task::spawn_local(async move { vec![stopped] });
            let started = tokio::time::Instant::now();
            wait_stopped(task).await;
            assert_eq!(STOP_WAIT, started.elapsed());
            drop(done);
        })
        .await;
    }

    /// A new volume option of one device goes only to the actor of that device.
    #[tokio::test]
    async fn a_new_option_goes_to_its_actor() {
        local(async {
            let (actors, start) = fake_actors();
            let running = Running::start("new-option", &[&device(), &other()], &[], start).await;
            let cfg = DeviceConfig {
                global_volume: false,
                ..device()
            };
            running.devices.add_or_update(cfg).await.expect("stored");
            let index = actors
                .borrow()
                .iter()
                .position(|a| *a.key == *device().key)
                .expect("actor");
            let mut options = Vec::new();
            until("the new configuration", || {
                while let Ok(msg) = actors.borrow_mut()[index].rx.try_recv() {
                    if let DeviceMsg::UpdateConfig(cfg) = msg {
                        options.push(cfg.global_volume);
                    }
                }
                !options.is_empty()
            })
            .await;
            assert_eq!(vec![false], options);
            assert_eq!(
                Vec::<String>::new(),
                actors.borrow_mut()[1 - index].messages()
            );
            running.stop([]).await;
        })
        .await;
    }

    /// The values that `actor` found, as the actor of version 0 sends them.
    fn found(actors: &Actors, actor: usize, cfg: DeviceConfig) {
        let started = &actors.borrow()[actor];
        let changed = ConfigChanged {
            key: started.key.clone(),
            cfg,
            version: 0,
        };
        started.sink.send_config(changed);
    }

    /// A setup that writes the device before the found values are stored keeps them. The
    /// actor gets the setup change with the found name.
    #[tokio::test]
    async fn a_setup_write_keeps_the_found_values() {
        local(async {
            let (actors, start) = fake_actors();
            let cfg = device();
            let running = Running::start("setup-write", &[&cfg], &[], start).await;
            found(
                &actors,
                0,
                DeviceConfig {
                    name: "Found".into(),
                    ..cfg.clone()
                },
            );
            // The write of the setup comes first: it has the values from before.
            let setup = DeviceConfig {
                global_volume: false,
                ..cfg.clone()
            };
            running.devices.add_or_update(setup).await.expect("stored");
            let expected = DeviceConfig {
                name: "Found".into(),
                global_volume: false,
                ..cfg.clone()
            };
            let stored = || running.devices.get(&cfg.key).expect("stored");
            until("the stored values", || stored() == expected).await;
            assert_eq!(Some(expected), running.device(&cfg.key).await);
            assert_eq!(
                vec!["UpdateConfig(Found)"],
                actors.borrow_mut()[0].messages()
            );
            running.stop([]).await;
        })
        .await;
    }

    /// An address that the user enters while the actor finds other values stays, in the store
    /// and in memory.
    #[tokio::test]
    async fn an_entered_address_stays_when_values_are_found() {
        local(async {
            let (actors, start) = fake_actors();
            let cfg = device();
            let running = Running::start("entered-address", &[&cfg], &[], start).await;
            let moved = Some(IpAddr::from([192, 0, 2, 50]));
            let renamed = DeviceConfig {
                name: "Found".into(),
                address: moved,
                ..cfg.clone()
            };
            found(&actors, 0, renamed);
            let typed = Some(IpAddr::from([192, 0, 2, 1]));
            let enter = |c: &mut DeviceConfig| {
                c.address = typed;
                c.manual_address = true;
            };
            running
                .devices
                .update(&cfg.key, enter)
                .await
                .expect("stored");
            let expected = DeviceConfig {
                name: "Found".into(),
                address: typed,
                manual_address: true,
                ..cfg.clone()
            };
            let stored = || running.devices.get(&cfg.key).expect("stored");
            until("the stored values", || stored() == expected).await;
            until_async(
                "the values in memory",
                async || running.device(&cfg.key).await,
                |d| d.as_ref() == Some(&expected),
            )
            .await;
            running.stop([]).await;
        })
        .await;
    }

    /// The `UpdateConfig` messages that wait for `actor`. Other messages are dropped.
    fn new_configs(actors: &Actors, actor: usize) -> Vec<DeviceConfig> {
        let rx = &mut actors.borrow_mut()[actor].rx;
        std::iter::from_fn(|| rx.try_recv().ok())
            .filter_map(|msg| match msg {
                DeviceMsg::UpdateConfig(cfg) => Some(cfg),
                _ => None,
            })
            .collect()
    }

    /// [`device`] with an address that the user entered.
    fn typed_device() -> DeviceConfig {
        DeviceConfig {
            manual_address: true,
            ..device()
        }
    }

    /// An address that the actor finds for a device with a manual address stays in memory, and
    /// the store keeps the entered address. The write of a found name and a setup write of an
    /// option keep both: the actor gets no stored address.
    #[tokio::test]
    async fn a_found_address_stays_in_memory_with_a_manual_address() {
        local(async {
            let (actors, start) = fake_actors();
            let cfg = typed_device();
            let running = Running::start("typed-found", &[&cfg], &[], start).await;
            let moved = Some(IpAddr::from([192, 0, 2, 50]));
            let stored = || running.devices.get(&cfg.key).expect("stored");

            // Only the address: nothing is stored.
            let at_moved = DeviceConfig {
                address: moved,
                ..cfg.clone()
            };
            found(&actors, 0, at_moved.clone());
            assert_eq!(Some(at_moved), running.device(&cfg.key).await);
            assert_eq!(cfg, stored());

            // A found name is stored. The change of the store is no new configuration.
            let in_memory = DeviceConfig {
                name: "Found".into(),
                address: moved,
                ..cfg.clone()
            };
            found(&actors, 0, in_memory.clone());
            let in_store = DeviceConfig {
                name: "Found".into(),
                ..cfg.clone()
            };
            until("the stored name", || stored() == in_store).await;
            assert_eq!(Some(in_memory), running.device(&cfg.key).await);
            assert_eq!(Vec::<DeviceConfig>::new(), new_configs(&actors, 0));

            // A setup write of an option.
            running
                .devices
                .update(&cfg.key, |c| c.global_volume = false)
                .await
                .expect("stored");
            let expected = DeviceConfig {
                name: "Found".into(),
                address: moved,
                global_volume: false,
                ..cfg.clone()
            };
            until_async(
                "the option in memory",
                async || running.device(&cfg.key).await,
                |d| d.as_ref() == Some(&expected),
            )
            .await;
            assert_eq!(vec![expected], new_configs(&actors, 0));
            let in_store = DeviceConfig {
                global_volume: false,
                ..in_store
            };
            assert_eq!(in_store, stored());
            running.stop([]).await;
        })
        .await;
    }

    /// A setup that enters another address for a device with a manual address wins over an
    /// address that the actor found.
    #[tokio::test]
    async fn a_new_entered_address_wins_over_a_found_address() {
        local(async {
            let (actors, start) = fake_actors();
            let cfg = typed_device();
            let running = Running::start("typed-again", &[&cfg], &[], start).await;
            let at_moved = DeviceConfig {
                address: Some(IpAddr::from([192, 0, 2, 50])),
                ..cfg.clone()
            };
            found(&actors, 0, at_moved.clone());
            assert_eq!(Some(at_moved), running.device(&cfg.key).await);

            let expected = DeviceConfig {
                address: Some(IpAddr::from([192, 0, 2, 1])),
                ..cfg.clone()
            };
            running
                .devices
                .add_or_update(expected.clone())
                .await
                .expect("stored");
            until_async(
                "the entered address in memory",
                async || running.device(&cfg.key).await,
                |d| d.as_ref() == Some(&expected),
            )
            .await;
            assert_eq!(vec![expected.clone()], new_configs(&actors, 0));
            assert_eq!(expected, running.devices.get(&cfg.key).expect("stored"));
            running.stop([]).await;
        })
        .await;
    }

    /// A device that is removed after the manager loaded the devices and before it runs is
    /// removed.
    #[tokio::test]
    async fn a_device_removed_at_the_start_is_removed() {
        local(async {
            let (actors, start) = fake_actors();
            let (a, b) = (device(), other());
            let network = Ratv {
                client_name: "test".into(),
            };
            let remove = async |store: &DeviceStore<DeviceConfig>| {
                store.remove(&b.key).await.expect("removed");
            };
            let name = "manager-removed-early";
            let extra = Extra::default();
            let running = Box::pin(Running::start_hooked(
                name,
                &[&a, &b],
                &[],
                start,
                network,
                false,
                extra,
                remove,
            ))
            .await;
            until_async(
                "the removal",
                async || running.reader.devices().await.len(),
                |n| *n == 1,
            )
            .await;
            assert_eq!(Some(a.clone()), running.device(&a.key).await);
            assert_eq!(vec!["Stop(true)"], actors.borrow_mut()[1].messages());
            running.stop([]).await;
        })
        .await;
    }

    /// Found values that come one after the other are stored, the last ones stay.
    #[tokio::test]
    async fn the_last_found_values_are_stored() {
        local(async {
            let (actors, start) = fake_actors();
            let cfg = device();
            let running = Running::start("found-twice", &[&cfg], &[], start).await;
            let renamed = |name: &str| DeviceConfig {
                name: name.into(),
                ..cfg.clone()
            };
            found(&actors, 0, renamed("First"));
            found(&actors, 0, renamed("Second"));
            tokio::task::yield_now().await;
            found(&actors, 0, renamed("Third"));
            let stored = || running.devices.get(&cfg.key).expect("stored");
            until("the last name", || stored().name == "Third").await;
            running.files.flush().await;
            assert_eq!(renamed("Third"), stored());
            assert_eq!(Some(renamed("Third")), running.device(&cfg.key).await);
            assert_eq!(Vec::<String>::new(), actors.borrow_mut()[0].messages());
            running.stop([]).await;
        })
        .await;
    }

    /// Values that an actor finds before the manager handled the first changes of the store
    /// stay.
    #[tokio::test]
    async fn values_found_at_the_start_stay() {
        local(async {
            let (actors, start) = fake_actors();
            let cfg = device();
            let running = Running::start("found-early", &[&cfg], &[], start).await;
            // The manager task has not run yet.
            let early = DeviceConfig {
                name: "Found".into(),
                ..cfg.clone()
            };
            found(&actors, 0, early.clone());
            let stored = || running.devices.get(&cfg.key).expect("stored");
            until("the stored name", || stored() == early).await;
            // Time for a write of the old values that must not come.
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(early, stored());
            assert_eq!(Some(early), running.device(&cfg.key).await);
            running.stop([]).await;
        })
        .await;
    }

    /// A setup write that has the learned values of the stored device before it keeps the
    /// newer values in memory. A value that the setup changed is taken. With a manual address,
    /// the address in memory is kept, and not stored, only when the setup changed neither the
    /// address nor the manual address setting.
    #[test]
    fn a_setup_keeps_the_newer_learned_values() {
        let old = device();
        let memory = DeviceConfig {
            name: "Found".into(),
            known_ids: vec!["found".into()],
            address: Some("192.0.2.9".parse().expect("ip")),
            ..old.clone()
        };
        // The setup changed only the volume option.
        let mut new = DeviceConfig {
            global_volume: false,
            ..old.clone()
        };
        assert!(keep_learned(&mut new, &old, &memory));
        assert_eq!(
            DeviceConfig {
                global_volume: false,
                ..memory.clone()
            },
            new
        );
        // The setup linked other ids and entered an address.
        let entered = Some("192.0.2.1".parse().expect("ip"));
        let mut new = DeviceConfig {
            known_ids: vec!["linked".into()],
            address: entered,
            manual_address: true,
            ..old.clone()
        };
        assert!(keep_learned(&mut new, &old, &memory));
        assert_eq!("Found", new.name);
        assert_eq!(["linked"], new.known_ids.as_slice());
        assert_eq!(entered, new.address);
        // The same address as before, but entered: taken.
        let mut new = DeviceConfig {
            manual_address: true,
            ..old.clone()
        };
        keep_learned(&mut new, &old, &memory);
        assert_eq!(old.address, new.address);
        // A manual address before and after, and the same address: the address in memory is
        // kept, with nothing to store.
        let typed = DeviceConfig {
            manual_address: true,
            ..old.clone()
        };
        let moved = DeviceConfig {
            address: memory.address,
            ..typed.clone()
        };
        let mut new = DeviceConfig {
            global_volume: false,
            ..typed.clone()
        };
        assert!(!keep_learned(&mut new, &typed, &moved));
        assert_eq!(memory.address, new.address);
        // With a found name, the name is stored.
        let mut new = typed.clone();
        let named = DeviceConfig {
            name: "Found".into(),
            ..moved.clone()
        };
        assert!(keep_learned(&mut new, &typed, &named));
        assert_eq!(named, new);
        // Another entered address: taken.
        let mut new = DeviceConfig {
            address: entered,
            ..typed.clone()
        };
        assert!(!keep_learned(&mut new, &typed, &moved));
        assert_eq!(entered, new.address);
        // The manual address ends with the same address: the address in memory is kept and
        // stored.
        let mut new = old.clone();
        assert!(keep_learned(&mut new, &typed, &moved));
        assert_eq!(memory.address, new.address);
        // Nothing learned: nothing kept.
        let mut new = old.clone();
        assert!(!keep_learned(&mut new, &old, &old));
        assert_eq!(old, new);
    }

    /// Learned values go only to a device with the same pairing id, and only where the device
    /// has the values from before.
    #[tokio::test]
    async fn learned_values_go_to_a_device_with_the_same_pairing_id() {
        let dir = test_dir("learned");
        let store = open_devices(&dir).await.expect("open");
        store.replace(vec![device(), other()]).await.expect("add");
        let named = |cfg: &DeviceConfig, name: &str| Learned {
            name: name.into(),
            ..Learned::of(cfg)
        };
        let (a, b) = (device(), other());
        let before = Learned::of(&a);
        store_learned(&store, &a.key, &a.pairing_id, &before, named(&a, "Found")).await;
        let before = Learned::of(&b);
        store_learned(&store, &b.key, "another id", &before, named(&b, "Wrong")).await;
        let stored: Vec<String> = store.all().into_iter().map(|d| d.name).collect();
        assert_eq!(vec!["Found", "Den"], stored);
        // A value that changed since `before` stays.
        let old = Learned::of(&store.get(&a.key).expect("stored"));
        store
            .update(&a.key, |c| c.name = "Setup".into())
            .await
            .expect("stored");
        let found = Learned {
            name: "Late".into(),
            known_ids: vec!["late".into()],
            ..Learned::of(&a)
        };
        store_learned(&store, &a.key, &a.pairing_id, &old, found).await;
        let stored = store.get(&a.key).expect("stored");
        assert_eq!("Setup", stored.name);
        assert_eq!(["late"], stored.known_ids.as_slice());
        fs_cleanup(&dir);
    }

    /// A name and an address that are found in one change for a device with a manual address:
    /// the name is stored, and the store keeps the entered address.
    #[tokio::test]
    async fn a_found_address_is_not_stored_with_a_manual_address() {
        let dir = test_dir("learned-manual");
        let store = open_devices(&dir).await.expect("open");
        let cfg = typed_device();
        store.replace(vec![cfg.clone()]).await.expect("add");
        let before = Learned::of(&cfg);
        let found = Learned {
            name: "Found".into(),
            address: Some(IpAddr::from([192, 0, 2, 50])),
            ..Learned::of(&cfg)
        };
        store_learned(&store, &cfg.key, &cfg.pairing_id, &before, found).await;
        let expected = DeviceConfig {
            name: "Found".into(),
            ..cfg.clone()
        };
        assert_eq!(Some(expected), store.get(&cfg.key));
        fs_cleanup(&dir);
    }

    fn fs_cleanup(dir: &std::path::Path) {
        let _ = std::fs::remove_dir_all(dir);
    }
}
