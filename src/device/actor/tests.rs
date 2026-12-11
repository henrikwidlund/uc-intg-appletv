// Copyright (c) 2026 Henrik Widlund
// SPDX-License-Identifier: MPL-2.0

//! Test helpers for the actor, and tests of the parent module.

use super::*;
use crate::config_store::ConfigStore;
use crate::device::Command;
use crate::server::ArtworkStore;
use crate::test_support::until_async_within;
use ratv::mrp::PlaybackState;
use serde_json::Value;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8};
use uc_api::intg::AssistantEvent;

pub(super) const LONG: Duration = Duration::from_secs(3600);

#[test]
fn device_span_only_with_debug_logs() {
    use tracing_subscriber::layer::SubscriberExt;
    let with = |filter: &str| {
        tracing_subscriber::registry().with(tracing_subscriber::EnvFilter::new(filter))
    };
    tracing::subscriber::with_default(with("info"), || {
        assert!(device_span("Apple TV").is_disabled());
    });
    tracing::subscriber::with_default(with("info,uc_intg_appletv=debug"), || {
        let span = device_span("Apple TV");
        assert!(!span.is_disabled());
        assert_eq!(Some("device"), span.metadata().map(tracing::Metadata::name));
    });
}

#[test]
fn cache_with_a_missing_list_loads() {
    let cache: DeviceCache =
        serde_json::from_str(r#"{"apps":[{"bundle_id":"com.example","name":"App"}]}"#)
            .expect("cache");
    assert_eq!(1, cache.apps.len());
    assert_eq!(0, cache.airplay_devices.len());
    let empty: DeviceCache = serde_json::from_str("{}").expect("cache");
    assert_eq!(0, empty.apps.len());
}

/// A new position: build the attributes of all entities and send them to the controller.
#[actix::test]
async fn alloc_position_emit() {
    let actor = idle_actor("alloc-emit", None);
    let allocs = actor
        .send(Run(|act: &mut AppleTvActor| {
            act.s.power = Power::On;
            act.s.state = Some(PlaybackState::Playing);
            act.s.rate = Some(1.0);
            act.s.duration = Some(200.0);
            let mut elapsed = 0.0;
            crate::util::alloc_count::measure(|| {
                elapsed += 1.0;
                act.s.elapsed = Some(elapsed);
                act.s.elapsed_timestamp = Some(now());
                act.emit(Dirty::POSITION);
            })
            .1
        }))
        .await
        .expect("send");
    // The list of changes with the media player attributes and the time text, and the message
    // to the controller.
    assert!(
        (1..=7).contains(&allocs.blocks) && allocs.bytes <= 1150,
        "{allocs:?}"
    );
}

/// Drops all device events.
struct NoController;

impl Actor for NoController {
    type Context = Context<Self>;
}

impl Handler<DeviceEvent> for NoController {
    type Result = ();
    fn handle(&mut self, _: DeviceEvent, _: &mut Context<Self>) {}
}

/// A device event without its data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Seen {
    Status(DeviceStatus),
    Changes,
    Settled,
}

/// Keeps the status, changes and settled events.
#[derive(Default)]
struct ConnectEvents(Vec<Seen>);

impl Actor for ConnectEvents {
    type Context = Context<Self>;
}

impl Handler<DeviceEvent> for ConnectEvents {
    type Result = ();
    fn handle(&mut self, msg: DeviceEvent, _: &mut Context<Self>) {
        match msg {
            DeviceEvent::Status { status, .. } => self.0.push(Seen::Status(status)),
            DeviceEvent::Changes { .. } => self.0.push(Seen::Changes),
            DeviceEvent::Settled { .. } => self.0.push(Seen::Settled),
            _ => {}
        }
    }
}

/// Returns the events so far and forgets them.
#[derive(Message)]
#[rtype(result = "Vec<Seen>")]
struct TakeSeen;

impl Handler<TakeSeen> for ConnectEvents {
    type Result = MessageResult<TakeSeen>;
    fn handle(&mut self, _: TakeSeen, _: &mut Context<Self>) -> Self::Result {
        MessageResult(std::mem::take(&mut self.0))
    }
}

/// Run `end` on an actor that connects, and return the events that it sends. With `connected`,
/// the entities show a connection from before.
async fn events_of_a_connect_end(name: &str, want: bool, connected: bool, end: Step) -> Vec<Seen> {
    let events = ConnectEvents::default().start();
    let actor = idle_actor_with(name, None, events.clone().recipient());
    let connecting = Run(move |act: &mut AppleTvActor| {
        act.want = want;
        act.s.connected = connected;
        act.set_status(DeviceStatus::Connecting);
    });
    actor.send(connecting).await.expect("send");
    events.send(TakeSeen).await.expect("send");
    actor.send(end).await.expect("send");
    // The reconnect timer of a failed connect must not start a connect in the test.
    actor.send(Step::CancelTimers).await.expect("send");
    events.send(TakeSeen).await.expect("send")
}

/// A failed connect ends with `Settled`, after the status and the states. A device that was
/// not connected sends no states.
#[actix::test]
async fn failed_connect_sends_settled_last() {
    use DeviceStatus::{AuthError, Disconnected};
    let failed = Step::ConnectFailed;
    assert_eq!(
        vec![Seen::Status(Disconnected), Seen::Settled],
        events_of_a_connect_end("settled-failed", true, false, failed).await
    );
    let failed = Step::ConnectFailed;
    assert_eq!(
        vec![Seen::Status(Disconnected), Seen::Changes, Seen::Settled],
        events_of_a_connect_end("settled-lost", true, true, failed).await
    );
    let pairing = Step::PairingFailed;
    assert_eq!(
        vec![
            Seen::Status(Disconnected),
            Seen::Status(AuthError),
            Seen::Settled
        ],
        events_of_a_connect_end("settled-pairing", true, false, pairing).await
    );
    // Not asked to connect: no `Settled`.
    let failed = Step::ConnectFailed;
    assert_eq!(
        vec![Seen::Status(Disconnected)],
        events_of_a_connect_end("settled-unwanted", false, false, failed).await
    );
    let pairing = Step::PairingFailed;
    assert_eq!(
        vec![Seen::Status(Disconnected), Seen::Status(AuthError)],
        events_of_a_connect_end("settled-unwanted-pairing", false, false, pairing).await
    );
}

/// Keeps the assistant events: the Remote connection, and the error text or the kind of the
/// event.
#[derive(Default)]
pub(super) struct AssistantEvents(Vec<(String, String)>);

impl Actor for AssistantEvents {
    type Context = Context<Self>;
}

impl Handler<DeviceEvent> for AssistantEvents {
    type Result = ();
    fn handle(&mut self, msg: DeviceEvent, _: &mut Context<Self>) {
        if let DeviceEvent::Assistant { ws_id, event } = msg {
            let text = match event {
                AssistantEvent::Error { data, .. } => data.message,
                AssistantEvent::Ready { .. } => "ready".into(),
                AssistantEvent::Finished { .. } => "finished".into(),
                _ => "other".into(),
            };
            self.0.push((ws_id.to_string(), text));
        }
    }
}

/// Returns the events so far.
#[derive(Message)]
#[rtype(result = "Vec<(String, String)>")]
pub(super) struct Events;

impl Handler<Events> for AssistantEvents {
    type Result = MessageResult<Events>;
    fn handle(&mut self, _: Events, _: &mut Context<Self>) -> Self::Result {
        MessageResult(self.0.clone())
    }
}

/// An actor that is not connected. It does not connect until it gets `Connect`.
pub(super) fn idle_actor(name: &str, http_address: Option<IpAddr>) -> Addr<AppleTvActor> {
    idle_actor_with(name, http_address, NoController.start().recipient())
}

/// [`idle_actor`] that sends its events to `controller`.
pub(super) fn idle_actor_with(
    name: &str,
    http_address: Option<IpAddr>,
    controller: Recipient<DeviceEvent>,
) -> Addr<AppleTvActor> {
    let dir = std::env::temp_dir().join(format!(
        "uc-intg-appletv-actor-{name}-{}",
        std::process::id()
    ));
    let ctx = Arc::new(DeviceContext {
        client_name: "test".into(),
        http_address,
        http_ipv6: false,
        http_port: 0,
        store: ConfigStore::new(&dir),
        artwork: ArtworkStore::new(dir.join("artwork")),
        siri_mode: AtomicU8::new(0),
        remote_ip: Mutex::default(),
    });
    let cfg = crate::config_store::tests::device();
    AppleTvActor::new(
        cfg.key.as_str().into(),
        cfg,
        DeviceCache::default(),
        ctx,
        controller,
    )
    .start()
}

/// Makes the actor ignore the result of its running connect, so that a voice start that
/// waits for the connect keeps waiting. Returns `true` if the actor is connecting.
pub(crate) async fn hold_connect(actor: &Addr<AppleTvActor>) -> bool {
    let hold = Run(|act: &mut AppleTvActor| {
        act.attempt += 1;
        act.status == DeviceStatus::Connecting
    });
    actor.send(hold).await.expect("send")
}

/// Returns `true` if the actor holds a Siri session.
pub(crate) async fn holds_siri(actor: &Addr<AppleTvActor>) -> bool {
    let siri = Run(|act: &mut AppleTvActor| act.siri.is_some());
    actor.send(siri).await.expect("send")
}

/// Sets the flag when it is dropped.
struct DropFlag(Arc<AtomicBool>);

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Where a test task is kept.
#[derive(Clone, Copy)]
pub(super) enum Slot {
    NowPlaying,
    Missing,
    FirstState,
    Reconnect,
    Connect,
    MissingTry,
}

/// Keeps a task that does not end in a slot. The flag is set when the task is stopped.
#[derive(Message)]
#[rtype(result = "()")]
struct Task(Slot, Arc<AtomicBool>);

impl Handler<Task> for AppleTvActor {
    type Result = ();
    fn handle(&mut self, msg: Task, ctx: &mut Context<Self>) {
        let flag = DropFlag(msg.1);
        match msg.0 {
            Slot::NowPlaying => {
                let stream = futures::stream::poll_fn(move |_| {
                    let _ = &flag;
                    std::task::Poll::<Option<Connect>>::Pending
                });
                let h = spawn_stream(ctx, stream);
                replace_handle(ctx, &mut self.timers.now_playing, h);
            }
            Slot::Missing => {
                let task = async move {
                    let _flag = flag;
                    std::future::pending::<()>().await;
                };
                self.timers.missing = Some(ctx.spawn(task.into_actor(self)));
                // Own limit: the retry window does not end in the test.
                self.missing_network_end = Some(Instant::now() + LONG);
            }
            Slot::FirstState => {
                let task = async move {
                    let _flag = flag;
                    std::future::pending::<()>().await;
                };
                self.timers.first_state = Some(ctx.spawn(task.into_actor(self)));
            }
            Slot::Reconnect => {
                let task = async move {
                    let _flag = flag;
                    std::future::pending::<()>().await;
                };
                self.timers.reconnect = Some(ctx.spawn(task.into_actor(self)));
            }
            Slot::Connect => {
                let task = async move {
                    let _flag = flag;
                    std::future::pending::<()>().await;
                };
                self.timers.connect = Some(ctx.spawn(task.into_actor(self)));
            }
            Slot::MissingTry => {
                let task = async move {
                    let _flag = flag;
                    std::future::pending::<()>().await;
                };
                self.timers.missing_try = Some(ctx.spawn(task.into_actor(self)));
            }
        }
    }
}

/// Runs a step of the actor and returns `missing_network_end.is_some()`.
#[derive(Message)]
#[rtype(result = "bool")]
pub(super) enum Step {
    Close,
    CancelTimers,
    HandleTimers,
    StopMissing,
    LostConnection,
    WantAgain,
    StartMissing,
    ScheduleMissing,
    FirstStateWait,
    /// Ends the first state wait of the generation before the current one.
    FirstStateDoneOld,
    FirstStateDone,
    CommandTimedOut,
    PairingFailed,
    ConnectFailed,
    Nothing,
}

impl Handler<Step> for AppleTvActor {
    type Result = bool;
    fn handle(&mut self, msg: Step, ctx: &mut Context<Self>) -> bool {
        match msg {
            Step::Close => self.close(ctx),
            Step::CancelTimers => self.cancel_timers(ctx),
            Step::HandleTimers => self.cancel_handle_timers(ctx),
            Step::StopMissing => self.stop_missing(&ratv::Error::NoEndpoints, false, ctx),
            Step::LostConnection => self.lost_connection(ctx),
            Step::WantAgain => self.want_again(ctx),
            Step::StartMissing => self.start_missing(None, ctx),
            Step::ScheduleMissing => self.schedule_missing(ctx),
            Step::FirstStateWait => self.first_state_wait(true, ctx),
            Step::FirstStateDoneOld => {
                self.first_state_done(self.generation.wrapping_sub(1), true, ctx);
            }
            Step::FirstStateDone => self.first_state_done(self.generation, true, ctx),
            Step::CommandTimedOut => self.command_timed_out(ctx),
            Step::PairingFailed => self.pairing_failed(ctx),
            Step::ConnectFailed => self.connect_failed(ctx),
            Step::Nothing => {}
        }
        self.missing_network_end.is_some()
    }
}

/// Start a task in `slot`. Returns its flag.
pub(super) async fn task(actor: &Addr<AppleTvActor>, slot: Slot) -> Arc<AtomicBool> {
    let flag = Arc::new(AtomicBool::new(false));
    actor
        .send(Task(slot, Arc::clone(&flag)))
        .await
        .expect("send");
    flag
}

/// Run `step`, then let the actor drop the stopped tasks.
pub(super) async fn step(actor: &Addr<AppleTvActor>, step: Step) -> bool {
    let r = actor.send(step).await.expect("send");
    actor.send(Step::Nothing).await.expect("send");
    r
}

#[actix::test]
async fn streams_stop_on_replace_close_and_cancel() {
    let actor = idle_actor("streams", None);
    let old = task(&actor, Slot::NowPlaying).await;
    let new = task(&actor, Slot::NowPlaying).await;
    let _ = step(&actor, Step::Nothing).await;
    assert!(old.load(Ordering::Relaxed), "replaced stream stopped");
    assert!(!new.load(Ordering::Relaxed));
    let _ = step(&actor, Step::Close).await;
    assert!(new.load(Ordering::Relaxed), "close stops the stream");
    let next = task(&actor, Slot::NowPlaying).await;
    let _ = step(&actor, Step::CancelTimers).await;
    assert!(
        next.load(Ordering::Relaxed),
        "cancel_timers stops the stream"
    );
}

/// Runs the function on the actor and returns its result.
pub(super) struct Run<F>(pub(super) F);

impl<F, R> Message for Run<F>
where
    F: FnOnce(&mut AppleTvActor) -> R,
    R: 'static,
{
    type Result = R;
}

impl<F, R> Handler<Run<F>> for AppleTvActor
where
    F: FnOnce(&mut Self) -> R,
    R: 'static,
{
    type Result = MessageResult<Run<F>>;
    fn handle(&mut self, msg: Run<F>, _: &mut Context<Self>) -> Self::Result {
        MessageResult(msg.0(self))
    }
}

/// Like [`Run`], with the actor context.
pub(super) struct RunCtx<F>(pub(super) F);

impl<F, R> Message for RunCtx<F>
where
    F: FnOnce(&mut AppleTvActor, &mut Context<AppleTvActor>) -> R,
    R: 'static,
{
    type Result = R;
}

impl<F, R> Handler<RunCtx<F>> for AppleTvActor
where
    F: FnOnce(&mut Self, &mut Context<Self>) -> R,
    R: 'static,
{
    type Result = MessageResult<RunCtx<F>>;
    fn handle(&mut self, msg: RunCtx<F>, ctx: &mut Context<Self>) -> Self::Result {
        MessageResult(msg.0(self, ctx))
    }
}

#[actix::test]
async fn siri_mode_change_without_connection_changes_nothing() {
    let actor = idle_actor("siri-mode", None);
    // Without a connection, a new computation would give false.
    let set = actor.send(Run(|act: &mut AppleTvActor| act.s.siri = true));
    set.await.expect("send");
    actor.send(SiriModeChanged).await.expect("send");
    let siri = actor.send(Run(|act: &mut AppleTvActor| act.s.siri));
    assert!(siri.await.expect("send"), "not changed");
}

/// A new configuration with another address.
pub(super) fn new_address() -> UpdateConfig {
    let mut cfg = crate::config_store::tests::device();
    cfg.address = Some("192.0.2.7".parse().expect("ip"));
    UpdateConfig(cfg)
}

pub(super) fn command(kind: EntityKind, cmd_id: &str, params: Value) -> Command {
    Command {
        kind,
        cmd_id: cmd_id.into(),
        params: params.as_object().cloned(),
        reply: None,
    }
}

/// The actor looks connected, and the test holds the command lock like a running command.
pub(super) async fn connected_with_running_command(
    actor: &Addr<AppleTvActor>,
) -> tokio::sync::OwnedMutexGuard<()> {
    actor
        .send(Run(|act: &mut AppleTvActor| {
            act.want = true;
            act.set_status(DeviceStatus::Connected);
            act.cmd_lock.clone().try_lock_owned().expect("free")
        }))
        .await
        .unwrap()
}

pub(super) async fn status_and_want(actor: &Addr<AppleTvActor>) -> (DeviceStatus, bool) {
    actor
        .send(Run(|act: &mut AppleTvActor| (act.status, act.want)))
        .await
        .unwrap()
}

#[actix::test]
async fn disconnect_waits_for_the_running_command() {
    tokio::time::pause();
    let actor = idle_actor("disconnect-wait", None);
    let guard = connected_with_running_command(&actor).await;
    actor.send(Disconnect).await.unwrap();
    // Time for a close that must not come while the command runs.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        (DeviceStatus::Connected, false),
        status_and_want(&actor).await
    );
    drop(guard);
    until_async_within(
        "the close after the command",
        DISCONNECT_WAIT / 4,
        async || status_and_want(&actor).await,
        |&state| state == (DeviceStatus::Disconnected, false),
    )
    .await;
}

#[actix::test]
async fn disconnect_waits_at_most_disconnect_wait() {
    tokio::time::pause();
    let actor = idle_actor("disconnect-limit", None);
    let _guard = connected_with_running_command(&actor).await;
    actor.send(Disconnect).await.unwrap();
    // Part of the time check: just before the end of `DISCONNECT_WAIT`.
    tokio::time::sleep(DISCONNECT_WAIT.saturating_sub(Duration::from_millis(10))).await;
    assert_eq!(DeviceStatus::Connected, status_and_want(&actor).await.0);
    // Part of the time check: just after the end of `DISCONNECT_WAIT`.
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(DeviceStatus::Disconnected, status_and_want(&actor).await.0);
}

/// A command queued before `Disconnect` gets the lock first, but is not sent.
#[actix::test]
async fn queued_command_does_not_delay_the_disconnect() {
    tokio::time::pause();
    let actor = idle_actor("disconnect-queued", None);
    let guard = connected_with_running_command(&actor).await;
    // A join that has ended its wait lets the command go on to the lock.
    actor
        .send(Run(|act: &mut AppleTvActor| {
            act.mrp_join.send_replace(Some(tokio::time::Instant::now()));
        }))
        .await
        .unwrap();
    let cmd = command(
        EntityKind::Remote,
        "send_cmd",
        serde_json::json!({ "command": "CURSOR_UP" }),
    );
    actor.send(cmd).await.unwrap().expect("accepted");
    // Only orders the steps: with paused time, the command waits for the lock before the
    // `Disconnect`.
    tokio::time::sleep(Duration::from_millis(10)).await;
    actor.send(Disconnect).await.unwrap();
    drop(guard);
    // Part of the time check: a command that runs keeps the lock for `SEND_AGAIN_DELAY`.
    tokio::time::sleep(SEND_AGAIN_DELAY / 4).await;
    assert_eq!(
        (DeviceStatus::Disconnected, false),
        status_and_want(&actor).await
    );
}

/// A loss during the `Disconnect` wait is the disconnect: the entities keep their state.
#[actix::test]
async fn loss_during_the_disconnect_wait_keeps_the_state() {
    tokio::time::pause();
    let actor = idle_actor("disconnect-loss", None);
    let guard = connected_with_running_command(&actor).await;
    let connected = || {
        actor.send(Run(|act: &mut AppleTvActor| {
            act.want = true;
            act.s.connected = true;
            act.set_status(DeviceStatus::Connected);
        }))
    };
    let state = || actor.send(Run(|act: &mut AppleTvActor| (act.s.connected, act.status)));
    connected().await.unwrap();
    step(&actor, Step::LostConnection).await;
    assert_eq!(
        (false, DeviceStatus::Disconnected),
        state().await.unwrap(),
        "a loss while wanted"
    );

    connected().await.unwrap();
    actor.send(Disconnect).await.unwrap();
    assert_eq!(
        (true, DeviceStatus::Connected),
        state().await.unwrap(),
        "waits for the command"
    );
    step(&actor, Step::LostConnection).await;
    assert_eq!(
        (true, DeviceStatus::Disconnected),
        state().await.unwrap(),
        "a loss during the wait"
    );
    drop(guard);
    // Time for a change at the end of the wait that must not come.
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(
        (true, DeviceStatus::Disconnected),
        state().await.unwrap(),
        "the end of the wait changes nothing"
    );
}

/// Only the wait of the last `Disconnect` closes the connection.
#[actix::test]
async fn older_disconnect_wait_does_not_close() {
    tokio::time::pause();
    let actor = idle_actor("disconnect-twice", None);
    let _guard = connected_with_running_command(&actor).await;
    actor.send(Disconnect).await.unwrap();
    // Part of the time check: the second `Disconnect` comes in the wait of the first one.
    tokio::time::sleep(DISCONNECT_WAIT / 2).await;
    actor.send(Connect).await.unwrap();
    actor.send(Disconnect).await.unwrap();
    // Part of the time check: the wait of the first `Disconnect` has ended, the second one
    // runs.
    tokio::time::sleep(DISCONNECT_WAIT / 2 + Duration::from_millis(10)).await;
    assert_eq!(DeviceStatus::Connected, status_and_want(&actor).await.0);
    // Part of the time check: the wait of the second `Disconnect` has ended.
    tokio::time::sleep(DISCONNECT_WAIT / 2).await;
    assert_eq!(DeviceStatus::Disconnected, status_and_want(&actor).await.0);
}

#[actix::test]
async fn connect_during_the_disconnect_wait_keeps_the_connection() {
    tokio::time::pause();
    let actor = idle_actor("disconnect-connect", None);
    let guard = connected_with_running_command(&actor).await;
    actor.send(Disconnect).await.unwrap();
    actor.send(Connect).await.unwrap();
    drop(guard);
    // Time for a close at the end of the wait that must not come.
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(
        (DeviceStatus::Connected, true),
        status_and_want(&actor).await
    );
}

#[actix::test]
async fn config_change_during_the_disconnect_wait_reconnects_on_connect() {
    let actor = idle_actor("disconnect-config", None);
    let guard = connected_with_running_command(&actor).await;
    actor.send(Disconnect).await.unwrap();
    let mut cfg = crate::config_store::tests::device();
    cfg.address = Some("192.0.2.7".parse().expect("ip"));
    actor.send(UpdateConfig(cfg)).await.unwrap();
    let stale = actor
        .send(Run(|act: &mut AppleTvActor| (act.status, act.stale_config)))
        .await
        .unwrap();
    assert_eq!((DeviceStatus::Connected, true), stale);
    actor.send(Connect).await.unwrap();
    drop(guard);
    // Time for a close at the end of the wait that must not come. Real time: the connect
    // does IO in this wait, and with paused time its timers could fire early.
    tokio::time::sleep(Duration::from_millis(20)).await;
    let after = actor
        .send(Run(|act: &mut AppleTvActor| {
            (*act.status_tx.borrow(), act.want, act.stale_config)
        }))
        .await
        .unwrap();
    // The shown status stays Connecting also when the network is not reachable.
    assert_eq!((DeviceStatus::Connecting, true, false), after);
}

#[actix::test]
async fn config_change_during_the_disconnect_wait_closes_after_it() {
    tokio::time::pause();
    let actor = idle_actor("disconnect-config-close", None);
    let guard = connected_with_running_command(&actor).await;
    actor.send(Disconnect).await.unwrap();
    let mut cfg = crate::config_store::tests::device();
    cfg.address = Some("192.0.2.7".parse().expect("ip"));
    actor.send(UpdateConfig(cfg)).await.unwrap();
    drop(guard);
    until_async_within(
        "the close after the wait",
        DISCONNECT_WAIT / 4,
        async || {
            actor
                .send(Run(|act: &mut AppleTvActor| {
                    (act.status, act.want, act.stale_config)
                }))
                .await
                .unwrap()
        },
        |&after| after == (DeviceStatus::Disconnected, false, false),
    )
    .await;
}

#[actix::test]
async fn command_during_the_disconnect_wait_keeps_the_connection() {
    tokio::time::pause();
    let actor = idle_actor("disconnect-command", None);
    let guard = connected_with_running_command(&actor).await;
    actor.send(Disconnect).await.unwrap();
    let cmd = command(
        EntityKind::Remote,
        "send_cmd",
        serde_json::json!({ "command": "CURSOR_UP" }),
    );
    // Without a real connection the command itself fails.
    let _ = actor.send(cmd).await.unwrap();
    drop(guard);
    // Time for a close at the end of the wait that must not come.
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(
        (DeviceStatus::Connected, true),
        status_and_want(&actor).await
    );
}
